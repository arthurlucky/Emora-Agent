//! Test integrasi emora-engine dengan mock LLM (offline, tanpa API key).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emora_engine::*;
use emora_provider::{AiMessage, Message, ProviderError, ToolCall, ToolDefinition, Usage};
use emora_tools::{Tool, ToolContext, ToolRegistry};
use serde_json::{json, Value};

// ── Mock LLM ─────────────────────────────────────────────────────────────────

struct MockLlm {
    responses: Mutex<VecDeque<Result<AiMessage, ProviderError>>>,
    calls: Mutex<Vec<(Vec<Message>, Vec<String>)>>,
    delay: Duration,
}

impl MockLlm {
    fn new(responses: Vec<Result<AiMessage, ProviderError>>) -> Arc<Self> {
        Arc::new(MockLlm {
            responses: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
            delay: Duration::ZERO,
        })
    }

    fn slow(responses: Vec<Result<AiMessage, ProviderError>>, delay: Duration) -> Arc<Self> {
        Arc::new(MockLlm {
            responses: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
            delay,
        })
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn last_system_text(&self) -> String {
        let calls = self.calls.lock().unwrap();
        match calls.last().and_then(|(msgs, _)| msgs.first()) {
            Some(Message::System(c)) => c.to_text(),
            _ => String::new(),
        }
    }
}

impl ChatLlm for MockLlm {
    fn invoke<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [ToolDefinition],
    ) -> BoxFuture<'a, Result<AiMessage, ProviderError>> {
        self.calls.lock().unwrap().push((
            messages.to_vec(),
            tools.iter().map(|t| t.name.clone()).collect(),
        ));
        let next = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(AiMessage::text("(mock habis)")));
        let delay = self.delay;
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            next
        })
    }
}

fn ai(text: &str) -> Result<AiMessage, ProviderError> {
    Ok(AiMessage::text(text))
}

fn ai_tool(name: &str, args: Value) -> Result<AiMessage, ProviderError> {
    Ok(AiMessage {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: format!("call-{name}"),
            name: name.to_string(),
            args,
            raw_arguments: None,
        }],
        ..Default::default()
    })
}

fn err(status: u16, message: &str) -> Result<AiMessage, ProviderError> {
    Err(ProviderError::http(status, message, None))
}

// ── Fake tool ────────────────────────────────────────────────────────────────

struct EchoTool;

impl Tool for EchoTool {
    fn name(&self) -> &'static str {
        "echo_tool"
    }
    fn description(&self) -> &'static str {
        "Echo argumen"
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"text": {"type": "string"}}})
    }
    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        format!("echo: {}", args["text"].as_str().unwrap_or(""))
    }
}

fn registry_with_echo() -> Arc<ToolRegistry> {
    let mut reg = ToolRegistry::new();
    reg.register(Box::new(EchoTool));
    Arc::new(reg)
}

// ── Engine builder ───────────────────────────────────────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "emora-engine-it-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SOUL.md"), "Kamu Emora yang ramah.").unwrap();
    std::fs::write(dir.join("AGENT.md"), "Aturan agent: jawab jujur.").unwrap();
    std::fs::write(dir.join("AGENT_LITE.md"), "Aturan lite.").unwrap();
    dir
}

fn make_engine(root: &Path, llm: Arc<dyn ChatLlm>) -> ChatEngine {
    let mut cfg = ChatConfig::new(root.to_path_buf());
    cfg.title_upgrade = false;
    cfg.retry_delay_scale = 0.0;
    cfg.thinking = Some(ThinkingMode::Auto);
    ChatEngine::new(
        cfg,
        llm,
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    )
}

fn uuid() -> String {
    random_uuid()
}

// ── ask(): jalur dasar ───────────────────────────────────────────────────────

