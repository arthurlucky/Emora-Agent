//! OpenAI-compatible chat completions wire format — what LangChain's
//! ChatOpenAI sent for groq/gemini/openrouter/nvidia/openai/deepseek/
//! ollama/huggingface/custom, and how its AIMessage was shaped.

use serde_json::{json, Map, Value};

use crate::error::{ProviderError, Result};
use crate::message::{AiMessage, Message, StreamEvent, ToolCall, ToolDefinition, Usage};
use crate::resolve::ResolvedProvider;

fn message_to_json(msg: &Message) -> Value {
    match msg {
        Message::System(content) => json!({"role": "system", "content": content.to_text()}),
        Message::Human(text) => json!({"role": "user", "content": text}),
        Message::Ai(ai) => {
            let mut obj = Map::new();
            obj.insert("role".into(), json!("assistant"));
            // OpenAI wants content null when only tool calls are present;
            // some compatible servers reject "" less often than null, and
            // LangChain sends the string it has. Keep "" → null only when
            // tool_calls exist (the strict-OpenAI shape).
            if ai.content.is_empty() && !ai.tool_calls.is_empty() {
                obj.insert("content".into(), Value::Null);
            } else {
                obj.insert("content".into(), json!(ai.content));
            }
            if !ai.tool_calls.is_empty() {
                let calls: Vec<Value> = ai
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        json!({
                            "id": tc.id,
                            "type": "function",
                            "function": {
                                "name": tc.name,
                                "arguments": tc.raw_arguments.clone()
                                    .unwrap_or_else(|| tc.args.to_string()),
                            }
                        })
                    })
                    .collect();
                obj.insert("tool_calls".into(), Value::Array(calls));
            }
            Value::Object(obj)
        }
        Message::Tool {
            tool_call_id,
            content,
            name,
        } => {
            let mut obj = Map::new();
            obj.insert("role".into(), json!("tool"));
            obj.insert("tool_call_id".into(), json!(tool_call_id));
            obj.insert("content".into(), json!(content));
            if let Some(name) = name {
                obj.insert("name".into(), json!(name));
            }
            Value::Object(obj)
        }
    }
}

/// Build the POST /chat/completions body for a resolved provider.
pub fn build_request_body(
    cfg: &ResolvedProvider,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(cfg.model));
    body.insert(
        "messages".into(),
        Value::Array(messages.iter().map(message_to_json).collect()),
    );
    body.insert("temperature".into(), json!(cfg.temperature));
    body.insert("max_tokens".into(), json!(cfg.max_tokens));
    body.insert("stream".into(), json!(stream));
    if stream {
        // Ask for the final usage chunk (ChatOpenAI does this too);
        // servers that ignore it simply omit usage.
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    if !tools.is_empty() {
        let defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(defs));
        if cfg.tool_choice_auto {
            body.insert("tool_choice".into(), json!("auto"));
        }
    }
    if let Some(parallel) = cfg.parallel_tool_calls {
        body.insert("parallel_tool_calls".into(), json!(parallel));
    }
    for (k, v) in &cfg.extra_body {
        body.insert(k.clone(), v.clone());
    }
    Value::Object(body)
}

/// Flatten message content that may be a string or an array of parts
/// (`[{type:"text",text:…}]`) — chat.js does the same `.map(c=>c.text)`.
fn content_to_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

pub fn parse_usage(v: Option<&Value>) -> Option<Usage> {
    let u = v?;
    let get = |keys: &[&str]| -> Option<u64> {
        keys.iter().find_map(|k| u.get(k).and_then(|n| n.as_u64()))
    };
    let input = get(&["prompt_tokens", "input_tokens"])?;
    let output = get(&["completion_tokens", "output_tokens"]).unwrap_or(0);
    Some(Usage::new(input, output, get(&["total_tokens"])))
}

