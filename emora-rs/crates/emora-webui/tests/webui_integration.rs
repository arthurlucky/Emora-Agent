//! Test integrasi WebUI Fase 8 — semua offline.
//!
//! Router dibangun dengan WebState mock (temp root, ChatEngine dengan
//! LLM mock lewat engine_factory GatewayDeps, rebuild callback mock,
//! swarm engine factory mock), diserve di 127.0.0.1:0, diuji dengan
//! reqwest. Tidak ada jaringan keluar: provider memakai custom
//! endpoint 127.0.0.1:9 (refused → fallback hardcoded).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use emora_engine::{BoxFuture, ChatConfig, ChatEngine, ChatLlm, ThinkingMode};
use emora_extensions::Extensions;
use emora_gateway::{EngineFactory, EnvGet, GatewayDeps, Hub, Manager};
use emora_provider::{AiMessage, Env, Message, ProviderError, ToolCall, ToolDefinition};
use emora_tools::{Tool, ToolContext, ToolRegistry};
use emora_webui::WebState;

// ── Mock LLM + tool ─────────────────────────────────────────────────────────

struct MockLlm {
    responses: Mutex<VecDeque<AiMessage>>,
}

impl MockLlm {
    fn new(responses: Vec<AiMessage>) -> Arc<Self> {
        Arc::new(MockLlm {
            responses: Mutex::new(responses.into()),
        })
    }
}

impl ChatLlm for MockLlm {
    fn invoke<'a>(
        &'a self,
        _messages: &'a [Message],
        _tools: &'a [ToolDefinition],
    ) -> BoxFuture<'a, Result<AiMessage, ProviderError>> {
        let next = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| AiMessage::text("(mock habis)"));
        Box::pin(async move { Ok(next) })
    }
}

fn ai(text: &str) -> AiMessage {
    AiMessage::text(text)
}

fn ai_bash() -> AiMessage {
    AiMessage {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: "call-bash".into(),
            name: "bash".into(),
            args: json!({"command": "echo halo"}),
            raw_arguments: None,
        }],
        ..Default::default()
    }
}

struct FakeBash;

impl Tool for FakeBash {
    fn name(&self) -> &str {
        "bash"
    }
    fn description(&self) -> &str {
        "Bash palsu untuk test WebUI"
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"command": {"type": "string"}}})
    }
    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        format!("bash-ok: {}", args["command"].as_str().unwrap_or(""))
    }
}

fn mock_engine(
    root: &Path,
    memory_dir: &Path,
    llm: Arc<dyn ChatLlm>,
    session_id: &str,
) -> ChatEngine {
    let mut cfg = ChatConfig::new(root.to_path_buf());
    cfg.memory_dir = memory_dir.to_path_buf();
    cfg.title_upgrade = false;
    cfg.retry_delay_scale = 0.0;
    cfg.thinking = Some(ThinkingMode::Auto);
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FakeBash));
    let mut ctx = ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf());
    ctx.session_id = session_id.to_string();
    ChatEngine::new(cfg, llm, Arc::new(registry), ctx)
}

// ── Harness ─────────────────────────────────────────────────────────────────

type RebuildCalls = Arc<Mutex<Vec<Vec<(String, String)>>>>;

struct Harness {
    base: String,
    root: PathBuf,
    client: reqwest::Client,
    rebuild_calls: RebuildCalls,
}

#[derive(Default)]
struct Opts {
    token: Option<String>,
    dist: bool,
    swarm_mock: bool,
}

fn temp_root(tag: &str, dist: bool) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "emora-webui-it-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    for sub in [
        "memory",
        "webui/src",
        "webui/public",
        "skill/demo",
        "skill/off.disabled",
        "library/topik/sub",
        "gateway",
    ] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    std::fs::write(dir.join("AGENT.md"), "Aturan agent awal.").unwrap();
    std::fs::write(dir.join("SOUL.md"), "Jiwa awal.").unwrap();
    std::fs::write(
        dir.join("webui/index.html"),
        "<html><body>INDEX-SOURCE-MARKER</body></html>",
    )
    .unwrap();
    std::fs::write(dir.join("webui/src/main.js"), "console.log('main-source')").unwrap();
    std::fs::write(dir.join("webui/public/favicon.svg"), "<svg>favicon</svg>").unwrap();
    std::fs::write(dir.join("webui/server.js"), "SERVER-JS-SECRET-MARKER").unwrap();
    std::fs::write(dir.join("webui/package.json"), "{\"name\":\"secret-pkg\"}").unwrap();
    if dist {
        std::fs::create_dir_all(dir.join("webui/dist/assets")).unwrap();
        std::fs::write(
            dir.join("webui/dist/index.html"),
            "<html><body>INDEX-DIST-MARKER</body></html>",
        )
        .unwrap();
        std::fs::write(
            dir.join("webui/dist/assets/app.js"),
            "console.log('dist-app')",
        )
        .unwrap();
    }
    std::fs::write(dir.join("skill/demo/skill.md"), "# Skill Demo\nIsi demo.").unwrap();
    std::fs::write(
        dir.join("skill/demo/meta.json"),
        "{\"description\":\"Skill demo untuk test\"}",
    )
    .unwrap();
    std::fs::write(dir.join("skill/off.disabled/SKILL.md"), "# Off").unwrap();
    std::fs::write(
        dir.join("library/topik/sub/catatan.md"),
        "isi catatan library",
    )
    .unwrap();
    std::fs::write(
        dir.join("gateway/config.yml"),
        "enabled: true\nplatforms:\n  telegram:\n    type: telegram\n    enabled: false\n    token: \"123456:SECRETTOKENVALUE\"\n    allowedUsers: [\"111\"]\n    extra: {}\n  whatsapp:\n    type: whatsapp\n    enabled: false\n    token: \"\"\n    allowedUsers: []\n    extra:\n      phoneNumber: \"628123\"\n",
    )
    .unwrap();
    dir
}