#[tokio::test]
async fn ask_simple_turn_saves_history_and_title() {
    let root = temp_root("simple");
    let llm = MockLlm::new(vec![ai("Halo juga!")]);
    let engine = make_engine(&root, llm.clone());
    let session = uuid();
    let answer = engine
        .ask(&session, "halo emora apa kabar", AskOptions::default())
        .await
        .unwrap();
    assert_eq!(answer, "Halo juga!");
    let history = engine.sessions().load_session(&session);
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].role, "user");
    assert_eq!(history[1].content, "Halo juga!");
    // Judul stage-1 dari prompt pertama
    assert_eq!(
        engine.sessions().get_session(&session).unwrap().name,
        "halo emora apa kabar"
    );
    // System prompt memuat SOUL + AGENT + katalog placeholder + session id
    let system = llm.last_system_text();
    assert!(system.contains("Kamu Emora yang ramah."));
    assert!(system.contains("Aturan agent: jawab jujur."));
    assert!(system.contains("[AVAILABLE SKILLS & COMMANDS]"));
    assert!(system.contains(&session));
}

#[tokio::test]
async fn ask_injects_facts_and_history_window() {
    let root = temp_root("facts");
    let llm = MockLlm::new(vec![ai("siap")]);
    let engine = make_engine(&root, llm.clone());
    let session = uuid();
    engine
        .facts()
        .remember_fact(&session, "User suka warna biru");
    engine
        .sessions()
        .save_session(
            &session,
            &[
                StoredMessage::user("pesan lama"),
                StoredMessage::assistant("jawaban lama"),
            ],
        )
        .unwrap();
    engine
        .ask(&session, "lanjutkan obrolan tadi ya", AskOptions::default())
        .await
        .unwrap();
    let system = llm.last_system_text();
    assert!(system.contains("[FAKTA TERSIMPAN — sesi ini]\n- User suka warna biru"));
    let calls = llm.calls.lock().unwrap();
    let messages = &calls[0].0;
    assert!(messages.iter().any(|m| m.content_text() == "pesan lama"));
}