fn parse_tool_calls(v: Option<&Value>) -> Vec<ToolCall> {
    let Some(Value::Array(calls)) = v else {
        return Vec::new();
    };
    calls
        .iter()
        .filter_map(|c| {
            let f = c.get("function")?;
            let name = f.get("name")?.as_str()?.to_string();
            let id = c
                .get("id")
                .and_then(|i| i.as_str())
                .unwrap_or("")
                .to_string();
            // arguments is normally a JSON string; a few servers send an object.
            let raw = match f.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => "{}".to_string(),
            };
            Some(ToolCall::from_raw(id, name, &raw))
        })
        .collect()
}

/// Parse a non-streaming chat completion response.
pub fn parse_response(v: &Value) -> Result<AiMessage> {
    if let Some(err) = v.get("error") {
        if !err.is_null() {
            return Err(ProviderError::from_http_body(200, &v.to_string()));
        }
    }
    let choice = v
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or_else(|| ProviderError::new("Respons provider tanpa choices"))?;
    let msg = choice.get("message").cloned().unwrap_or(Value::Null);
    Ok(AiMessage {
        content: content_to_text(msg.get("content")),
        tool_calls: parse_tool_calls(msg.get("tool_calls")),
        usage: parse_usage(v.get("usage")),
        finish_reason: choice
            .get("finish_reason")
            .and_then(|f| f.as_str())
            .map(str::to_string),
        model: v.get("model").and_then(|m| m.as_str()).map(str::to_string),
        reasoning: msg
            .get("reasoning_content")
            .and_then(|r| r.as_str())
            .map(str::to_string),
    })
}

/// Incremental Server-Sent Events parser. Feed raw byte chunks as they
/// arrive (splits may fall anywhere, including inside a UTF-8 sequence or
/// a `data:` line); completed events come back as data payloads.
#[derive(Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk; returns the `data:` payload of each completed event.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if !self.data_lines.is_empty() {
                    events.push(self.data_lines.join("\n"));
                    self.data_lines.clear();
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data_lines
                    .push(data.strip_prefix(' ').unwrap_or(data).to_string());
            }
            // `event:` / `id:` / `: comment` lines are ignored here;
            // the Anthropic parser tracks event names separately.
        }
        events
    }

    /// Flush a trailing event with no terminating blank line.
    pub fn finish(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            events.extend(self.feed(&[&rest[..], b"\n"].concat()));
        }
        if !self.data_lines.is_empty() {
            events.push(self.data_lines.join("\n"));
            self.data_lines.clear();
        }
        events
    }
}

/// Accumulates streamed chat-completion chunks into an [`AiMessage`],
/// emitting [`StreamEvent`]s along the way (tool-call argument fragments
/// are concatenated per tool-call index, as LangChain's chunk merging did).
#[derive(Default)]
pub struct StreamAccumulator {
    content: String,
    reasoning: String,
    // index → (id, name, arguments)
    tool_calls: std::collections::BTreeMap<usize, (String, String, String)>,
    usage: Option<Usage>,
    finish_reason: Option<String>,
    model: Option<String>,
    pub done: bool,
}

