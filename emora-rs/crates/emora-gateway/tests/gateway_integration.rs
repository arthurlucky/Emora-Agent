//! Test integrasi gateway Fase 7 — semua offline.
//!
//! Transport diuji melawan mock HTTP/websocket lokal di 127.0.0.1 dan
//! fake WhatsApp sidecar (script Node kecil). Token yang dipakai palsu;
//! tidak ada koneksi ke Telegram/Discord/Slack/Matrix/WhatsApp asli.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use emora_engine::{BoxFuture, ChatConfig, ChatEngine, ChatLlm, ThinkingMode};
use emora_gateway::config::PlatformConfig;
use emora_gateway::cron::{CronHooks, CronJob, CronStore};
use emora_gateway::discord::{approval_components, DiscordChannel, DiscordRest};
use emora_gateway::handler::{
    handle_core_command, ApprovalGate, ChatHandler, CommandOutcome, CoreOutcome, TurnUi,
};
use emora_gateway::hub::{EngineFactory, EnvGet, GatewayDeps, Hub};
use emora_gateway::manager::Manager;
use emora_gateway::matrix::{parse_sync_events, MatrixClient};
use emora_gateway::send::{parse_send_args, send_one_shot};
use emora_gateway::session::{approval_content, SessionMap, TurnStateManager};
use emora_gateway::slack::{approval_blocks, SlackChannel, SlackClient};
use emora_gateway::telegram::BotApi;
use emora_gateway::tools::register_gateway_tools;
use emora_gateway::whatsapp::WhatsAppChannel;
use emora_provider::{AiMessage, Message, ProviderError, ToolCall, ToolDefinition};
use emora_tools::{Tool, ToolContext, ToolRegistry};

// ── Helpers umum ────────────────────────────────────────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "emora-gateway-it-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("memory")).unwrap();
    std::fs::write(dir.join("SOUL.md"), "Kamu Emora yang ramah.").unwrap();
    std::fs::write(dir.join("AGENT.md"), "Aturan agent: jawab jujur.").unwrap();
    std::fs::write(dir.join("AGENT_LITE.md"), "Aturan lite.").unwrap();
    dir
}

/// Env proses global: test yang mengubahnya diserialkan.
async fn env_guard() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

async fn wait_until<F: FnMut() -> bool>(mut check: F, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        if check() {
            return;
        }
        if tokio::time::Instant::now() > deadline {
            panic!("timeout menunggu: {what}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct MockLlm {
    responses: Mutex<VecDeque<AiMessage>>,
    calls: AtomicUsize,
}

impl MockLlm {
    fn new(responses: Vec<AiMessage>) -> Arc<Self> {
        Arc::new(MockLlm {
            responses: Mutex::new(responses.into()),
            calls: AtomicUsize::new(0),
        })
    }
}

impl ChatLlm for MockLlm {
    fn invoke<'a>(
        &'a self,
        _messages: &'a [Message],
        _tools: &'a [ToolDefinition],
    ) -> BoxFuture<'a, Result<AiMessage, ProviderError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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

struct FakeBash {
    counter: Arc<AtomicUsize>,
}

impl Tool for FakeBash {
    fn name(&self) -> &str {
        "bash"
    }
    fn description(&self) -> &str {
        "Bash palsu untuk test approval"
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"command": {"type": "string"}}})
    }
    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        self.counter.fetch_add(1, Ordering::SeqCst);
        format!("bash-ok: {}", args["command"].as_str().unwrap_or(""))
    }
}

fn make_deps(
    root: &Path,
    llm: Arc<MockLlm>,
    env_map: HashMap<String, String>,
    bash_counter: Arc<AtomicUsize>,
) -> (Arc<GatewayDeps>, Arc<Hub>) {
    let root = root.to_path_buf();
    let memory_dir = root.join("memory");
    let llm_dyn: Arc<dyn ChatLlm> = llm;
    let factory_root = root.clone();
    let factory_memory = memory_dir.clone();
    let factory_llm = llm_dyn.clone();
    let engine_factory: EngineFactory = Arc::new(move |session_id: &str| {
        let mut cfg = ChatConfig::new(factory_root.clone());
        cfg.memory_dir = factory_memory.clone();
        cfg.title_upgrade = false;
        cfg.retry_delay_scale = 0.0;
        cfg.thinking = Some(ThinkingMode::Auto);
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(FakeBash {
            counter: bash_counter.clone(),
        }));
        let mut ctx = ToolContext::with_dirs(factory_root.clone(), factory_root.clone());
        ctx.session_id = session_id.to_string();
        Ok(ChatEngine::new(
            cfg,
            factory_llm.clone(),
            Arc::new(registry),
            ctx,
        ))
    });
    let env: EnvGet = Arc::new(move |key: &str| env_map.get(key).cloned());
    let deps = Arc::new(GatewayDeps {
        root,
        memory_dir,
        env,
        engine_factory,
        llm: Some(llm_dyn),
    });
    (deps, Hub::new())
}

fn simple_deps(
    root: &Path,
    responses: Vec<AiMessage>,
) -> (Arc<GatewayDeps>, Arc<Hub>, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let (deps, hub) = make_deps(
        root,
        MockLlm::new(responses),
        HashMap::new(),
        counter.clone(),
    );
    (deps, hub, counter)
}