#[tokio::test]
async fn ask_tool_loop_executes_and_returns_final() {
    let root = temp_root("toolloop");
    let llm = MockLlm::new(vec![
        ai_tool("echo_tool", json!({"text": "ping"})),
        ai("Hasil echo: ping"),
    ]);
    let engine = make_engine(&root, llm.clone());
    let session = uuid();
    let events = Arc::new(Mutex::new(Vec::new()));
    let events2 = events.clone();
    let mut on_event = move |e: ChatEvent| events2.lock().unwrap().push(e.type_str());
    let answer = engine
        .ask(
            &session,
            "tolong echo ping untukku",
            AskOptions {
                on_event: Some(&mut on_event),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(answer, "Hasil echo: ping");
    assert_eq!(*events.lock().unwrap(), vec!["tool_use", "tool_result"]);
    // Pesan tool masuk ke invoke kedua
    let calls = llm.calls.lock().unwrap();
    assert!(calls[1]
        .0
        .iter()
        .any(|m| matches!(m, Message::Tool { content, .. } if content == "echo: ping")));
}

#[tokio::test]
async fn ask_unknown_tool_becomes_tool_message() {
    let root = temp_root("unknowntool");
    let llm = MockLlm::new(vec![
        ai_tool("tool_ngawur", json!({})),
        ai("maaf tool tidak ada"),
    ]);
    let engine = make_engine(&root, llm.clone());
    let answer = engine
        .ask(&uuid(), "pakai tool ngawur dong", AskOptions::default())
        .await
        .unwrap();
    assert_eq!(answer, "maaf tool tidak ada");
    let calls = llm.calls.lock().unwrap();
    assert!(calls[1]
        .0
        .iter()
        .any(|m| m.content_text().contains("tidak ditemukan")));
}

#[tokio::test]
async fn ask_approval_denied_aborts_turn() {
    let root = temp_root("deny");
    let llm = MockLlm::new(vec![ai_tool("echo_tool", json!({"text": "x"}))]);
    let engine = make_engine(&root, llm);
    let session = uuid();
    let mut deny = |_: &str, _: &Value, _: Mode| Approval::Denied;
    let result = engine
        .ask(
            &session,
            "echo sesuatu untukku",
            AskOptions {
                on_approval: Some(&mut deny),
                mode: Mode::Safe,
                ..Default::default()
            },
        )
        .await;
    let err = result.unwrap_err();
    assert!(err.aborted && err.is_user_abort);
    // Turn yang dibatalkan tidak tersimpan
    assert!(engine.sessions().load_session(&session).is_empty());
}

#[tokio::test]
async fn ask_plan_mode_blocks_write_tools() {
    let root = temp_root("plan");
    let llm = MockLlm::new(vec![ai_tool("echo_tool", json!({"text": "x"}))]);
    let engine = make_engine(&root, llm);
    let result = engine
        .ask(
            &uuid(),
            "echo sesuatu untukku",
            AskOptions {
                mode: Mode::Plan,
                ..Default::default()
            },
        )
        .await;
    let err = result.unwrap_err();
    assert!(err.message.contains("Mode plan aktif"));
}

#[tokio::test]
async fn ask_iteration_budget_caps_tool_loop() {
    let root = temp_root("budget");
    let responses: Vec<_> = (0..30)
        .map(|_| ai_tool("echo_tool", json!({"text": "lagi"})))
        .collect();
    let llm = MockLlm::new(responses);
    let mut cfg = ChatConfig::new(root.to_path_buf());
    cfg.title_upgrade = false;
    cfg.max_tool_iterations = 3;
    let engine = ChatEngine::new(
        cfg,
        llm,
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    );
    let answer = engine
        .ask(&uuid(), "echo terus menerus ya", AskOptions::default())
        .await
        .unwrap();
    assert!(answer.contains("batas 3 iterasi tool tercapai"));
}

#[tokio::test]
async fn ask_records_usage_cost() {
    let root = temp_root("cost");
    let mut msg = AiMessage::text("beres");
    msg.usage = Some(Usage::new(100, 50, None));
    let llm = MockLlm::new(vec![Ok(msg)]);
    let engine = make_engine(&root, llm);
    let session = uuid();
    engine
        .ask(&session, "pertanyaan biasa saja", AskOptions::default())
        .await
        .unwrap();
    let cost_file = root.join(format!(".emora/cost/{session}.json"));
    let raw = std::fs::read_to_string(cost_file).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["totalTokens"], 150);
    assert_eq!(v["calls"], 1);
}

// ── ask(): error, retry, failover, ReAct ─────────────────────────────────────

#[tokio::test]
async fn ask_retries_rate_limit_then_succeeds() {
    let root = temp_root("retry");
    let llm = MockLlm::new(vec![err(429, "rate limit exceeded"), ai("akhirnya bisa")]);
    let engine = make_engine(&root, llm.clone());
    let answer = engine
        .ask(&uuid(), "pertanyaan untukmu ya", AskOptions::default())
        .await
        .unwrap();
    assert_eq!(answer, "akhirnya bisa");
    assert_eq!(llm.call_count(), 2);
}

#[tokio::test]
async fn ask_auth_error_returns_help_message() {
    let root = temp_root("auth");
    let llm = MockLlm::new(vec![err(401, "Invalid API Key")]);
    let mut cfg = ChatConfig::new(root.to_path_buf());
    cfg.title_upgrade = false;
    cfg.provider = "groq".to_string();
    let engine = ChatEngine::new(
        cfg,
        llm,
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    );
    let answer = engine
        .ask(&uuid(), "pertanyaan untukmu ya", AskOptions::default())
        .await
        .unwrap();
    assert!(answer.contains("ERROR AUTHENTICATION"));
    assert!(answer.contains("https://console.groq.com"));
}

#[tokio::test]
async fn ask_failover_to_backup_provider() {
    let root = temp_root("failover");
    let primary = MockLlm::new(vec![
        err(503, "overloaded"),
        err(503, "overloaded"),
        err(503, "overloaded"),
        err(503, "overloaded"),
    ]);
    let backup = MockLlm::new(vec![ai("dari cadangan")]);
    let engine = make_engine(&root, primary)
        .with_failover(vec![("gemini".to_string(), backup as Arc<dyn ChatLlm>)]);
    let answer = engine
        .ask(&uuid(), "pertanyaan untukmu ya", AskOptions::default())
        .await
        .unwrap();
    assert_eq!(answer, "dari cadangan");
}

#[tokio::test]
async fn ask_react_fallback_when_tools_unsupported() {
    let root = temp_root("react");
    let llm = MockLlm::new(vec![
        err(400, "model does not support tools"),
        ai("THOUGHT: echo dulu\nACTION: echo_tool\nARGS: {\"text\": \"halo\"}"),
        ai("Jawaban akhir dari ReAct"),
    ]);
    let engine = make_engine(&root, llm.clone());
    let answer = engine
        .ask(&uuid(), "echo halo untukku ya", AskOptions::default())
        .await
        .unwrap();
    assert_eq!(answer, "Jawaban akhir dari ReAct");
    // Invoke ReAct membawa instruksi + OBSERVATION
    let calls = llm.calls.lock().unwrap();
    assert!(calls[1].0[0]
        .content_text()
        .contains("REACT TOOL CALLING MODE"));
    assert!(calls[2]
        .0
        .iter()
        .any(|m| m.content_text().starts_with("OBSERVATION:")));
}

#[tokio::test]
async fn ask_cancelled_before_start() {
    let root = temp_root("cancel");
    let llm = MockLlm::new(vec![ai("tidak akan")]);
    let engine = make_engine(&root, llm.clone());
    let token = CancelToken::new();
    token.cancel();
    let result = engine
        .ask(
            &uuid(),
            "halo",
            AskOptions {
                cancel: Some(token),
                ..Default::default()
            },
        )
        .await;
    assert!(result.unwrap_err().aborted);
    assert_eq!(llm.call_count(), 0);
}

// ── System prompt ────────────────────────────────────────────────────────────

#[test]
fn system_prompt_fallback_when_files_missing() {
    let root = temp_root("fallback");
    std::fs::remove_file(root.join("SOUL.md")).unwrap();
    let llm = MockLlm::new(vec![]);
    let engine = make_engine(&root, llm);
    let prompt = engine.get_system_prompt(&HashMap::new());
    assert!(prompt.contains("You are Emora, an AI assistant."));
}

#[test]
fn system_prompt_lite_for_small_model_and_cache() {
    let root = temp_root("lite");
    let llm = MockLlm::new(vec![]);
    let mut cfg = ChatConfig::new(root.to_path_buf());
    cfg.model_name = "qwen2.5:0.5b".to_string();
    let engine = ChatEngine::new(
        cfg,
        llm,
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    );
    let prompt = engine.get_system_prompt(&HashMap::new());
    assert!(prompt.contains("Aturan lite."));
    // Cache: ubah file, prompt tetap lama sampai invalidasi
    std::fs::write(root.join("AGENT_LITE.md"), "Aturan lite BARU.").unwrap();
    assert!(engine
        .get_system_prompt(&HashMap::new())
        .contains("Aturan lite."));
    engine.invalidate_system_prompt_cache();
    assert!(engine
        .get_system_prompt(&HashMap::new())
        .contains("Aturan lite BARU."));
}

// ── Kompaksi ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn semantic_compaction_when_over_budget() {
    let root = temp_root("compact");
    let llm = MockLlm::new(vec![
        ai("Ringkasan: user membahas proyek Rust."),
        ai("jawaban setelah kompaksi"),
    ]);
    let mut cfg = ChatConfig::new(root.to_path_buf());
    cfg.title_upgrade = false;
    cfg.link_budget = 6_000; // kecil supaya gampang lewat 80%
    cfg.max_context_messages = 24;
    let engine = ChatEngine::new(
        cfg,
        llm.clone(),
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    );
    let session = uuid();
    let history: Vec<StoredMessage> = (0..12)
        .map(|i| {
            let content = format!("pesan {i} {}", "x".repeat(300));
            if i % 2 == 0 {
                StoredMessage::user(content)
            } else {
                StoredMessage::assistant(content)
            }
        })
        .collect();
    engine.sessions().save_session(&session, &history).unwrap();
    let answer = engine
        .ask(
            &session,
            "lanjutkan pembahasan proyek",
            AskOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(answer, "jawaban setelah kompaksi");
    // Invoke utama (kedua) membawa ringkasan semantik
    let calls = llm.calls.lock().unwrap();
    assert!(calls[1]
        .0
        .iter()
        .any(|m| m.content_text().contains("[RINGKASAN SEMANTIK")));
}

// ── Subagent ─────────────────────────────────────────────────────────────────

fn subagent_engine(
    root: &Path,
    responses: Vec<Result<AiMessage, ProviderError>>,
) -> (SubagentEngine, Arc<MockLlm>) {
    let llm = MockLlm::new(responses);
    let factory_llm = llm.clone();
    let factory: LlmFactory = Arc::new(move || Ok(factory_llm.clone() as Arc<dyn ChatLlm>));
    let engine = SubagentEngine::new(
        factory,
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    );
    (engine, llm)
}

async fn wait_status(engine: &SubagentEngine, id: &str, want: SubagentStatus) {
    for _ in 0..200 {
        if let Some(info) = engine.list().into_iter().find(|a| a.id == id) {
            if info.status == want {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "status {want:?} tidak tercapai untuk {id}: {:?}",
        engine.list()
    );
}

#[tokio::test]
async fn subagent_spawn_done_inbox_and_dedup() {
    let root = temp_root("subagent");
    let (engine, _llm) = subagent_engine(&root, vec![ai("tugas selesai")]);
    let out = engine.spawn("researcher", "riset sesuatu", None).unwrap();
    assert!(!out.deduped);
    assert_eq!(out.id.len(), 8);
    // Spawn sama dalam window dedup → id sama
    let dup = engine.spawn("researcher", "riset sesuatu", None).unwrap();
    assert!(dup.deduped && dup.id == out.id);
    wait_status(&engine, &out.id, SubagentStatus::Done).await;
    assert_eq!(engine.peek_inbox(&out.id), 1);
    assert_eq!(engine.read_inbox(&out.id), vec!["tugas selesai"]);
    assert_eq!(engine.peek_inbox(&out.id), 0);
}

#[tokio::test]
async fn subagent_concurrency_limit_and_kill() {
    let root = temp_root("sublimit");
    let llm = MockLlm::slow(vec![ai("lambat")], Duration::from_millis(500));
    let factory_llm = llm.clone();
    let factory: LlmFactory = Arc::new(move || Ok(factory_llm.clone() as Arc<dyn ChatLlm>));
    let engine = SubagentEngine::new(
        factory,
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    )
    .with_limits(2, 0, 60_000);
    let a = engine.spawn("r", "tugas satu", None).unwrap();
    let _b = engine.spawn("r", "tugas dua", None).unwrap();
    let err = engine.spawn("r", "tugas tiga", None).unwrap_err();
    assert!(err.contains("Batas 2 subagent bersamaan"));
    assert!(engine.kill(&a.id));
    assert!(!engine.kill("tidakada"));
    let info = engine.list().into_iter().find(|x| x.id == a.id).unwrap();
    assert_eq!(info.status, SubagentStatus::Killed);
    engine.kill_all();
}

#[tokio::test]
async fn subagent_timeout_delivers_message() {
    let root = temp_root("subtimeout");
    let llm = MockLlm::slow(vec![ai("terlalu lambat")], Duration::from_millis(500));
    let factory_llm = llm.clone();
    let factory: LlmFactory = Arc::new(move || Ok(factory_llm.clone() as Arc<dyn ChatLlm>));
    let engine = SubagentEngine::new(
        factory,
        registry_with_echo(),
        ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    );
    let out = engine.spawn("r", "tugas lambat", Some(50)).unwrap();
    wait_status(&engine, &out.id, SubagentStatus::Timeout).await;
    let inbox = engine.read_inbox(&out.id);
    assert!(inbox[0].contains("[TIMEOUT]"));
}

#[tokio::test]
async fn subagent_tool_use_and_send_message() {
    let root = temp_root("subtool");
    let (engine, _llm) = subagent_engine(
        &root,
        vec![
            ai_tool("echo_tool", json!({"text": "dari subagent"})),
            ai("selesai dengan tool"),
            ai("jawaban lanjutan"),
        ],
    );
    let out = engine.spawn("coder", "echo sesuatu", None).unwrap();
    wait_status(&engine, &out.id, SubagentStatus::Done).await;
    let info = engine.list().into_iter().find(|a| a.id == out.id).unwrap();
    assert_eq!(info.tools_used, vec!["echo_tool"]);
    engine.read_inbox(&out.id);
    // Hidupkan lagi dengan pesan baru (memory lanjut)
    engine.send_message(&out.id, "lanjutkan ya").unwrap();
    wait_status(&engine, &out.id, SubagentStatus::Done).await;
    assert_eq!(engine.read_inbox(&out.id), vec!["jawaban lanjutan"]);
    assert!(engine.send_message("tidakada", "x").is_err());
}

// ── Delegate + swarm ─────────────────────────────────────────────────────────

#[tokio::test]
async fn delegate_isolated_and_with_tools() {
    let root = temp_root("delegate");
    let llm = MockLlm::new(vec![ai("hasil delegasi")]);
    let tools = registry_with_echo();
    let ctx = ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf());
    let res = delegate_to_subagent(
        &(llm.clone() as Arc<dyn ChatLlm>),
        &tools,
        &ctx,
        &DelegateParams::new("kerjakan ini"),
    )
    .await;
    assert!(res.success);
    assert_eq!(res.result, "hasil delegasi");
    assert!(res.tokens_used > 0);
    // Tanpa allowedTools, system prompt menyatakan terisolasi
    assert!(llm
        .last_system_text()
        .contains("TERISOLASI (brain-in-a-vat)"));
}

#[tokio::test]
async fn swarm_mesh_three_roles_parallel() {
    let root = temp_root("swarm");
    let llm = MockLlm::new(vec![ai("rencana"), ai("kode"), ai("test plan")]);
    let out = run_swarm_mesh(
        "buatkan REST API auth",
        &(llm as Arc<dyn ChatLlm>),
        &registry_with_echo(),
        &ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    )
    .await;
    assert!(out.contains("SWARM PARALLEL MESH COMPLETED"));
    assert!(out.contains("🔍 Agent-Planner (researcher)"));
    assert!(out.contains("⚡ Agent-Developer (coder)"));
    assert!(out.contains("🧪 Agent-QA (reviewer)"));
    let empty = run_swarm_mesh(
        "  ",
        &(MockLlm::new(vec![]) as Arc<dyn ChatLlm>),
        &registry_with_echo(),
        &ToolContext::with_dirs(root.to_path_buf(), root.to_path_buf()),
    )
    .await;
    assert!(empty.starts_with("❌"));
}

// ── Fakta semantik + judul ───────────────────────────────────────────────────

#[tokio::test]
async fn extract_semantic_facts_stores_json_array() {
    let root = temp_root("extract");
    let llm = MockLlm::new(vec![ai(
        "[\"User suka warna biru\", \"Project memakai Rust\", \"x\"]",
    )]);
    let facts = SessionFacts::new(root.join("memory"));
    let messages = vec![
        Message::human("aku suka biru"),
        Message::ai("oke"),
        Message::human("project ini pakai Rust"),
    ];
    facts
        .extract_semantic_facts("s1", &messages, &(llm as Arc<dyn ChatLlm>))
        .await;
    let stored = facts.list_facts("s1");
    assert_eq!(stored.len(), 2); // "x" terlalu pendek
    assert_eq!(stored[0].fact, "User suka warna biru");
}

#[tokio::test]
async fn upgrade_title_writes_llm_title() {
    let root = temp_root("upgradetitle");
    let store = SessionStore::new(root.join("memory"));
    let session = store.create_session(None).unwrap();
    store.touch_session(&session.id, Some("buatkan script backup"));
    let llm = MockLlm::new(vec![ai("{\"title\": \"Script Backup Database\"}")]);
    upgrade_title(
        &store,
        &(llm as Arc<dyn ChatLlm>),
        &session.id,
        "buatkan script backup database postgres",
    )
    .await;
    let meta = store.session_meta(&session.id).unwrap();
    assert_eq!(meta.name, "Script Backup Database");
    assert_eq!(meta.source.as_deref(), Some("llm"));
}