async fn start(tag: &str, responses: Vec<AiMessage>, opts: Opts) -> Harness {
    let root = temp_root(tag, opts.dist);
    let memory_dir = root.join("memory");
    let llm: Arc<dyn ChatLlm> = MockLlm::new(responses);
    let factory_root = root.clone();
    let factory_memory = memory_dir.clone();
    let factory_llm = llm.clone();
    let engine_factory: EngineFactory = Arc::new(move |session_id: &str| {
        Ok(mock_engine(
            &factory_root,
            &factory_memory,
            factory_llm.clone(),
            session_id,
        ))
    });
    let env_map: HashMap<String, String> = HashMap::new();
    let env_get: EnvGet = Arc::new(move |key: &str| env_map.get(key).cloned());
    let deps = Arc::new(GatewayDeps {
        root: root.clone(),
        memory_dir,
        env: env_get,
        engine_factory,
        llm: Some(llm.clone()),
    });
    let hub = Hub::new();
    let manager = Manager::new(deps.clone(), hub.clone());
    let env = Env::from_pairs([
        ("MODEL_PROVIDER", "custom"),
        ("MODEL_URL", "http://127.0.0.1:9/v1"),
        ("MODEL_NAME", "test-model"),
    ]);
    let rebuild_calls: RebuildCalls = Arc::new(Mutex::new(Vec::new()));
    let calls = rebuild_calls.clone();
    let rebuild_deps = deps.clone();
    let rebuild_env = env.clone();
    let rebuild: emora_webui::RebuildFn = Arc::new(move |pairs| {
        calls.lock().unwrap().push(pairs.to_vec());
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        Ok((rebuild_deps.clone(), rebuild_env.with_overrides(refs)))
    });
    let ext = Extensions::new(root.clone(), HashMap::new());
    let mut state = WebState::new(
        root.clone(),
        root.clone(),
        env,
        ext,
        deps,
        hub,
        manager,
        rebuild,
        opts.token,
    );
    if opts.swarm_mock {
        let swarm_root = root.clone();
        let swarm_llm = llm.clone();
        state = state.with_swarm_engine_factory(Arc::new(move |id, dir, _config| {
            Ok(mock_engine(
                &swarm_root,
                &dir.join("memory"),
                swarm_llm.clone(),
                &format!("swarm_{id}"),
            ))
        }));
    }
    let (listener, port) = emora_webui::bind("127.0.0.1", 0).await.unwrap();
    state.set_port(port);
    let serve_state = state.clone();
    tokio::spawn(async move {
        let _ = emora_webui::serve(serve_state, listener, std::future::pending()).await;
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    Harness {
        base: format!("http://127.0.0.1:{port}"),
        root,
        client,
        rebuild_calls,
    }
}

impl Harness {
    async fn get_json(&self, path: &str) -> (u16, Value) {
        let resp = self
            .client
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body = resp.json::<Value>().await.unwrap_or(json!(null));
        (status, body)
    }

    async fn post_json(&self, path: &str, body: Value) -> (u16, Value) {
        let resp = self
            .client
            .post(format!("{}{path}", self.base))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body = resp.json::<Value>().await.unwrap_or(json!(null));
        (status, body)
    }

    async fn create_session(&self) -> String {
        let (status, body) = self.post_json("/api/sessions", json!({})).await;
        assert_eq!(status, 200, "{body}");
        body["session"]["id"].as_str().unwrap().to_string()
    }
}

fn sse_events(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str::<Value>(data).unwrap())
        .collect()
}

// ── Health / sesi / memory ──────────────────────────────────────────────────

#[tokio::test]
async fn health_shape() {
    let h = start("health", vec![], Opts::default()).await;
    let (status, body) = h.get_json("/api/health").await;
    assert_eq!(status, 200);
    assert_eq!(body["status"], "ok");
    assert!(body["timestamp"].as_str().unwrap().ends_with('Z'));
    assert!(body["port"].as_u64().unwrap() > 0);
    assert_eq!(body["provider"], "custom");
    assert_eq!(body["model"], "test-model");
    assert!(body.get("success").is_none());
}

#[tokio::test]
async fn sessions_crud_and_session_endpoint() {
    let h = start("sessions", vec![], Opts::default()).await;
    let (status, body) = h
        .post_json("/api/sessions", json!({"name": "Sesi A"}))
        .await;
    assert_eq!(status, 200);
    let id = body["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["session"]["name"], "Sesi A");
    assert_eq!(body["session"]["messageCount"], 0);

    let (_, body) = h.get_json("/api/sessions").await;
    assert_eq!(body["sessions"].as_array().unwrap().len(), 1);

    // PUT rename
    let resp = h
        .client
        .put(format!("{}/api/sessions/{id}", h.base))
        .json(&json!({"name": "Sesi B"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["session"]["name"], "Sesi B");

    // POST /api/session ada id → exists true; tanpa id → baru
    let (_, body) = h.post_json("/api/session", json!({"sessionId": id})).await;
    assert_eq!(body["exists"], true);
    assert_eq!(body["history"], json!([]));
    let (_, body) = h.post_json("/api/session", json!({})).await;
    assert_eq!(body["exists"], false);
    assert_ne!(body["sessionId"].as_str().unwrap(), id);

    // history array mentah
    let (status, body) = h.get_json(&format!("/api/history/{id}")).await;
    assert_eq!(status, 200);
    assert_eq!(body, json!([]));

    // DELETE
    let resp = h
        .client
        .delete(format!("{}/api/sessions/{id}", h.base))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["message"], format!("Session {id} deleted"));
}

#[tokio::test]
async fn memory_crud_and_invalid_action() {
    let h = start("memory", vec![], Opts::default()).await;
    let (status, body) = h
        .post_json(
            "/api/memory",
            json!({"action": "create", "name": "Memori 1"}),
        )
        .await;
    assert_eq!(status, 200);
    let id = body["memory"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["session"]["id"], id);

    let (_, body) = h.get_json("/api/memory").await;
    assert_eq!(body["memories"][0]["size"], 380);
    // sessions juga dikirim (frontend Chat membaca sessions||memories)
    assert_eq!(body["sessions"][0]["id"], id);

    let (_, body) = h
        .post_json(
            "/api/memory",
            json!({"action": "rename", "id": id, "name": "Memori 2"}),
        )
        .await;
    assert_eq!(body["memory"]["name"], "Memori 2");

    let (_, body) = h.get_json(&format!("/api/memory/{id}")).await;
    assert_eq!(body["success"], true);
    assert_eq!(body["history"], json!([]));

    let (status, body) = h
        .post_json("/api/memory", json!({"action": "ngawur"}))
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "Invalid memory action");

    let resp = h
        .client
        .delete(format!("{}/api/memory/{id}", h.base))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["message"], format!("Memory {id} deleted"));
}

// ── Chat ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn chat_non_stream_and_history() {
    let h = start("chat", vec![ai("Halo juga!")], Opts::default()).await;
    let id = h.create_session().await;
    let (status, body) = h
        .post_json("/api/chat", json!({"sessionId": id, "message": "halo"}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["type"], "chat");
    assert_eq!(body["content"], "Halo juga!");
    assert_eq!(body["sessionId"], id);

    let (_, history) = h.get_json(&format!("/api/history/{id}")).await;
    let roles: Vec<&str> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert!(
        roles.contains(&"user") && roles.contains(&"assistant"),
        "{history}"
    );
}

#[tokio::test]
async fn chat_commands_and_validation() {
    let h = start("chat-cmd", vec![], Opts::default()).await;
    let id = h.create_session().await;

    let (status, body) = h.post_json("/api/chat", json!({"message": "halo"})).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "sessionId and message required");

    let (_, body) = h
        .post_json("/api/chat", json!({"sessionId": id, "message": "/new"}))
        .await;
    assert_eq!(body["type"], "command");
    assert_eq!(body["action"], "reply");
    let new_id = body["newSessionId"].as_str().unwrap().to_string();
    assert_ne!(new_id, id);
    assert!(body["content"].as_str().unwrap().contains(&new_id));

    let (_, body) = h
        .post_json(
            "/api/chat",
            json!({"sessionId": new_id, "message": "/help"}),
        )
        .await;
    assert_eq!(body["action"], "reply");
    assert!(body["content"].as_str().unwrap().contains("/sesilist"));
    assert!(body.get("newSessionId").is_none());

    let (_, body) = h
        .post_json(
            "/api/chat",
            json!({"sessionId": new_id, "message": "/exit"}),
        )
        .await;
    assert_eq!(body["action"], "clear");
    assert_eq!(body["content"], "Session cleared.");
    assert!(body["newSessionId"].as_str().is_some());
}