fn make_handler(
    deps: Arc<GatewayDeps>,
    hub: Arc<Hub>,
    platform: &str,
    label: &str,
) -> Arc<ChatHandler> {
    let root = deps.root.clone();
    Arc::new(ChatHandler {
        deps,
        hub,
        platform: platform.to_string(),
        label: label.to_string(),
        turns: Arc::new(TurnStateManager::new(platform)),
        sessions: Arc::new(SessionMap::load(
            root.join(format!("gateway/{platform}/session-map.json")),
        )),
        approvals: Arc::new(ApprovalGate::new()),
        cron_store: Arc::new(CronStore::with_path(root.join("gateway/cron/jobs.json"))),
        cron_hooks: CronHooks::none(),
    })
}

#[derive(Clone, Default)]
struct Capture {
    sends: Arc<Mutex<Vec<String>>>,
    approvals: Arc<Mutex<Vec<(String, String)>>>,
}

impl Capture {
    fn ui(&self) -> Arc<TurnUi> {
        let sends = self.sends.clone();
        let approvals = self.approvals.clone();
        Arc::new(TurnUi {
            send: Arc::new(move |text: String| {
                let sends = sends.clone();
                Box::pin(async move {
                    sends.lock().unwrap().push(text);
                    Ok(())
                }) as BoxFuture<'static, Result<(), String>>
            }),
            approval: Arc::new(move |content: String, nonce: String| {
                let approvals = approvals.clone();
                Box::pin(async move {
                    approvals.lock().unwrap().push((content, nonce));
                }) as BoxFuture<'static, ()>
            }),
            progress: Arc::new(|_| Box::pin(async {})),
        })
    }
}

fn reply_text(outcome: CommandOutcome) -> String {
    match outcome {
        CommandOutcome::Reply(text) => text,
        CommandOutcome::NotCommand => panic!("bukan perintah gateway"),
    }
}

fn identity(text: &str) -> String {
    text.to_string()
}

// ── Mock HTTP ───────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Record {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Record {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

struct MockResponse {
    status: u16,
    body: Vec<u8>,
    delay_ms: u64,
}

fn json_response(value: Value) -> MockResponse {
    MockResponse {
        status: 200,
        body: serde_json::to_vec(&value).unwrap(),
        delay_ms: 0,
    }
}

fn delayed_json(value: Value, delay_ms: u64) -> MockResponse {
    MockResponse {
        status: 200,
        body: serde_json::to_vec(&value).unwrap(),
        delay_ms,
    }
}

struct MockHttp {
    base: String,
    records: Arc<Mutex<Vec<Record>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl MockHttp {
    async fn start<F>(handler: F) -> Self
    where
        F: Fn(&Record) -> MockResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let records = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(handler);
        let task_records = records.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let records = task_records.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    handle_http_conn(stream, records, handler).await;
                });
            }
        });
        MockHttp {
            base: format!("http://{addr}"),
            records,
            task: Some(task),
        }
    }

    fn records(&self) -> Vec<Record> {
        self.records.lock().unwrap().clone()
    }

    fn find(&self, needle: &str) -> Vec<Record> {
        self.records()
            .into_iter()
            .filter(|r| r.path.contains(needle))
            .collect()
    }
}

async fn handle_http_conn(
    mut stream: TcpStream,
    records: Arc<Mutex<Vec<Record>>>,
    handler: Arc<dyn Fn(&Record) -> MockResponse + Send + Sync>,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if buf.len() > 1024 * 1024 {
            return;
        }
    };
    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_text.lines();
    let request_line = lines.next().unwrap_or_default().to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    let mut expect_continue = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let value = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            if key.eq_ignore_ascii_case("expect") && value.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            }
            headers.push((key, value));
        }
    }
    if expect_continue {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(content_length);
    let record = Record {
        method,
        path,
        headers,
        body,
    };
    records.lock().unwrap().push(record.clone());
    let response = handler(&record);
    if response.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(response.delay_ms)).await;
    }
    let reason = if response.status == 200 {
        "OK"
    } else {
        "Error"
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        response.status,
        reason,
        response.body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&response.body).await;
    let _ = stream.shutdown().await;
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ── Mock websocket ──────────────────────────────────────────────────────────

