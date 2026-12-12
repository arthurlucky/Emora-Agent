//! Offline integration tests against a local mock HTTP server.
//! No real provider is contacted and no real API key is used.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use emora_provider::models_scan::get_provider_models_with;
use emora_provider::{
    create_llm, is_retryable_error, CreateOptions, Env, Message, StreamEvent, SystemBlock,
    SystemContent, ToolDefinition,
};
use serde_json::{json, Value};

#[derive(Debug, Clone)]
struct Captured {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn json_body(&self) -> Value {
        serde_json::from_str(&self.body).expect("request body is JSON")
    }
}

struct MockServer {
    base_url: String,
    captured: Arc<Mutex<Vec<Captured>>>,
}

/// Serve `responses` (status, content-type, body) in order, one per request.
fn mock_server(responses: Vec<(u16, &str, String)>) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    let mut queue: VecDeque<(u16, String, String)> = responses
        .into_iter()
        .map(|(s, ct, b)| (s, ct.to_string(), b))
        .collect();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            // Read headers.
            let mut buf: Vec<u8> = Vec::new();
            let mut byte = [0u8; 4096];
            let mut header_end = 0usize;
            loop {
                let n = stream.read(&mut byte).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&byte[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            let header_text =
                String::from_utf8_lossy(&buf[..header_end.min(buf.len())]).to_string();
            let mut lines = header_text.lines();
            let request_line = lines.next().unwrap_or("").to_string();
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let headers: Vec<(String, String)> = lines
                .filter_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    Some((k.trim().to_string(), v.trim().to_string()))
                })
                .collect();
            let content_length: usize = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            let mut body = buf[header_end.min(buf.len())..].to_vec();
            while body.len() < content_length {
                let n = stream.read(&mut byte).unwrap_or(0);
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&byte[..n]);
            }
            sink.lock().unwrap().push(Captured {
                method,
                path,
                headers,
                body: String::from_utf8_lossy(&body).to_string(),
            });
            let (status, content_type, payload) = queue.pop_front().unwrap_or((
                500,
                "text/plain".into(),
                "no mock response queued".into(),
            ));
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            if queue.is_empty() {
                // Keep listening briefly is unnecessary; exit thread.
                // (Listener drop closes the port.)
                break;
            }
        }
    });
    MockServer {
        base_url: format!("http://{addr}"),
        captured,
    }
}

fn env(pairs: &[(&str, &str)]) -> Env {
    Env::from_pairs(pairs.iter().copied())
}

fn tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition::new(
        "read_file",
        "Baca file",
        json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
    )]
}