#[tokio::test]
async fn chat_stream_sse_order() {
    let h = start(
        "chat-stream",
        vec![ai("Jawaban streaming yang cukup panjang")],
        Opts::default(),
    )
    .await;
    let id = h.create_session().await;
    let resp = h
        .client
        .post(format!("{}/api/chat/stream", h.base))
        .json(&json!({"sessionId": id, "message": "halo"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let events = sse_events(&resp.text().await.unwrap());
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types.first(), Some(&"thinking"));
    assert_eq!(events[0]["text"], "Menganalisis masukan...");
    assert_eq!(types.last(), Some(&"done"));
    let tokens: String = events
        .iter()
        .filter(|e| e["type"] == "stream_token")
        .map(|e| e["content"].as_str().unwrap())
        .collect();
    assert_eq!(tokens, "Jawaban streaming yang cukup panjang");
    assert!(events
        .iter()
        .any(|e| e["type"] == "thinking" && e["text"] == "Menyusun tanggapan akhir..."));
    let done = events.last().unwrap();
    assert_eq!(done["content"], "Jawaban streaming yang cukup panjang");
    assert_eq!(done["sessionId"], id);
}

#[tokio::test]
async fn chat_stream_tool_events() {
    let h = start(
        "chat-stream-tool",
        vec![ai_bash(), ai("Selesai menjalankan bash.")],
        Opts::default(),
    )
    .await;
    let id = h.create_session().await;
    let resp = h
        .client
        .post(format!("{}/api/chat/stream", h.base))
        .json(&json!({"sessionId": id, "message": "jalankan echo"}))
        .send()
        .await
        .unwrap();
    let events = sse_events(&resp.text().await.unwrap());
    let tool_use = events
        .iter()
        .find(|e| e["type"] == "tool_use")
        .expect("tool_use");
    assert_eq!(tool_use["tool"], "bash");
    assert!(events
        .iter()
        .any(|e| e["type"] == "tool_result" && e["tool"] == "bash"));
    assert!(events
        .iter()
        .any(|e| e["type"] == "thinking" && e["text"] == "Memanggil alat: bash..."));
    assert_eq!(events.last().unwrap()["type"], "done");
}

#[tokio::test]
async fn chat_stream_command_and_validation() {
    let h = start("chat-stream-cmd", vec![], Opts::default()).await;
    let id = h.create_session().await;
    // Validasi 400 JSON sebelum header SSE.
    let resp = h
        .client
        .post(format!("{}/api/chat/stream", h.base))
        .json(&json!({"sessionId": id}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "sessionId and message required");

    let resp = h
        .client
        .post(format!("{}/api/chat/stream", h.base))
        .json(&json!({"sessionId": id, "message": "/new"}))
        .send()
        .await
        .unwrap();
    let events = sse_events(&resp.text().await.unwrap());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "command");
    assert!(events[0]["newSessionId"].as_str().is_some());
}

// ── Config / skills / library / projects ────────────────────────────────────

#[tokio::test]
async fn config_get_post() {
    let h = start("config", vec![], Opts::default()).await;
    let (_, body) = h.get_json("/api/config").await;
    assert_eq!(body["agent"], "Aturan agent awal.");
    assert_eq!(body["soul"], "Jiwa awal.");
    assert_eq!(body["provider"], "custom");
    assert_eq!(body["model"], "test-model");

    let (_, body) = h
        .post_json("/api/config", json!({"agent": "Aturan baru."}))
        .await;
    assert_eq!(
        body["message"],
        "Configuration saved and system prompt refreshed."
    );
    assert_eq!(
        std::fs::read_to_string(h.root.join("AGENT.md")).unwrap(),
        "Aturan baru."
    );
    // soul tidak berubah (tidak dikirim)
    assert_eq!(
        std::fs::read_to_string(h.root.join("SOUL.md")).unwrap(),
        "Jiwa awal."
    );
}

#[tokio::test]
async fn skills_list_get_toggle_traversal() {
    let h = start("skills", vec![], Opts::default()).await;
    let (_, body) = h.get_json("/api/skills").await;
    let skills = body["skills"].as_array().unwrap();
    let demo = skills.iter().find(|s| s["name"] == "demo").unwrap();
    assert_eq!(demo["enabled"], true);
    assert_eq!(demo["description"], "Skill demo untuk test");
    let off = skills.iter().find(|s| s["name"] == "off").unwrap();
    assert_eq!(off["enabled"], false);
    assert_eq!(off["rawName"], "off.disabled");

    let (_, body) = h.get_json("/api/skills/demo").await;
    assert!(body["content"].as_str().unwrap().contains("Skill Demo"));

    let (status, body) = h.get_json("/api/skills/tidakada").await;
    assert_eq!(status, 404);
    assert_eq!(body["error"], "Skill not found");

    // Traversal ditolak.
    let (status, _) = h.get_json("/api/skills/..%2F..%2FAGENT.md").await;
    assert_eq!(status, 404);
    let (status, _) = h
        .post_json(
            "/api/skills/toggle",
            json!({"name": "../demo", "enabled": false}),
        )
        .await;
    assert_eq!(status, 400);

    // Toggle off lalu on; no-op tetap sukses.
    let (_, body) = h
        .post_json(
            "/api/skills/toggle",
            json!({"name": "demo", "enabled": false}),
        )
        .await;
    assert_eq!(body["enabled"], false);
    assert!(h.root.join("skill/demo.disabled").is_dir());
    let (_, body) = h
        .post_json(
            "/api/skills/toggle",
            json!({"name": "demo", "enabled": false}),
        )
        .await;
    assert_eq!(body["success"], true);
    let (_, _) = h
        .post_json(
            "/api/skills/toggle",
            json!({"name": "demo", "enabled": true}),
        )
        .await;
    assert!(h.root.join("skill/demo").is_dir());
}

#[tokio::test]
async fn library_list_file_traversal() {
    let h = start("library", vec![], Opts::default()).await;
    let (_, body) = h.get_json("/api/library").await;
    let topics = body["topics"].as_array().unwrap();
    assert_eq!(topics[0]["name"], "topik");
    let files = topics[0]["subtopics"][0]["files"].as_array().unwrap();
    assert_eq!(files[0]["name"], "catatan.md");
    assert_eq!(files[0]["relPath"], "topik/sub/catatan.md");
    assert!(files[0]["mtime"].as_str().unwrap().ends_with('Z'));

    let (_, body) = h
        .get_json("/api/library/file?path=topik%2Fsub%2Fcatatan.md")
        .await;
    assert_eq!(body["content"], "isi catatan library");

    let (status, body) = h.get_json("/api/library/file").await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "path parameter required");

    let (status, _) = h.get_json("/api/library/file?path=..%2FAGENT.md").await;
    assert_eq!(status, 404);
    let (status, _) = h
        .get_json("/api/library/file?path=topik%2Ftidakada.md")
        .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn projects_crud() {
    let h = start("projects", vec![], Opts::default()).await;
    let (_, body) = h.get_json("/api/projects").await;
    assert_eq!(body["projects"], json!([]));

    let (status, body) = h
        .post_json(
            "/api/projects",
            json!({
                "projectName": "proyek-a",
                "tasks": [{"id": "task_1", "description": "Langkah satu", "depends_on": []}]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["project"]["name"], "proyek-a");
    assert_eq!(body["project"]["tasks"][0]["status"], "PENDING");

    let (_, body) = h.get_json("/api/projects").await;
    assert_eq!(body["projects"][0]["name"], "proyek-a");
    assert_eq!(body["projects"][0]["project_name"], "proyek-a");

    let (_, body) = h.get_json("/api/projects/proyek-a").await;
    assert_eq!(body["project"]["tasks"][0]["description"], "Langkah satu");

    let (status, body) = h.get_json("/api/projects/tidakada").await;
    assert_eq!(status, 404);
    assert_eq!(body["error"], "Project not found");
}

// ── Metrics / terminal ──────────────────────────────────────────────────────

#[tokio::test]
async fn metrics_shape() {
    let h = start("metrics", vec![], Opts::default()).await;
    let (status, body) = h.get_json("/api/system/metrics").await;
    assert_eq!(status, 200);
    assert_eq!(body["success"], true);
    assert!(body["timestamp"].as_u64().unwrap() > 0);
    assert!(body["cpusCount"].as_u64().unwrap() >= 1);
    assert!(body["cpuModel"].as_str().is_some());
    assert!(body["loadAvg"].as_str().unwrap().contains('.'));
    assert!(body["memory"]["percent"].as_u64().is_some());
}

#[tokio::test]
async fn terminal_allowlist() {
    let h = start("terminal", vec![], Opts::default()).await;
    let (status, body) = h
        .post_json(
            "/api/terminal/exec",
            json!({"command": "echo halo-terminal"}),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["success"], true);
    assert!(body["stdout"].as_str().unwrap().contains("halo-terminal"));
    assert_eq!(body["exitCode"], 0);

    let (status, body) = h
        .post_json("/api/terminal/exec", json!({"command": "shutdown now"}))
        .await;
    assert_eq!(status, 403);
    assert_eq!(body["error"], "Perintah tidak diizinkan: shutdown");
    assert!(body["hint"].as_str().unwrap().contains("perintah aman"));

    let (status, body) = h
        .post_json("/api/terminal/exec", json!({"command": "  "}))
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "Command is required");
}

#[tokio::test]
async fn terminal_rate_limit() {
    let h = start("terminal-rate", vec![], Opts::default()).await;
    for i in 1..=20 {
        let (status, _) = h
            .post_json("/api/terminal/exec", json!({"command": "echo x"}))
            .await;
        assert_eq!(status, 200, "request {i}");
    }
    let (status, body) = h
        .post_json("/api/terminal/exec", json!({"command": "echo x"}))
        .await;
    assert_eq!(status, 429);
    assert_eq!(body["error"], "Rate limit: maks 20 perintah/menit.");
}

// ── Provider ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn provider_get_shape() {
    let h = start("provider-get", vec![], Opts::default()).await;
    let (status, body) = h.get_json("/api/provider").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["activeProvider"], "custom");
    assert_eq!(body["meta"]["key"], "custom");
    assert_eq!(body["currentModel"], "test-model");
    assert_eq!(body["providers"]["groq"]["label"], "Groq");
    assert!(body["models"].is_array());
}

#[tokio::test]
async fn provider_post_switch_rebuilds() {
    let h = start("provider-post", vec![], Opts::default()).await;
    let (status, body) = h
        .post_json(
            "/api/provider",
            json!({"provider": "groq", "model": "llama-test", "apiKey": "sk-rahasia"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["message"], "Switched provider to groq (llama-test)");

    // config.yml tertulis (bukan .env).
    let cfg = std::fs::read_to_string(h.root.join("config.yml")).unwrap();
    assert!(cfg.contains("MODEL_PROVIDER: groq"), "{cfg}");
    assert!(cfg.contains("MODEL_NAME: llama-test"), "{cfg}");
    assert!(!h.root.join(".env").exists());

    // Rebuild callback menerima pasangan lengkap.
    {
        let calls = h.rebuild_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains(&("MODEL_API".to_string(), "sk-rahasia".to_string())));
    }

    // Env snapshot baru aktif di health.
    let (_, body) = h.get_json("/api/health").await;
    assert_eq!(body["provider"], "groq");
    assert_eq!(body["model"], "llama-test");
}

// ── Upload / analyze ────────────────────────────────────────────────────────

#[tokio::test]
async fn upload_and_serve_uploads() {
    let h = start("upload", vec![], Opts::default()).await;
    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(b"isi file upload".to_vec())
            .file_name("catatan.txt")
            .mime_str("text/plain")
            .unwrap(),
    );
    let resp = h
        .client
        .post(format!("{}/api/upload", h.base))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "file");
    assert_eq!(body["filename"], "catatan.txt");
    assert_eq!(body["extension"], ".txt");
    assert_eq!(body["size"], 15);
    let stored = body["storedName"].as_str().unwrap().to_string();
    assert!(stored.starts_with("web_") && stored.ends_with(".txt"));

    let resp = h
        .client
        .get(format!("{}/uploads/{stored}", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text().await.unwrap(), "isi file upload");

    // Traversal + tidak ada → 404.
    let resp = h
        .client
        .get(format!("{}/uploads/..%2FAGENT.md", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);
    let resp = h
        .client
        .get(format!("{}/uploads/tidakada.txt", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);
}

#[tokio::test]
async fn upload_no_file_and_analyze() {
    let h = start(
        "analyze",
        vec![ai("Analisis: file berisi sapaan.")],
        Opts::default(),
    )
    .await;
    // Tanpa file → 400.
    let form = reqwest::multipart::Form::new().text("sessionId", "abc");
    let resp = h
        .client
        .post(format!("{}/api/upload", h.base))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "No file uploaded");

    // Analyze tanpa sessionId → 400.
    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(b"halo dunia".to_vec())
            .file_name("halo.txt")
            .mime_str("text/plain")
            .unwrap(),
    );
    let resp = h
        .client
        .post(format!("{}/api/analyze-file", h.base))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "sessionId required");

    // Analyze teks sukses.
    let id = h.create_session().await;
    let form = reqwest::multipart::Form::new()
        .text("sessionId", id.clone())
        .text("prompt", "Ringkas file ini")
        .part(
            "file",
            reqwest::multipart::Part::bytes(b"halo dunia".to_vec())
                .file_name("halo.txt")
                .mime_str("text/plain")
                .unwrap(),
        );
    let resp = h
        .client
        .post(format!("{}/api/analyze-file", h.base))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "file_analysis");
    assert_eq!(body["content"], "Analisis: file berisi sapaan.");
    assert_eq!(body["fileInfo"]["filename"], "halo.txt");
    assert_eq!(body["sessionId"], id);
}