struct WsMock {
    url: String,
    frames: Arc<Mutex<Vec<Value>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for WsMock {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl WsMock {
    fn frames(&self) -> Vec<Value> {
        self.frames.lock().unwrap().clone()
    }
}

async fn discord_ws_mock() -> WsMock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let task_frames = frames.clone();
    let task = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let (mut write, mut read) = ws.split();
        let hello = json!({"op": 10, "d": {"heartbeat_interval": 100}});
        if write
            .send(WsMessage::Text(hello.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        while let Some(Ok(msg)) = read.next().await {
            let WsMessage::Text(text) = msg else {
                continue;
            };
            let frame: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            task_frames.lock().unwrap().push(frame.clone());
            match frame.get("op").and_then(|v| v.as_i64()) {
                Some(2) => {
                    let ready = json!({
                        "op": 0, "s": 1, "t": "READY",
                        "d": {
                            "session_id": "sess-1",
                            "resume_gateway_url": "ws://127.0.0.1:9",
                            "user": {"id": "bot1", "username": "emorabot"}
                        }
                    });
                    let message = json!({
                        "op": 0, "s": 2, "t": "MESSAGE_CREATE",
                        "d": {
                            "id": "msg1",
                            "channel_id": "chan1",
                            "guild_id": "guild1",
                            "content": "halo emora tolong jawab pesan discord ini sekarang",
                            "author": {"id": "user1", "username": "user", "bot": false}
                        }
                    });
                    let _ = write.send(WsMessage::Text(ready.to_string().into())).await;
                    let _ = write
                        .send(WsMessage::Text(message.to_string().into()))
                        .await;
                }
                Some(1) => {
                    let ack = json!({"op": 11, "d": null});
                    let _ = write.send(WsMessage::Text(ack.to_string().into())).await;
                }
                _ => {}
            }
        }
    });
    WsMock {
        url: format!("ws://{addr}"),
        frames,
        task: Some(task),
    }
}

async fn slack_ws_mock() -> WsMock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let task_frames = frames.clone();
    let task = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let (mut write, mut read) = ws.split();
        let hello = json!({"type": "hello", "num_connections": 1});
        if write
            .send(WsMessage::Text(hello.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        let envelope = json!({
            "envelope_id": "env1",
            "type": "events_api",
            "accepts_response_payload": false,
            "payload": {
                "event": {
                    "type": "message",
                    "channel": "C1",
                    "user": "U1",
                    "text": "halo emora tolong jawab pesan slack ini sekarang",
                    "ts": "123.456"
                }
            }
        });
        if write
            .send(WsMessage::Text(envelope.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
        while let Some(Ok(msg)) = read.next().await {
            if let WsMessage::Text(text) = msg {
                let frame: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                task_frames.lock().unwrap().push(frame);
            }
        }
    });
    WsMock {
        url: format!("ws://{addr}"),
        frames,
        task: Some(task),
    }
}

// ── Transport REST ──────────────────────────────────────────────────────────

#[tokio::test]
async fn telegram_bot_api_mock_http() {
    let root = temp_root("telegram-api");
    let server = MockHttp::start(|record| {
        if record.path.ends_with("/getMe") {
            json_response(json!({"ok": true, "result": {"id": 999, "username": "emora_bot"}}))
        } else if record.path.ends_with("/getUpdates") {
            json_response(json!({"ok": true, "result": [{
                "update_id": 7,
                "message": {"message_id": 1, "chat": {"id": 123, "type": "private"},
                            "from": {"id": 123}, "text": "halo"}
            }]}))
        } else if record.path.ends_with("/sendPhoto") {
            json_response(json!({"ok": true, "result": {"message_id": 3}}))
        } else {
            json_response(json!({"ok": true, "result": {"message_id": 2}}))
        }
    })
    .await;
    let api = BotApi::with_base("123:fake-token", &server.base);
    let me = api.get_me().await.unwrap();
    assert_eq!(me["username"], "emora_bot");
    let updates = api.get_updates(0, 1).await.unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["update_id"], 7);
    api.send_message("123", "halo balik", Some("Markdown"), None)
        .await
        .unwrap();

    let photo = root.join("pic.png");
    std::fs::write(&photo, b"\x89PNG-fake-bytes").unwrap();
    let sent = api.send_file("123", &photo, "").await;
    assert!(!sent.contains('❌'), "{sent}");

    let records = server.records();
    assert!(records.iter().any(|r| r.path == "/bot123:fake-token/getMe"));
    let send = records
        .iter()
        .find(|r| r.path.ends_with("/sendMessage"))
        .unwrap();
    assert_eq!(send.json()["chat_id"], 123);
    assert_eq!(send.json()["parse_mode"], "Markdown");
    let upload = records
        .iter()
        .find(|r| r.path.ends_with("/sendPhoto"))
        .unwrap();
    assert!(upload
        .header("content-type")
        .unwrap_or_default()
        .contains("multipart/form-data"));
    assert!(
        upload.text().contains("name=\"photo\""),
        "{}",
        upload.text()
    );
    assert!(upload.text().contains("pic.png"));
    assert!(upload.text().contains("PNG-fake-bytes"));
}

#[tokio::test]
async fn matrix_client_mock_http_and_parser() {
    let sync_body = json!({
        "next_batch": "batch-2",
        "rooms": {"join": {"!room:example.org": {"timeline": {"events": [
            {"type": "m.room.message", "sender": "@user:example.org",
             "content": {"msgtype": "m.text", "body": "halo matrix"}},
            {"type": "m.room.message", "sender": "@emora:example.org",
             "content": {"msgtype": "m.text", "body": "pesan sendiri"}},
            {"type": "m.room.message", "sender": "@user:example.org",
             "content": {"msgtype": "m.notice", "body": "abaikan"}}
        ]}}}}
    });
    let server = MockHttp::start(move |record| {
        if record.path.contains("/sync") {
            json_response(sync_body.clone())
        } else {
            json_response(json!({"event_id": "$event1"}))
        }
    })
    .await;
    let client = MatrixClient::new(&server.base, "fake-matrix-token", "@emora:example.org");
    let sync = client.sync(None, true).await.unwrap();
    assert_eq!(sync["next_batch"], "batch-2");
    let events = parse_sync_events(&sync, "@emora:example.org");
    assert_eq!(
        events,
        vec![(
            "!room:example.org".to_string(),
            "@user:example.org".to_string(),
            "halo matrix".to_string()
        )]
    );
    client
        .send_text("!room:example.org", "jawaban matrix")
        .await
        .unwrap();

    let records = server.records();
    let sync_req = records.iter().find(|r| r.path.contains("/sync")).unwrap();
    assert_eq!(sync_req.method, "GET");
    assert!(sync_req.path.contains("timeout=30000"), "{}", sync_req.path);
    assert!(sync_req.path.contains("filter="), "{}", sync_req.path);
    assert_eq!(
        sync_req.header("authorization"),
        Some("Bearer fake-matrix-token")
    );
    let send_req = records
        .iter()
        .find(|r| r.path.contains("/send/m.room.message/"))
        .unwrap();
    assert_eq!(send_req.method, "PUT");
    assert!(
        send_req.path.contains("%21room%3Aexample.org"),
        "{}",
        send_req.path
    );
    assert_eq!(send_req.json()["msgtype"], "m.text");
    assert_eq!(send_req.json()["body"], "jawaban matrix");
}

#[tokio::test]
async fn slack_client_mock_http() {
    let server = MockHttp::start(|record| {
        if record.path.ends_with("/apps.connections.open") {
            json_response(json!({"ok": true, "url": "ws://127.0.0.1:9/socket"}))
        } else {
            json_response(json!({"ok": true, "ts": "123.456"}))
        }
    })
    .await;
    let client = SlackClient::with_base("xoxb-fake", "xapp-fake", &server.base);
    let url = client.open_socket().await.unwrap();
    assert_eq!(url, "ws://127.0.0.1:9/socket");
    client
        .post_message(
            "C1",
            "minta izin",
            Some(approval_blocks("minta izin", "nonce1")),
        )
        .await
        .unwrap();

    let records = server.records();
    let open = records
        .iter()
        .find(|r| r.path.ends_with("/apps.connections.open"))
        .unwrap();
    assert_eq!(open.header("authorization"), Some("Bearer xapp-fake"));
    let post = records
        .iter()
        .find(|r| r.path.ends_with("/chat.postMessage"))
        .unwrap();
    assert_eq!(post.header("authorization"), Some("Bearer xoxb-fake"));
    assert_eq!(post.json()["channel"], "C1");
    assert_eq!(
        post.json()["blocks"][1]["elements"][0]["action_id"],
        "emora_approve_nonce1"
    );
}

#[tokio::test]
async fn discord_rest_mock_http() {
    let server = MockHttp::start(|record| {
        if record.path.ends_with("/typing") {
            MockResponse {
                status: 204,
                body: Vec::new(),
                delay_ms: 0,
            }
        } else {
            json_response(json!({"id": "sent1"}))
        }
    })
    .await;
    let rest = DiscordRest::with_base("fake-discord-token", &server.base);
    rest.send_message(
        "chan1",
        "minta izin",
        Some(approval_components("nonce1")),
        Some("msg1"),
    )
    .await
    .unwrap();
    rest.edit_message("chan1", "sent1", "sudah diedit", Some(json!([])))
        .await
        .unwrap();
    rest.typing("chan1").await;
    rest.interaction_callback(
        "interaction1",
        "fake-interaction-token",
        json!({"type": 7, "data": {"content": "ok", "components": []}}),
    )
    .await
    .unwrap();

    let records = server.records();
    assert!(records
        .iter()
        .all(|r| r.header("authorization") == Some("Bot fake-discord-token")));
    let send = records
        .iter()
        .find(|r| r.method == "POST" && r.path == "/channels/chan1/messages")
        .unwrap();
    assert_eq!(send.json()["message_reference"]["message_id"], "msg1");
    assert_eq!(
        send.json()["components"][0]["components"][0]["custom_id"],
        "emora_approve:nonce1"
    );
    assert!(records
        .iter()
        .any(|r| r.method == "PATCH" && r.path == "/channels/chan1/messages/sent1"));
    assert!(records
        .iter()
        .any(|r| r.path == "/interactions/interaction1/fake-interaction-token/callback"));
}

// ── Handler bersama ─────────────────────────────────────────────────────────

#[tokio::test]
async fn handler_commands_cron_core_and_prompt() {
    let root = temp_root("handler");
    let (deps, hub, _counter) = simple_deps(&root, vec![ai("jawaban handler")]);
    let handler = make_handler(deps.clone(), hub, "telegram", "Telegram");

    let status = reply_text(handler.gateway_command("123", Some("123"), "/status", true));
    assert!(status.contains("EMORA Gateway (Telegram)"), "{status}");
    let mode = reply_text(handler.gateway_command("123", Some("123"), "/mode safe", true));
    assert!(mode.contains("safe"), "{mode}");

    let created = reply_text(handler.gateway_command(
        "123",
        Some("123"),
        "/cron create \"every 30m\" \"cek server\" --name cek",
        true,
    ));
    assert!(created.contains("berhasil dibuat"), "{created}");
    let list = reply_text(handler.gateway_command("123", Some("123"), "/cron list", true));
    assert!(list.contains("*cek*"), "{list}");
    assert_eq!(handler.cron_store.list_jobs().len(), 1);

    let mut session = handler.session_for("123");
    let old = session.clone();
    match handle_core_command(&deps, &mut session, "/new").await {
        CoreOutcome::Reply(text) => assert!(text.contains("Session baru"), "{text}"),
        _ => panic!("/new harus membalas"),
    }
    assert_ne!(session, old);

    let capture = Capture::default();
    handler
        .run_prompt(
            "123",
            Some("123"),
            &session,
            "tolong jawab pertanyaan handler ini dengan lengkap",
            capture.ui(),
            approval_content,
            identity,
            None,
            "kosong",
        )
        .await;
    assert_eq!(
        capture.sends.lock().unwrap().clone(),
        vec!["jawaban handler".to_string()]
    );
}

async fn approval_case(approve: bool) {
    let root = temp_root(if approve {
        "approval-yes"
    } else {
        "approval-no"
    });
    let (deps, hub, counter) = simple_deps(&root, vec![ai_bash(), ai("selesai setelah approval")]);
    let handler = make_handler(deps, hub, "telegram", "Telegram");
    let capture = Capture::default();
    let session = handler.session_for("chat1");
    let task_handler = handler.clone();
    let task_capture = capture.clone();
    let task = tokio::spawn(async move {
        task_handler
            .run_prompt(
                "chat1",
                Some("user1"),
                &session,
                "tolong jalankan perintah bash untuk mengecek status server sekarang",
                task_capture.ui(),
                approval_content,
                identity,
                None,
                "kosong",
            )
            .await;
    });

    let approvals = capture.approvals.clone();
    wait_until(
        || !approvals.lock().unwrap().is_empty(),
        "approval UI tampil",
    )
    .await;
    assert!(capture.approvals.lock().unwrap()[0].0.contains("bash"));

    let wrong = reply_text(handler.gateway_command("chat1", Some("user2"), "/yes", true));
    assert!(wrong.contains("Hanya pengirim"), "{wrong}");
    let answer = reply_text(handler.gateway_command(
        "chat1",
        Some("user1"),
        if approve { "/yes" } else { "/no" },
        true,
    ));
    assert!(
        answer.contains(if approve { "Disetujui" } else { "Ditolak" }),
        "{answer}"
    );
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("turn approval selesai")
        .unwrap();

    let sends = capture.sends.lock().unwrap().clone();
    if approve {
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        assert!(
            sends.iter().any(|s| s.contains("selesai setelah approval")),
            "{sends:?}"
        );
    } else {
        assert_eq!(counter.load(Ordering::SeqCst), 0);
        assert!(sends.iter().any(|s| s.contains("Dihentikan")), "{sends:?}");
    }
}

#[tokio::test]
async fn handler_approval_yes_and_no() {
    approval_case(true).await;
    approval_case(false).await;
}

// ── Manager + Telegram polling ──────────────────────────────────────────────

#[tokio::test]
async fn manager_telegram_poll_deliver_and_cron() {
    let _guard = env_guard().await;
    std::env::remove_var("EMORA_CRON_FILE");
    std::env::remove_var("EMORA_GATEWAY_CONFIG");

    let updates_seen = Arc::new(AtomicUsize::new(0));
    let handler_updates = updates_seen.clone();
    let server = MockHttp::start(move |record| {
        if record.path.ends_with("/getMe") {
            json_response(json!({"ok": true, "result": {"id": 999, "username": "emora_bot"}}))
        } else if record.path.ends_with("/getUpdates") {
            if handler_updates.fetch_add(1, Ordering::SeqCst) == 0 {
                json_response(json!({"ok": true, "result": [{
                    "update_id": 10,
                    "message": {
                        "message_id": 1,
                        "chat": {"id": 123, "type": "private"},
                        "from": {"id": 123, "first_name": "User"},
                        "text": "halo emora tolong jawab pesan telegram ini sekarang"
                    }
                }]}))
            } else {
                delayed_json(json!({"ok": true, "result": []}), 100)
            }
        } else {
            json_response(json!({"ok": true, "result": {"message_id": 2}}))
        }
    })
    .await;
    std::env::set_var("EMORA_TELEGRAM_API_BASE", &server.base);

    let root = temp_root("manager-telegram");
    std::fs::create_dir_all(root.join("gateway")).unwrap();
    std::fs::write(
        root.join("gateway/config.yml"),
        "enabled: true\nplatforms:\n  telegram:\n    type: telegram\n    enabled: true\n    token: \"123:fake-token\"\n    allowedUsers: [123]\n    extra: {}\n",
    )
    .unwrap();
    let (deps, hub, _counter) =
        simple_deps(&root, vec![ai("jawaban telegram"), ai("jawaban cron")]);
    let manager = Manager::new(deps, hub);
    manager.start("telegram").await.unwrap();
    assert!(manager.is_running("telegram"));

    let records = server.records.clone();
    wait_until(
        || {
            records.lock().unwrap().iter().any(|r| {
                r.path.ends_with("/sendMessage")
                    && r.json()["text"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("jawaban telegram")
            })
        },
        "balasan telegram terkirim",
    )
    .await;
    assert!(manager
        .status()
        .iter()
        .any(|(name, running, _)| name == "telegram" && *running));

    manager
        .deliver_message("telegram", "123", "pesan deliver")
        .await
        .unwrap();
    assert!(server
        .find("/sendMessage")
        .iter()
        .any(|r| r.json()["text"] == "pesan deliver"));

    let job = manager
        .cron_store
        .save_job(CronJob {
            name: "cek".into(),
            schedule: "*/30 * * * *".into(),
            prompt: "tolong buat laporan cron untuk chat ini sekarang".into(),
            platform: "telegram".into(),
            chat_id: "123".into(),
            guild_id: String::new(),
            enabled: true,
            last_run: None,
            run_count: 0,
        })
        .unwrap();
    manager.run_cron_job(job).await;
    assert!(server.find("/sendMessage").iter().any(|r| {
        let text = r.json()["text"].as_str().unwrap_or_default().to_string();
        text.contains("Hasil cron") && text.contains("jawaban cron")
    }));
    assert_eq!(manager.cron_store.get_job("cek").unwrap().run_count, 1);

    manager.stop("telegram").await.unwrap();
    assert!(!manager.is_running("telegram"));
    std::env::remove_var("EMORA_TELEGRAM_API_BASE");
}

#[tokio::test]
async fn cron_scheduler_tick_runs_job() {
    let _guard = env_guard().await;
    std::env::remove_var("EMORA_CRON_FILE");
    std::env::remove_var("EMORA_GATEWAY_CONFIG");
    let root = temp_root("cron-tick");
    let (deps, hub, _counter) = simple_deps(&root, vec![ai("jawaban tick")]);
    let manager = Manager::new(deps, hub);
    manager
        .cron_store
        .save_job(CronJob {
            name: "tick".into(),
            schedule: "* * * * * *".into(),
            prompt: "tolong jalankan tugas cron tick ini sekarang".into(),
            platform: "telegram".into(),
            chat_id: "123".into(),
            guild_id: String::new(),
            enabled: true,
            last_run: None,
            run_count: 0,
        })
        .unwrap();
    manager.start_cron();
    let store = manager.cron_store.clone();
    wait_until(
        || {
            store
                .get_job("tick")
                .map(|job| job.run_count >= 1)
                .unwrap_or(false)
        },
        "cron tick menjalankan job",
    )
    .await;
    manager.stop_cron();
}

// ── Discord / Slack websocket ───────────────────────────────────────────────

#[tokio::test]
async fn discord_channel_websocket_and_rest() {
    let _guard = env_guard().await;
    let rest = MockHttp::start(|record| {
        if record.path.ends_with("/typing") {
            MockResponse {
                status: 204,
                body: Vec::new(),
                delay_ms: 0,
            }
        } else {
            json_response(json!({"id": "sent1"}))
        }
    })
    .await;
    let ws = discord_ws_mock().await;
    std::env::set_var("EMORA_DISCORD_API_BASE", &rest.base);
    std::env::set_var("EMORA_DISCORD_GATEWAY_URL", &ws.url);

    let root = temp_root("discord-channel");
    let (deps, hub, _counter) = simple_deps(&root, vec![ai("jawaban discord")]);
    let handler = make_handler(deps, hub, "discord", "Discord");
    let mut cfg = PlatformConfig::new("discord");
    cfg.enabled = true;
    cfg.token = "fake-discord-token".into();
    cfg.allowed_users_raw = vec![json!("user1")];
    let channel = DiscordChannel::new(cfg, handler);
    channel.start().await.unwrap();

    let records = rest.records.clone();
    wait_until(
        || {
            records.lock().unwrap().iter().any(|r| {
                r.path == "/channels/chan1/messages"
                    && r.json()["content"] == "jawaban discord"
                    && r.json()["message_reference"]["message_id"] == "msg1"
            })
        },
        "balasan discord terkirim",
    )
    .await;
    let frames = ws.frames.clone();
    wait_until(
        || {
            frames
                .lock()
                .unwrap()
                .iter()
                .any(|f| f.get("op").and_then(|v| v.as_i64()) == Some(1))
        },
        "heartbeat discord terkirim",
    )
    .await;
    let identify = ws
        .frames()
        .into_iter()
        .find(|f| f.get("op").and_then(|v| v.as_i64()) == Some(2))
        .expect("identify frame");
    assert_eq!(identify["d"]["intents"], 37377);
    assert_eq!(identify["d"]["token"], "fake-discord-token");
    assert!(channel.status().0, "{:?}", channel.status());

    channel.stop().await;
    std::env::remove_var("EMORA_DISCORD_API_BASE");
    std::env::remove_var("EMORA_DISCORD_GATEWAY_URL");
}

#[tokio::test]
async fn slack_channel_socket_mode() {
    let _guard = env_guard().await;
    let ws = slack_ws_mock().await;
    let ws_url = ws.url.clone();
    let server = MockHttp::start(move |record| {
        if record.path.ends_with("/apps.connections.open") {
            json_response(json!({"ok": true, "url": ws_url}))
        } else {
            json_response(json!({"ok": true, "ts": "123.456"}))
        }
    })
    .await;
    std::env::set_var("EMORA_SLACK_API_BASE", &server.base);

    let root = temp_root("slack-channel");
    let (deps, hub, _counter) = simple_deps(&root, vec![ai("jawaban slack")]);
    let handler = make_handler(deps, hub, "slack", "Slack");
    let mut cfg = PlatformConfig::new("slack");
    cfg.enabled = true;
    cfg.allowed_users_raw = vec![json!("U1")];
    cfg.fields.insert("botToken".into(), json!("xoxb-fake"));
    cfg.fields.insert("appToken".into(), json!("xapp-fake"));
    let channel = SlackChannel::new(cfg, handler);
    channel.start().await.unwrap();

    let records = server.records.clone();
    wait_until(
        || {
            records.lock().unwrap().iter().any(|r| {
                r.path.ends_with("/chat.postMessage")
                    && r.json()["channel"] == "C1"
                    && r.json()["text"] == "jawaban slack"
            })
        },
        "balasan slack terkirim",
    )
    .await;
    let frames = ws.frames.clone();
    wait_until(
        || {
            frames
                .lock()
                .unwrap()
                .iter()
                .any(|f| f.get("envelope_id").and_then(|v| v.as_str()) == Some("env1"))
        },
        "ack envelope slack terkirim",
    )
    .await;
    assert!(channel.status().0, "{:?}", channel.status());

    channel.stop().await;
    std::env::remove_var("EMORA_SLACK_API_BASE");
}

// ── WhatsApp sidecar ────────────────────────────────────────────────────────

fn whatsapp_config() -> PlatformConfig {
    let mut cfg = PlatformConfig::new("whatsapp");
    cfg.enabled = true;
    cfg.allowed_users_raw = vec![json!("628222")];
    cfg.extra.insert("phoneNumber".into(), json!("628111"));
    cfg
}

#[tokio::test]
async fn whatsapp_missing_baileys_start_error() {
    let _guard = env_guard().await;
    std::env::remove_var("EMORA_WA_SIDECAR_PATH");
    let root = temp_root("whatsapp-missing");
    let env_map = HashMap::from([("WA_PHONE_NUMBER".to_string(), "628111".to_string())]);
    let (deps, hub) = make_deps(
        &root,
        MockLlm::new(vec![]),
        env_map,
        Arc::new(AtomicUsize::new(0)),
    );
    let handler = make_handler(deps, hub, "whatsapp", "WhatsApp");
    let channel = WhatsAppChannel::new(whatsapp_config(), handler);
    let err = channel.start().await.expect_err("start harus gagal jelas");
    assert!(err.contains("Baileys") || err.contains("Node.js"), "{err}");
    assert!(!channel.status().0);
}

fn read_fake_wa_requests(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join("fake-wa-requests.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[tokio::test]
async fn whatsapp_fake_sidecar_message_send_and_file() {
    let _guard = env_guard().await;
    std::env::remove_var("EMORA_WA_SIDECAR_PATH");
    let root = temp_root("whatsapp-fake");
    let fake = root.join("fake-whatsapp-sidecar.mjs");
    std::fs::write(
        &fake,
        r#"
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";

const root = process.argv[2];
const recordPath = path.join(root, "fake-wa-requests.jsonl");
const emit = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");

emit({type: "connection", state: "open", me: "628111@s.whatsapp.net"});
setTimeout(() => {
  emit({
    type: "message",
    message: {
      key: {remoteJid: "628222@s.whatsapp.net", participant: null, fromMe: false, id: "wa1"},
      pushName: "User",
      body: "halo emora tolong jawab pesan whatsapp ini sekarang",
      media: null,
      quoted: null,
      raw: {key: {remoteJid: "628222@s.whatsapp.net", fromMe: false, id: "wa1"}}
    }
  });
}, 50);

const rl = readline.createInterface({input: process.stdin});
rl.on("line", (line) => {
  let req;
  try { req = JSON.parse(line); } catch { return; }
  fs.appendFileSync(recordPath, JSON.stringify(req) + "\n");
  let result = {};
  if (req.method === "lid_for_pn") result = {lid: "999@lid"};
  if (req.method === "group_metadata") {
    result = {subject: "Grup Test", participants: [
      {jid: "628111@s.whatsapp.net", admin: "admin"},
      {jid: "628222@s.whatsapp.net", admin: null}
    ]};
  }
  emit({type: "response", id: req.id, ok: true, result});
  if (req.method === "stop") setTimeout(() => process.exit(0), 10);
});
"#,
    )
    .unwrap();

    let env_map = HashMap::from([
        ("WA_PHONE_NUMBER".to_string(), "628111".to_string()),
        ("WA_ALLOWED_NUMBERS".to_string(), "628222".to_string()),
        (
            "EMORA_WA_SIDECAR_PATH".to_string(),
            fake.to_string_lossy().to_string(),
        ),
    ]);
    let (deps, hub) = make_deps(
        &root,
        MockLlm::new(vec![ai("jawaban whatsapp")]),
        env_map,
        Arc::new(AtomicUsize::new(0)),
    );
    let handler = make_handler(deps, hub, "whatsapp", "WhatsApp");
    let channel = WhatsAppChannel::new(whatsapp_config(), handler);
    channel.start().await.unwrap();
    assert!(channel.status().0, "{:?}", channel.status());

    let wait_root = root.clone();
    wait_until(
        || {
            read_fake_wa_requests(&wait_root).iter().any(|r| {
                r["method"] == "send_text"
                    && r["params"]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("jawaban whatsapp")
            })
        },
        "balasan whatsapp via sidecar",
    )
    .await;

    channel
        .send_text("628222@s.whatsapp.net", "pesan langsung")
        .await
        .unwrap();
    let doc = root.join("laporan.txt");
    std::fs::write(&doc, "isi laporan").unwrap();
    let sent = channel.send_file("628222@s.whatsapp.net", &doc, "").await;
    assert!(!sent.contains('❌'), "{sent}");

    let wait_root = root.clone();
    wait_until(
        || {
            let requests = read_fake_wa_requests(&wait_root);
            requests
                .iter()
                .any(|r| r["method"] == "send_text" && r["params"]["text"] == "pesan langsung")
                && requests.iter().any(|r| {
                    r["method"] == "send_document"
                        && r["params"]["path"]
                            .as_str()
                            .unwrap_or_default()
                            .ends_with("laporan.txt")
                })
        },
        "send_text dan send_document sidecar tercatat",
    )
    .await;

    channel.stop().await;
    assert!(!channel.status().0);
}

// ── emora send + gateway tools ──────────────────────────────────────────────

#[tokio::test]
async fn send_one_shot_mock_and_autodetect_errors() {
    let _guard = env_guard().await;
    let server = MockHttp::start(|record| {
        if record.path.contains("/sendMessage") {
            json_response(json!({"ok": true, "result": {"message_id": 1}}))
        } else {
            json_response(json!({"id": "sent1"}))
        }
    })
    .await;
    std::env::set_var("EMORA_TELEGRAM_API_BASE", &server.base);
    std::env::set_var("EMORA_DISCORD_API_BASE", &server.base);
    let root = temp_root("send-one-shot");

    let env_map = HashMap::from([
        (
            "TELEGRAM_TOKEN_BOT".to_string(),
            "123:fake-token".to_string(),
        ),
        ("DISCORD_TOKEN_BOT".to_string(), "fake-discord".to_string()),
    ]);
    let env: EnvGet = Arc::new(move |key: &str| env_map.get(key).cloned());
    let args = parse_send_args(&[
        "--to=telegram".into(),
        "--chat-id=123".into(),
        "halo".into(),
        "telegram".into(),
    ]);
    let out = send_one_shot(&root, &env, &args).await.unwrap();
    assert!(out.contains("Telegram"), "{out}");

    let long = "x".repeat(2100);
    let args = parse_send_args(&["--to=discord".into(), "--channel=chan9".into(), long]);
    let out = send_one_shot(&root, &env, &args).await.unwrap();
    assert!(out.contains("Discord"), "{out}");
    let discord = server
        .records()
        .into_iter()
        .find(|r| r.path == "/channels/chan9/messages")
        .unwrap();
    assert_eq!(
        discord.json()["content"].as_str().unwrap().chars().count(),
        2000
    );
    let telegram = server
        .records()
        .into_iter()
        .find(|r| r.path.ends_with("/sendMessage"))
        .unwrap();
    assert_eq!(telegram.json()["chat_id"], 123);
    assert_eq!(telegram.json()["parse_mode"], "Markdown");
    assert_eq!(telegram.json()["text"], "halo telegram");

    let empty_env: EnvGet = Arc::new(|_| None);
    let args = parse_send_args(&["halo".into()]);
    let err = send_one_shot(&root, &empty_env, &args).await.unwrap_err();
    assert!(err.contains("Tidak ada gateway aktif"), "{err}");

    let multi_map = HashMap::from([
        ("TELEGRAM_GATEWAY".to_string(), "true".to_string()),
        ("TELEGRAM_TOKEN_BOT".to_string(), "123:fake".to_string()),
        ("DISCORD_GATEWAY".to_string(), "true".to_string()),
        ("DISCORD_TOKEN_BOT".to_string(), "fake".to_string()),
    ]);
    let multi_env: EnvGet = Arc::new(move |key: &str| multi_map.get(key).cloned());
    let err = send_one_shot(&root, &multi_env, &args).await.unwrap_err();
    assert!(err.contains("Lebih dari satu gateway aktif"), "{err}");

    let args = parse_send_args(&["--to=matrix".into(), "halo".into()]);
    let err = send_one_shot(&root, &empty_env, &args).await.unwrap_err();
    assert!(err.contains("Platform tidak dikenal"), "{err}");

    std::env::remove_var("EMORA_TELEGRAM_API_BASE");
    std::env::remove_var("EMORA_DISCORD_API_BASE");
}

#[tokio::test]
async fn gateway_tools_group_scheduler_bot_mesh() {
    let _guard = env_guard().await;
    std::env::remove_var("EMORA_CRON_FILE");
    let root = temp_root("gateway-tools");
    let (deps, hub, _counter) = simple_deps(&root, vec![ai("hasil delegasi bot")]);

    let sessions = Arc::new(SessionMap::load(
        root.join("gateway/telegram/session-map.json"),
    ));
    sessions.set("chat1", "session1");
    hub.register_session_map("telegram", sessions);
    hub.register_group_handler(
        "telegram",
        Arc::new(|session_id: String, command: String| {
            Box::pin(async move { format!("group:{session_id}:{command}") })
                as BoxFuture<'static, String>
        }),
    );

    let mut registry = ToolRegistry::new();
    let _scheduler =
        register_gateway_tools(&mut registry, hub, deps, tokio::runtime::Handle::current());
    let registry = Arc::new(registry);
    let tool_root = root.clone();
    let outputs = tokio::task::spawn_blocking(move || {
        let mut ctx = ToolContext::with_dirs(tool_root.clone(), tool_root);
        ctx.session_id = "session1".into();
        let group = registry.execute(
            &ctx,
            "group_manager",
            &json!({"action": "groupStatus", "session_id": "session1"}),
        );
        let started = registry.execute(
            &ctx,
            "scheduler",
            &json!({
                "action": "start_job",
                "job_id": "testjob",
                "session_id": "session1",
                "interval_seconds": 10,
                "count": 1,
                "prompt": "cek sesuatu nanti"
            }),
        );
        let listed = registry.execute(
            &ctx,
            "scheduler",
            &json!({"action": "list_jobs", "job_id": "testjob"}),
        );
        let stopped = registry.execute(
            &ctx,
            "scheduler",
            &json!({"action": "stop_job", "job_id": "testjob"}),
        );
        let bots = registry.execute(&ctx, "bot_mesh", &json!({"action": "list_bots"}));
        let created = registry.execute(
            &ctx,
            "bot_mesh",
            &json!({
                "action": "create_bot",
                "name": "SecurityBot",
                "role": "Auditor keamanan",
                "color": "#f85149"
            }),
        );
        let delegated = registry.execute(
            &ctx,
            "bot_mesh",
            &json!({
                "action": "delegate_task",
                "bot_id": "devbot",
                "task": "tolong ringkas tugas ini"
            }),
        );
        (group, started, listed, stopped, bots, created, delegated)
    })
    .await
    .unwrap();

    assert_eq!(outputs.0, "group:session1:groupStatus");
    assert!(outputs.1.contains("testjob"), "{}", outputs.1);
    assert!(outputs.2.contains("testjob"), "{}", outputs.2);
    assert!(outputs.3.contains("dimatikan"), "{}", outputs.3);
    assert!(outputs.4.contains("DevBot"), "{}", outputs.4);
    assert!(outputs.5.contains("SecurityBot"), "{}", outputs.5);
    assert!(outputs.6.contains("hasil delegasi bot"), "{}", outputs.6);
}