#[tokio::test]
async fn custom_provider_non_streaming_tool_call_round_trip() {
    let server = mock_server(vec![(
        200,
        "application/json",
        json!({
            "model": "local-model",
            "choices": [{
                "message": {"role": "assistant", "content": "",
                    "tool_calls": [{"id": "call_1", "type": "function",
                        "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}]},
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28}
        })
        .to_string(),
    )]);
    let e = env(&[
        ("MODEL_URL", &format!("{}/v1", server.base_url)),
        ("MODEL_API", "test-key"),
        ("MODEL_NAME", "local-model"),
        ("MODEL_STREAMING", "false"),
    ]);
    let llm = create_llm(&e, tools(), Some("custom"), &CreateOptions::default()).unwrap();
    let msg = llm
        .invoke(&[Message::system("sys"), Message::human("baca a.txt")])
        .await
        .unwrap();
    assert_eq!(msg.tool_calls[0].name, "read_file");
    assert_eq!(msg.tool_calls[0].args["path"], "a.txt");
    assert_eq!(msg.usage.unwrap().total_tokens, 28);

    let captured = server.captured.lock().unwrap();
    assert_eq!(captured[0].method, "POST");
    assert_eq!(captured[0].path, "/v1/chat/completions");
    assert_eq!(captured[0].header("authorization"), Some("Bearer test-key"));
    let body = captured[0].json_body();
    assert_eq!(body["model"], "local-model");
    assert_eq!(body["stream"], false);
    assert_eq!(
        body["tools"][0]["function"]["parameters"]["required"][0],
        "path"
    );
    assert_eq!(body["tool_choice"], "auto");
}

#[tokio::test]
async fn groq_streaming_invoke_aggregates_sse() {
    let sse = concat!(
        "data: {\"model\":\"llama-3.1-8b-instant\",\"choices\":[{\"delta\":{\"content\":\"Ha\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo!\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
        "data: [DONE]\n\n",
    );
    let server = mock_server(vec![(200, "text/event-stream", sse.to_string())]);
    // Groq capability streaming=true → invoke() must aggregate the stream.
    let opts = CreateOptions {
        base_url_override: Some(format!("{}/openai/v1", server.base_url)),
        ..Default::default()
    };
    let llm = create_llm(
        &env(&[("GROQ_API_KEY", "test-key")]),
        vec![],
        Some("groq"),
        &opts,
    )
    .unwrap();
    let mut events = Vec::new();
    let msg = llm
        .stream_with(&[Message::human("halo")], &mut |ev| events.push(ev))
        .await
        .unwrap();
    assert_eq!(msg.content, "Halo!");
    assert_eq!(msg.usage.unwrap().input_tokens, 5);
    assert!(events.contains(&StreamEvent::TextDelta("Ha".into())));
    assert!(events.contains(&StreamEvent::Done));
    let captured = server.captured.lock().unwrap();
    assert_eq!(captured[0].path, "/openai/v1/chat/completions");
    assert_eq!(captured[0].json_body()["stream"], true);
    assert_eq!(captured[0].json_body()["max_tokens"], 2048);
}

#[tokio::test]
async fn anthropic_native_messages_round_trip() {
    let server = mock_server(vec![(
        200,
        "application/json",
        json!({
            "model": "claude-sonnet-4-5",
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": "sebentar"},
                {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "x"}}
            ],
            "usage": {"input_tokens": 30, "output_tokens": 12}
        })
        .to_string(),
    )]);
    let opts = CreateOptions {
        base_url_override: Some(server.base_url.clone()),
        ..Default::default()
    };
    let llm = create_llm(
        &env(&[("ANTHROPIC_API_KEY", "test-key")]),
        tools(),
        Some("anthropic"),
        &opts,
    )
    .unwrap();
    let msg = llm
        .invoke(&[
            Message::system(SystemContent::Blocks(vec![SystemBlock::cached("stable")])),
            Message::human("baca x"),
        ])
        .await
        .unwrap();
    assert_eq!(msg.content, "sebentar");
    assert_eq!(msg.tool_calls[0].id, "toolu_1");
    assert_eq!(msg.usage.unwrap().total_tokens, 42);

    let captured = server.captured.lock().unwrap();
    assert_eq!(captured[0].path, "/v1/messages");
    assert_eq!(captured[0].header("x-api-key"), Some("test-key"));
    assert_eq!(captured[0].header("anthropic-version"), Some("2023-06-01"));
    assert!(captured[0].header("authorization").is_none());
    let body = captured[0].json_body();
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(body["messages"][0]["content"], "baca x");
}

#[tokio::test]
async fn http_error_carries_status_and_code() {
    let server = mock_server(vec![(
        429,
        "application/json",
        json!({"error": {"message": "Rate limit reached", "code": "rate_limit_exceeded"}})
            .to_string(),
    )]);
    let opts = CreateOptions {
        base_url_override: Some(server.base_url.clone()),
        ..Default::default()
    };
    let llm = create_llm(
        &env(&[("MODEL_API", "test-key"), ("MODEL_STREAMING", "false")]),
        vec![],
        Some("openrouter"),
        &opts,
    )
    .unwrap();
    let err = llm.invoke(&[Message::human("halo")]).await.unwrap_err();
    assert_eq!(err.status, Some(429));
    assert_eq!(err.code.as_deref(), Some("rate_limit_exceeded"));
    assert!(is_retryable_error(&err));
    // OpenRouter attribution headers ride along.
    let captured = server.captured.lock().unwrap();
    assert_eq!(
        captured[0].header("http-referer"),
        Some("https://github.com/arthurlucky/Emora-Agent")
    );
    assert_eq!(captured[0].header("x-title"), Some("EMORA Agent"));
}

#[tokio::test]
async fn get_provider_models_live_and_fallback() {
    let dir = std::env::temp_dir().join(format!("emora-provider-test-{}", std::process::id()));
    let http = reqwest::Client::new();

    // Custom: generic /models scan → [LIVE] labels.
    let server = mock_server(vec![(
        200,
        "application/json",
        json!({"data": [{"id": "model-a"}, {"id": "model-b"}]}).to_string(),
    )]);
    let e = env(&[("MODEL_URL", &format!("{}/v1", server.base_url))]);
    let models = get_provider_models_with(&e, "custom", None, &dir, &http, None).await;
    assert_eq!(models.len(), 2);
    assert!(models[0].label.ends_with("[LIVE]"));
    assert_eq!(server.captured.lock().unwrap()[0].path, "/v1/models");

    // Ollama: /api/tags scan → [LOKAL] labels.
    let server = mock_server(vec![(
        200,
        "application/json",
        json!({"models": [{"name": "llama3.2:3b"}, {"name": "qwen2.5:7b"}]}).to_string(),
    )]);
    let e = env(&[("OLLAMA_HOST", &server.base_url)]);
    let models = get_provider_models_with(&e, "ollama", None, &dir, &http, None).await;
    assert_eq!(models[0].id, "llama3.2:3b");
    assert!(models[0].label.ends_with("[LOKAL]"));
    assert_eq!(server.captured.lock().unwrap()[0].path, "/api/tags");

    // OpenRouter: fetchModels → [FREE]/[PAID], cache file written.
    let server = mock_server(vec![(
        200,
        "application/json",
        json!({"data": [
            {"id": "a/free-model:free", "context_length": 1000, "pricing": {"prompt": "0"}},
            {"id": "b/paid-model", "context_length": 2000, "pricing": {"prompt": "0.001"}}
        ]})
        .to_string(),
    )]);
    let models = get_provider_models_with(
        &env(&[]),
        "openrouter",
        None,
        &dir,
        &http,
        Some(&format!("{}/api/v1", server.base_url)),
    )
    .await;
    assert!(models[0].label.ends_with("[FREE]"), "{}", models[0].label);
    assert!(models[1].label.ends_with("[PAID]"), "{}", models[1].label);
    assert!(dir.join(".emora/or_models.json").exists());

    // Live scan failure → hardcoded fallback (groq MODELS).
    let server = mock_server(vec![(500, "text/plain", "boom".to_string())]);
    let models =
        get_provider_models_with(&env(&[]), "groq", None, &dir, &http, Some(&server.base_url))
            .await;
    assert_eq!(models.len(), 7);
    assert_eq!(models[0].id, "llama-3.1-8b-instant");
    assert_eq!(models[0].context, Some(128000));

    // Unknown provider → empty (JS catch → []).
    let models = get_provider_models_with(&env(&[]), "mistral", None, &dir, &http, None).await;
    assert!(models.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tool_definitions_compose_with_emora_tools() {
    let registry = emora_tools::ToolRegistry::with_builtin_tools();
    let defs = ToolDefinition::from_registry(&registry);
    assert_eq!(defs.len(), 10);
    let read = defs.iter().find(|d| d.name == "read_file").unwrap();
    assert!(!read.description.is_empty());
    assert_eq!(read.parameters["type"], "object");
}

#[test]
fn create_llm_unknown_and_detected_provider() {
    let err = create_llm(
        &env(&[]),
        vec![],
        Some("mistral"),
        &CreateOptions::default(),
    )
    .unwrap_err();
    assert!(err.message.contains("Provider tidak dikenal"));
    // No provider + empty env → detectProvider() = ollama.
    let llm = create_llm(&env(&[]), vec![], None, &CreateOptions::default()).unwrap();
    assert_eq!(llm.provider_key(), "ollama");
    assert_eq!(llm.model(), "llama3.2:3b");
    // Provider argument is lowercased like JS.
    let llm = create_llm(&env(&[]), vec![], Some("Groq"), &CreateOptions::default()).unwrap();
    assert_eq!(llm.provider_key(), "groq");
}