// ── Gateways / cron ─────────────────────────────────────────────────────────

#[tokio::test]
async fn gateways_redact_and_preserve_secret() {
    let h = start("gateways", vec![], Opts::default()).await;
    let (status, body) = h.get_json("/api/gateways").await;
    assert_eq!(status, 200, "{body}");
    let gateways = body["gateways"].as_array().unwrap();
    let tg = gateways.iter().find(|g| g["id"] == "telegram").unwrap();
    let redacted = tg["config"]["token"].as_str().unwrap().to_string();
    assert_ne!(redacted, "123456:SECRETTOKENVALUE");
    assert!(redacted.contains("-..."), "{redacted}");
    assert_eq!(tg["config"]["allowedIds"], "111");
    assert_eq!(tg["running"], false);
    let wa = gateways.iter().find(|g| g["id"] == "whatsapp").unwrap();
    assert_eq!(wa["config"]["phoneNumber"], "628123");

    // Simpan dengan token ter-redact: secret asli tidak tertimpa.
    let (status, body) = h
        .post_json(
            "/api/gateways",
            json!({"gateways": [{
                "id": "telegram",
                "enabled": true,
                "config": {"token": redacted, "allowedIds": "111, 222"}
            }, {
                "id": "tidakada",
                "enabled": true,
                "config": {}
            }]}),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["message"], "Gateways saved.");
    let cfg_raw = std::fs::read_to_string(h.root.join("gateway/config.yml")).unwrap();
    assert!(cfg_raw.contains("SECRETTOKENVALUE"), "{cfg_raw}");
    assert!(cfg_raw.contains("222"), "{cfg_raw}");
    assert!(!cfg_raw.contains("tidakada"), "{cfg_raw}");

    let (_, body) = h.get_json("/api/gateways").await;
    let tg = body["gateways"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["id"] == "telegram")
        .unwrap()
        .clone();
    assert_eq!(tg["enabled"], true);
    assert_eq!(tg["config"]["allowedIds"], "111, 222");
}