impl StreamAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Consume one SSE data payload. Returns events to surface.
    pub fn push_payload(&mut self, payload: &str) -> Result<Vec<StreamEvent>> {
        let payload = payload.trim();
        if payload == "[DONE]" {
            self.done = true;
            return Ok(vec![StreamEvent::Done]);
        }
        if payload.is_empty() {
            return Ok(Vec::new());
        }
        let v: Value = serde_json::from_str(payload)
            .map_err(|e| ProviderError::new(format!("Chunk streaming tidak valid: {e}")))?;
        if let Some(err) = v.get("error") {
            if !err.is_null() {
                return Err(ProviderError::from_http_body(200, payload));
            }
        }
        let mut events = Vec::new();
        if let Some(m) = v.get("model").and_then(|m| m.as_str()) {
            self.model = Some(m.to_string());
        }
        if let Some(usage) = parse_usage(v.get("usage")) {
            self.usage = Some(usage);
            events.push(StreamEvent::Usage(usage));
        }
        if let Some(choice) = v.get("choices").and_then(|c| c.get(0)) {
            if let Some(fr) = choice.get("finish_reason").and_then(|f| f.as_str()) {
                self.finish_reason = Some(fr.to_string());
            }
            let delta = choice.get("delta").cloned().unwrap_or(Value::Null);
            let text = content_to_text(delta.get("content"));
            if !text.is_empty() {
                self.content.push_str(&text);
                events.push(StreamEvent::TextDelta(text));
            }
            if let Some(r) = delta.get("reasoning_content").and_then(|r| r.as_str()) {
                self.reasoning.push_str(r);
            }
            if let Some(Value::Array(calls)) = delta.get("tool_calls") {
                for (pos, call) in calls.iter().enumerate() {
                    let index = call
                        .get("index")
                        .and_then(|i| i.as_u64())
                        .map(|i| i as usize)
                        .unwrap_or(pos);
                    let entry = self.tool_calls.entry(index).or_default();
                    let id = call.get("id").and_then(|i| i.as_str()).map(str::to_string);
                    if let Some(id) = &id {
                        if !id.is_empty() {
                            entry.0 = id.clone();
                        }
                    }
                    let f = call.get("function").cloned().unwrap_or(Value::Null);
                    let name = f.get("name").and_then(|n| n.as_str()).map(str::to_string);
                    if let Some(name) = &name {
                        entry.1.push_str(name);
                    }
                    let args_delta = match f.get("arguments") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => other.to_string(),
                        None => String::new(),
                    };
                    entry.2.push_str(&args_delta);
                    events.push(StreamEvent::ToolCallDelta {
                        index,
                        id,
                        name,
                        arguments_delta: args_delta,
                    });
                }
            }
        }
        Ok(events)
    }

    pub fn into_message(self) -> AiMessage {
        AiMessage {
            content: self.content,
            tool_calls: self
                .tool_calls
                .into_values()
                .map(|(id, name, args)| ToolCall::from_raw(id, name, &args))
                .collect(),
            usage: self.usage,
            finish_reason: self.finish_reason,
            model: self.model,
            reasoning: if self.reasoning.is_empty() {
                None
            } else {
                Some(self.reasoning)
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Env;
    use crate::resolve::{resolve_provider, CreateOptions};

    fn cfg(key: &str, pairs: &[(&str, &str)]) -> ResolvedProvider {
        resolve_provider(
            &Env::from_pairs(pairs.iter().copied()),
            key,
            &CreateOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn request_body_per_family() {
        let tools = vec![ToolDefinition::new(
            "read_file",
            "Baca file",
            json!({"type":"object"}),
        )];
        let msgs = vec![Message::system("sys"), Message::human("halo")];
        // Groq (factory): parallel_tool_calls false, tool_choice auto.
        let body = build_request_body(&cfg("groq", &[]), &msgs, &tools, false);
        assert_eq!(body["model"], "llama-3.1-8b-instant");
        assert_eq!(body["parallel_tool_calls"], false);
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
        assert_eq!(body["stream"], false);
        assert!(body.get("stream_options").is_none());
        // Gemini: parallel allowed → field omitted entirely.
        let body = build_request_body(&cfg("gemini", &[]), &msgs, &tools, true);
        assert!(body.get("parallel_tool_calls").is_none());
        assert_eq!(body["stream_options"]["include_usage"], true);
        // Ollama: keep_alive extra body, no tool_choice.
        let body = build_request_body(&cfg("ollama", &[]), &msgs, &tools, false);
        assert_eq!(body["keep_alive"], "5m");
        assert!(body.get("tool_choice").is_none());
        assert_eq!(body["temperature"], 0.1);
        // No tools → no tools/tool_choice keys.
        let body = build_request_body(&cfg("groq", &[]), &msgs, &[], false);
        assert!(body.get("tools").is_none());
        assert!(body.get("tool_choice").is_none());
    }

    #[test]
    fn message_round_trip_shapes() {
        let ai = AiMessage {
            content: String::new(),
            tool_calls: vec![ToolCall::from_raw(
                "call_1".into(),
                "read_file".into(),
                r#"{"path":"a.txt"}"#,
            )],
            ..Default::default()
        };
        let msgs = vec![Message::Ai(ai), Message::tool_result("call_1", "isi file")];
        let body = build_request_body(&cfg("openai", &[("MODEL_API", "k")]), &msgs, &[], false);
        assert_eq!(body["messages"][0]["content"], Value::Null);
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"a.txt"}"#
        );
        assert_eq!(body["messages"][1]["role"], "tool");
        assert_eq!(body["messages"][1]["tool_call_id"], "call_1");
    }

    #[test]
    fn parse_non_streaming_response() {
        let v: Value = serde_json::from_str(
            r#"{"model":"gpt-4o-mini","choices":[{"message":{"role":"assistant","content":"halo",
                "tool_calls":[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]},
                "finish_reason":"tool_calls"}],
                "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
        )
        .unwrap();
        let msg = parse_response(&v).unwrap();
        assert_eq!(msg.content, "halo");
        assert_eq!(msg.tool_calls[0].args["path"], "x");
        assert_eq!(msg.usage.unwrap().total_tokens, 15);
        assert_eq!(msg.finish_reason.as_deref(), Some("tool_calls"));
        // Content as parts array + reasoning_content + usage without total.
        let v: Value = serde_json::from_str(
            r#"{"choices":[{"message":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}],
                "reasoning_content":"mikir"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        )
        .unwrap();
        let msg = parse_response(&v).unwrap();
        assert_eq!(msg.content, "ab");
        assert_eq!(msg.reasoning.as_deref(), Some("mikir"));
        assert_eq!(msg.usage.unwrap().total_tokens, 5);
        // Error payload in a 200 body.
        let v: Value = serde_json::from_str(r#"{"error":{"message":"boom","code":429}}"#).unwrap();
        assert_eq!(parse_response(&v).unwrap_err().message, "boom");
    }

    #[test]
    fn sse_split_chunks_and_tool_deltas() {
        let raw = concat!(
            ": keepalive\r\n",
            "data: {\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"Ha\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\",\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read_\",\"arguments\":\"{\\\"pa\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"file\",\"arguments\":\"th\\\":\\\"x\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n",
            "data: [DONE]\n\n",
        );
        // Feed one byte at a time: splits everywhere, incl. mid-UTF8 below.
        let mut parser = SseParser::new();
        let mut acc = StreamAccumulator::new();
        let mut events = Vec::new();
        for b in raw.as_bytes() {
            for payload in parser.feed(&[*b]) {
                events.extend(acc.push_payload(&payload).unwrap());
            }
        }
        for payload in parser.finish() {
            events.extend(acc.push_payload(&payload).unwrap());
        }
        assert!(acc.done);
        let msg = acc.into_message();
        assert_eq!(msg.content, "Halo");
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].id, "c1");
        assert_eq!(msg.tool_calls[0].name, "read_file");
        assert_eq!(msg.tool_calls[0].args["path"], "x");
        assert_eq!(msg.usage.unwrap().input_tokens, 7);
        assert_eq!(msg.finish_reason.as_deref(), Some("tool_calls"));
        assert!(events.contains(&StreamEvent::TextDelta("Ha".into())));
        assert!(events.contains(&StreamEvent::Done));
    }

    #[test]
    fn sse_utf8_split_and_multiline_data() {
        let mut parser = SseParser::new();
        let raw = "data: {\"choices\":[{\"delta\":{\"content\":\"héllo→\"}}]}\n\n".as_bytes();
        let mut payloads = Vec::new();
        for chunk in raw.chunks(3) {
            payloads.extend(parser.feed(chunk));
        }
        let mut acc = StreamAccumulator::new();
        for p in &payloads {
            acc.push_payload(p).unwrap();
        }
        assert_eq!(acc.into_message().content, "héllo→");
        // Multi-line data joins with \n.
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: {\"a\":\ndata: 1}\n\n");
        assert_eq!(events, ["{\"a\":\n1}"]);
    }
}