#[tokio::test]
async fn gateways_invalid_and_start_stop_errors() {
    let h = start("gateways-err", vec![], Opts::default()).await;
    let (status, body) = h
        .post_json("/api/gateways", json!({"action": "ngawur"}))
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "Invalid gateway action/payload");

    let (status, body) = h
        .post_json(
            "/api/gateways",
            json!({"action": "start", "platform": "tidakada"}),
        )
        .await;
    assert_eq!(status, 500);
    assert!(body["error"].as_str().unwrap().contains("tidakada"));

    let (status, _) = h
        .post_json(
            "/api/gateways",
            json!({"action": "stop", "platform": "telegram"}),
        )
        .await;
    assert_eq!(status, 500);
}

#[tokio::test]
async fn cron_crud() {
    let h = start("cron", vec![], Opts::default()).await;
    let (_, body) = h.get_json("/api/cron").await;
    assert_eq!(body["jobs"], json!([]));

    let (status, body) = h
        .post_json(
            "/api/cron",
            json!({
                "name": "pagi",
                "schedule": "0 7 * * *",
                "prompt": "Sapa pagi",
                "platform": "telegram",
                "chatId": "999",
                "enabled": true
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["job"]["name"], "pagi");
    assert_eq!(body["job"]["chatId"], "999");

    let (_, body) = h.get_json("/api/cron").await;
    assert_eq!(body["jobs"].as_array().unwrap().len(), 1);

    let resp = h
        .client
        .delete(format!("{}/api/cron/pagi", h.base))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["success"], true);
    let (_, body) = h.get_json("/api/cron").await;
    assert_eq!(body["jobs"], json!([]));
}

// ── Swarm ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn swarm_lifecycle_config_chat() {
    let h = start(
        "swarm",
        vec![ai("Halo dari container!")],
        Opts {
            swarm_mock: true,
            ..Default::default()
        },
    )
    .await;
    let (status, body) = h
        .post_json("/api/swarm/create", json!({"id": "agen-1"}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["message"], "Container agen-1 created.");
    assert!(h.root.join(".emora/containers/agen-1/memory").is_dir());
    assert!(h.root.join(".emora/containers/agen-1/AGENT.md").exists());

    // Simpan config dengan secret, lalu GET harus ter-redact.
    let (_, body) = h
        .post_json(
            "/api/swarm/config/agen-1",
            json!({
                "model_provider": "groq",
                "model_name": "llama-test",
                "model_url": "",
                "model_api": "sk-swarm-secret",
                "telegram_token": "999:TGSECRET",
                "gateway_enabled": false
            }),
        )
        .await;
    assert_eq!(body["success"], true);
    let (_, body) = h.get_json("/api/swarm/config/agen-1").await;
    assert_ne!(body["model_api"], "sk-swarm-secret");
    assert!(body["model_api"].as_str().unwrap().contains("-..."));
    assert_ne!(body["telegram_token"], "999:TGSECRET");
    assert_eq!(body["model_name"], "llama-test");
    let redacted_api = body["model_api"].as_str().unwrap().to_string();

    // POST balik nilai ter-redact: secret asli tetap.
    let (_, _) = h
        .post_json(
            "/api/swarm/config/agen-1",
            json!({"model_api": redacted_api, "model_name": "llama-baru"}),
        )
        .await;
    let raw = std::fs::read_to_string(h.root.join(".emora/containers/agen-1/config.json")).unwrap();
    assert!(raw.contains("sk-swarm-secret"), "{raw}");
    assert!(raw.contains("llama-baru"), "{raw}");
    // gateways.config.json turunan tertulis.
    assert!(h
        .root
        .join(".emora/containers/agen-1/gateways.config.json")
        .exists());

    // List mentah.
    let (_, body) = h.get_json("/api/swarm/list").await;
    let list = body.as_array().unwrap();
    assert_eq!(list[0]["id"], "agen-1");
    assert_eq!(list[0]["status"], "stopped");
    assert_eq!(list[0]["pid"], Value::Null);
    assert!(list[0]["logs"].is_array());

    // Chat mock.
    let (status, body) = h
        .post_json(
            "/api/swarm/chat",
            json!({"id": "agen-1", "message": "halo container"}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["type"], "swarm_chat");
    assert_eq!(body["content"], "Halo dari container!");
    assert_eq!(body["sessionId"], "swarm_agen-1");

    // Stop saat tidak jalan → 400 {error:message}.
    let (status, body) = h
        .post_json("/api/swarm/stop", json!({"id": "agen-1"}))
        .await;
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("not running"));

    // Delete tanpa cek success.
    let (_, body) = h
        .post_json("/api/swarm/delete", json!({"id": "agen-1"}))
        .await;
    assert_eq!(body["message"], "Container agen-1 deleted.");
    assert!(!h.root.join(".emora/containers/agen-1").exists());
}

#[tokio::test]
async fn swarm_validation() {
    let h = start("swarm-valid", vec![], Opts::default()).await;
    let (status, body) = h.post_json("/api/swarm/create", json!({})).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "Container ID is required");

    let (status, _) = h
        .post_json("/api/swarm/create", json!({"id": "../jahat"}))
        .await;
    assert_eq!(status, 400);

    let (status, body) = h.post_json("/api/swarm/chat", json!({"id": "x"})).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "id and message required");
}

// ── Static / SPA / auth / stream-pm ─────────────────────────────────────────

#[tokio::test]
async fn static_source_restricted_and_spa() {
    let h = start("static", vec![], Opts::default()).await;
    let resp = h.client.get(format!("{}/", h.base)).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.text().await.unwrap().contains("INDEX-SOURCE-MARKER"));

    let resp = h
        .client
        .get(format!("{}/src/main.js", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.text().await.unwrap().contains("main-source"));

    let resp = h
        .client
        .get(format!("{}/favicon.svg", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.text().await.unwrap().contains("favicon"));

    // server.js/package.json TIDAK tersaji (SPA fallback index).
    for path in ["/server.js", "/package.json", "/halaman/apa-pun"] {
        let resp = h
            .client
            .get(format!("{}{path}", h.base))
            .send()
            .await
            .unwrap();
        let text = resp.text().await.unwrap();
        assert!(text.contains("INDEX-SOURCE-MARKER"), "{path}: {text}");
        assert!(!text.contains("SECRET-MARKER"), "{path}");
    }

    // Traversal src ditolak.
    let resp = h
        .client
        .get(format!("{}/src/..%2Fserver.js", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);

    // /api tak dikenal → 404 JSON.
    let (status, body) = h.get_json("/api/tidakada").await;
    assert_eq!(status, 404);
    assert_eq!(body["error"], "Not found");
}

#[tokio::test]
async fn static_dist_mode() {
    let h = start(
        "static-dist",
        vec![],
        Opts {
            dist: true,
            ..Default::default()
        },
    )
    .await;
    let resp = h.client.get(format!("{}/", h.base)).send().await.unwrap();
    assert!(resp.text().await.unwrap().contains("INDEX-DIST-MARKER"));
    let resp = h
        .client
        .get(format!("{}/assets/app.js", h.base))
        .send()
        .await
        .unwrap();
    assert!(resp.text().await.unwrap().contains("dist-app"));
    let resp = h
        .client
        .get(format!("{}/server.js", h.base))
        .send()
        .await
        .unwrap();
    let text = resp.text().await.unwrap();
    assert!(text.contains("INDEX-DIST-MARKER"));
    assert!(!text.contains("SECRET-MARKER"));
}

#[tokio::test]
async fn auth_token_protects_api() {
    let h = start(
        "auth",
        vec![],
        Opts {
            token: Some("rahasia-token".into()),
            ..Default::default()
        },
    )
    .await;
    // Tanpa token → 401 JSON.
    let (status, body) = h.get_json("/api/health").await;
    assert_eq!(status, 401);
    assert_eq!(body["error"], "Unauthorized");

    // Header Bearer → 200.
    let resp = h
        .client
        .get(format!("{}/api/health", h.base))
        .header("Authorization", "Bearer rahasia-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);

    // Query token → 200.
    let (status, _) = h.get_json("/api/health?token=rahasia-token").await;
    assert_eq!(status, 200);

    // Token salah → 401; static tetap terbuka.
    let (status, _) = h.get_json("/api/health?token=salah").await;
    assert_eq!(status, 401);
    let resp = h.client.get(format!("{}/", h.base)).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
}

#[tokio::test]
async fn bg_tasks_and_stream_pm_connected() {
    let h = start("stream-pm", vec![], Opts::default()).await;
    let (status, body) = h.get_json("/api/bg-tasks").await;
    assert_eq!(status, 200);
    assert_eq!(body, json!({"active": []}));

    let resp = h
        .client
        .get(format!("{}/stream-pm", h.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut stream = resp.bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("chunk pertama stream-pm")
        .expect("stream tidak kosong")
        .unwrap();
    let events = sse_events(&String::from_utf8_lossy(&first));
    assert_eq!(events[0]["type"], "connected");
    assert_eq!(events[0]["message"], "Terhubung ke stream project manager.");
    // Putus (drop stream).
    drop(stream);
}

#[tokio::test]
async fn cors_preflight_permissive() {
    let h = start("cors", vec![], Opts::default()).await;
    let resp = h
        .client
        .request(reqwest::Method::OPTIONS, format!("{}/api/health", h.base))
        .header("Origin", "http://contoh.local")
        .header("Access-Control-Request-Method", "GET")
        .send()
        .await
        .unwrap();
    assert!(resp.headers().get("access-control-allow-origin").is_some());
}
