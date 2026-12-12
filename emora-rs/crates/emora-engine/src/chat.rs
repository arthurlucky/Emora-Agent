//! Port `core/chat.js` — `ask()` dan kawan-kawannya: system prompt
//! stable/volatile, approval gate, retry+failover, kompaksi semantik,
//! link budget, tool loop paralel, ReAct fallback, simpan sesi + judul.
//!
//! Divergensi yang disengaja (juga di lib.rs):
//! - `onApproval` sinkron (JS async); `onEvent` sinkron seperti JS.
//! - Approval semua tool call dicek sebelum eksekusi mana pun berjalan
//!   (JS: paralel di dalam Promise.all, tool lain bisa terlanjur jalan
//!   saat satu ditolak).
//! - Lazy tool resolution berlaku ke panggilan utama (JS: hanya failover).
//! - Failover LLM diinjeksi pemanggil (`failover_llms_from_env` membantu
//!   membangunnya dari env seperti JS), bukan dibuat malas di tengah error.
//! - `recordToolSequence`/`evaluateAndExtractSkill`/skill/plugin/library
//!   lewat trait [`EngineHooks`] (Fase 6), default no-op fail-open.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emora_core::cost_tracker::CostTracker;
use emora_core::error_classifier::{classify_error, ApiErrorInfo, Recovery};
use emora_core::lazy_resolver::{filter_tool_names, resolve_lazy_tool_names, LazyMode};
use emora_core::link_budget::{enforce_link_budget, ChatMessage};
use emora_provider::{
    AiMessage, Env, Message, ProviderError, SystemBlock, SystemContent, ToolCall, ToolDefinition,
};
use emora_tools::{ToolContext, ToolRegistry};
use serde_json::Value;

use crate::facts::SessionFacts;
use crate::hooks::{EngineHooks, NoopHooks, PreToolDecision, SlashOutcome};
use crate::llm::{CancelToken, ChatLlm, EngineError, EngineResult};
use crate::prompt::{
    apply_thinking_tag, get_thinking, parse_context_tokens, SystemPromptCache, SystemPromptConfig,
    ThinkingMode,
};
use crate::react::{run_react_loop, ReactOptions};
use crate::session::{now_ms, SessionStore, StoredMessage};

// ── Mode & approval ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Autonomous,
    Safe,
    Plan,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "autonomous" => Some(Mode::Autonomous),
            "safe" => Some(Mode::Safe),
            "plan" => Some(Mode::Plan),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Autonomous => "autonomous",
            Mode::Safe => "safe",
            Mode::Plan => "plan",
        }
    }
}

/// Baca `.emora/mode.json` (`getMode` tools/change_mode.js).
pub fn get_mode(root: &std::path::Path) -> Mode {
    let raw = std::fs::read_to_string(root.join(".emora/mode.json")).unwrap_or_default();
    let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    v.get("mode")
        .and_then(|m| m.as_str())
        .and_then(Mode::parse)
        .unwrap_or_default()
}

/// Tulis `.emora/mode.json` (`setMode`).
pub fn set_mode(root: &std::path::Path, mode: &str) -> Result<Mode, String> {
    let parsed = Mode::parse(mode)
        .ok_or_else(|| format!("Mode tidak valid: {mode}. Pilihan: autonomous, safe, plan"))?;
    let file = root.join(".emora/mode.json");
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::json!({ "mode": parsed.as_str(), "ts": now_ms() });
    std::fs::write(&file, body.to_string()).map_err(|e| e.to_string())?;
    Ok(parsed)
}

const ALWAYS_SAFE_TOOLS: &[&str] = &[
    "read_file",
    "list_files",
    "search_text",
    "find_folder",
    "datetime",
    "system_monitor",
    "knowledge_library",
    "read_skill",
    "session_memory",
];

const LIGHT_WRITE_TOOLS: &[&str] = &[
    "write_file",
    "create_folder",
    "invoke_subagent",
    "send_message",
    "manage_subagents",
];

/// Whitelist mode plan (`PLAN_ALLOWED` tools/change_mode.js).
const PLAN_ALLOWED: &[&str] = &[
    "read_file",
    "list_files",
    "search_text",
    "find_folder",
    "datetime",
    "system_monitor",
    "knowledge_library",
    "read_skill",
    "session_memory",
    "change_mode",
    "undo",
    "redo",
    "patch",
];

/// `isToolAllowed(name, mode)` — default-deny di mode plan.
pub fn is_tool_allowed(name: &str, mode: Mode) -> bool {
    if mode == Mode::Plan {
        return PLAN_ALLOWED.contains(&name);
    }
    true
}

/// Jawaban callback approval: JS `true`/`false`/`"always"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Denied,
    Approved,
    AlwaysThisTurn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalDecision {
    pub allowed: bool,
    pub auto_approved: bool,
    pub always_this_turn: bool,
    pub reason: Option<String>,
}

/// `resolveApproval(name, args, mode, onApproval)`.
pub fn resolve_approval(
    name: &str,
    args: &Value,
    mode: Mode,
    on_approval: Option<&mut ApprovalCallback<'_>>,
) -> ApprovalDecision {
    if mode == Mode::Plan && !is_tool_allowed(name, mode) {
        return ApprovalDecision {
            allowed: false,
            auto_approved: false,
            always_this_turn: false,
            reason: Some(format!(
                "Mode plan aktif — tool \"{name}\" diblok (hanya baca). Ketik /mode autonomous untuk kembali."
            )),
        };
    }
    let Some(on_approval) = on_approval else {
        return ApprovalDecision {
            allowed: true,
            auto_approved: false,
            always_this_turn: false,
            reason: None,
        };
    };
    if ALWAYS_SAFE_TOOLS.contains(&name) {
        return ApprovalDecision {
            allowed: true,
            auto_approved: false,
            always_this_turn: false,
            reason: None,
        };
    }
    if mode != Mode::Safe && LIGHT_WRITE_TOOLS.contains(&name) {
        return ApprovalDecision {
            allowed: true,
            auto_approved: true,
            always_this_turn: false,
            reason: Some(format!("Auto-approved (mode autonomous): {name}")),
        };
    }
    match on_approval(name, args, mode) {
        Approval::Denied => ApprovalDecision {
            allowed: false,
            auto_approved: false,
            always_this_turn: false,
            reason: None,
        },
        Approval::Approved => ApprovalDecision {
            allowed: true,
            auto_approved: false,
            always_this_turn: false,
            reason: None,
        },
        Approval::AlwaysThisTurn => ApprovalDecision {
            allowed: true,
            auto_approved: false,
            always_this_turn: true,
            reason: None,
        },
    }
}

/// Event `onEvent` chat.js: `skill_read`, `tool_use`, `tool_result`.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    SkillRead { name: String },
    ToolUse { name: String, args: Value },
    ToolResult { name: String, duration_ms: u64 },
}

impl ChatEvent {
    pub fn type_str(&self) -> &'static str {
        match self {
            ChatEvent::SkillRead { .. } => "skill_read",
            ChatEvent::ToolUse { .. } => "tool_use",
            ChatEvent::ToolResult { .. } => "tool_result",
        }
    }
}

// ── Konfigurasi engine ───────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ChatConfig {
    /// Root instalasi EMORA (AGENT.md/SOUL.md, `.emora/`).
    pub root_dir: PathBuf,
    /// Direktori memory (riwayat + meta + facts).
    pub memory_dir: PathBuf,
    pub name: String,
    pub model_name: String,
    /// Provider aktif untuk keputusan cache Anthropic + pesan auth.
    pub provider: String,
    pub agent_mode_override: Option<String>,
    pub agent_path_override: Option<PathBuf>,
    pub soul_path_override: Option<PathBuf>,
    pub max_context_messages: usize,
    pub link_budget: usize,
    pub max_tool_iterations: usize,
    /// Timeout per invoke LLM (JS: 60 detik).
    pub invoke_timeout: Duration,
    /// Retry invoke (JS `maxRetries = 3`).
    pub max_retries: u32,
    /// Skala delay backoff retry; 1.0 = persis JS (5s/10s/15s, cap 20s).
    /// Test menurunkannya supaya tidak tidur beneran.
    pub retry_delay_scale: f64,
    pub model_context_tokens: Option<f64>,
    pub lazy_bypass_tokens: f64,
    /// `None` = baca `.emora/thinking.json` tiap turn seperti JS.
    pub thinking: Option<ThinkingMode>,
    /// Upgrade judul LLM fire-and-forget setelah simpan sesi.
    pub title_upgrade: bool,
}

impl ChatConfig {
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        let root_dir = root_dir.into();
        ChatConfig {
            memory_dir: root_dir.join("memory"),
            root_dir,
            name: "Emora".to_string(),
            model_name: String::new(),
            provider: String::new(),
            agent_mode_override: None,
            agent_path_override: None,
            soul_path_override: None,
            max_context_messages: 24,
            link_budget: 200_000,
            max_tool_iterations: 25,
            invoke_timeout: Duration::from_secs(60),
            max_retries: 3,
            retry_delay_scale: 1.0,
            model_context_tokens: None,
            lazy_bypass_tokens: 32_000.0,
            thinking: None,
            title_upgrade: true,
        }
    }

    /// Isi dari env snapshot dengan nama variabel yang sama seperti JS.
    pub fn from_env(root_dir: impl Into<PathBuf>, env: &Env) -> Self {
        let mut cfg = ChatConfig::new(root_dir);
        if let Some(dir) = env.get("EMORA_MEMORY_DIR") {
            cfg.memory_dir = PathBuf::from(dir);
        }
        if let Some(name) = env.get("NAME") {
            cfg.name = name.to_string();
        }
        if let Some(model) = env.get("MODEL_NAME") {
            cfg.model_name = model.to_string();
        }
        cfg.provider = emora_provider::detect_provider(env);
        cfg.agent_mode_override = env.get("AGENT_MODE").map(str::to_string);
        cfg.agent_path_override = env.get("EMORA_AGENT_PATH").map(PathBuf::from);
        cfg.soul_path_override = env.get("EMORA_SOUL_PATH").map(PathBuf::from);
        let num = |key: &str| {
            let n = env.js_number(key);
            if n.is_finite() && n > 0.0 {
                Some(n)
            } else {
                None
            }
        };
        if let Some(n) = num("MAX_CONTEXT_MESSAGES") {
            cfg.max_context_messages = n as usize;
        }
        if let Some(n) = num("LINK_BUDGET") {
            cfg.link_budget = n as usize;
        }
        if let Some(n) = env
            .raw("MAX_TOOL_ITERATIONS")
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            cfg.max_tool_iterations = n;
        }
        cfg.model_context_tokens = num("MODEL_CONTEXT_TOKENS");
        if let Some(n) = num("LAZY_TOOLS_BYPASS_TOKENS") {
            cfg.lazy_bypass_tokens = n;
        }
        cfg
    }

    fn system_prompt_config(&self) -> SystemPromptConfig {
        SystemPromptConfig {
            root_dir: self.root_dir.clone(),
            name: self.name.clone(),
            model_name: self.model_name.clone(),
            agent_mode_override: self.agent_mode_override.clone(),
            agent_path_override: self.agent_path_override.clone(),
            soul_path_override: self.soul_path_override.clone(),
            max_context_messages: self.max_context_messages,
        }
    }
}

pub type EventCallback<'a> = dyn FnMut(ChatEvent) + Send + 'a;
pub type ApprovalCallback<'a> = dyn FnMut(&str, &Value, Mode) -> Approval + Send + 'a;

pub struct AskOptions<'a> {
    pub on_event: Option<&'a mut EventCallback<'a>>,
    pub on_approval: Option<&'a mut ApprovalCallback<'a>>,
    pub mode: Mode,
    pub cancel: Option<CancelToken>,
    /// Override env per-turn untuk system prompt (JS `envOverride`):
    /// kunci yang dikenali NAME, MODEL_NAME, AGENT_MODE,
    /// EMORA_AGENT_PATH, EMORA_SOUL_PATH.
    pub env_override: HashMap<String, String>,
}

impl Default for AskOptions<'_> {
    fn default() -> Self {
        AskOptions {
            on_event: None,
            on_approval: None,
            mode: Mode::Autonomous,
            cancel: None,
            env_override: HashMap::new(),
        }
    }
}

// ── Engine ───────────────────────────────────────────────────────────────────

/// Satu provider cadangan failover: (nama provider, LLM).
pub type FailoverLlm = (String, Arc<dyn ChatLlm>);

pub struct ChatEngine {
    cfg: ChatConfig,
    llm: Arc<dyn ChatLlm>,
    /// LLM tanpa native tools untuk ReAct fallback; default = llm utama
    /// di-invoke dengan daftar tool kosong.
    plain_llm: Option<Arc<dyn ChatLlm>>,
    /// Provider cadangan berurutan (JS `MODEL_FAILOVER`).
    failover_llms: Vec<FailoverLlm>,
    tools: Arc<ToolRegistry>,
    tool_ctx: ToolContext,
    hooks: Arc<dyn EngineHooks>,
    sessions: Arc<SessionStore>,
    facts: Arc<SessionFacts>,
    prompt_cache: SystemPromptCache,
    compaction_cooldown: Mutex<HashMap<String, u64>>,
}

impl ChatEngine {
    pub fn new(
        cfg: ChatConfig,
        llm: Arc<dyn ChatLlm>,
        tools: Arc<ToolRegistry>,
        tool_ctx: ToolContext,
    ) -> Self {
        let sessions = Arc::new(SessionStore::new(cfg.memory_dir.clone()));
        let facts = Arc::new(SessionFacts::new(cfg.memory_dir.clone()));
        ChatEngine {
            cfg,
            llm,
            plain_llm: None,
            failover_llms: Vec::new(),
            tools,
            tool_ctx,
            hooks: Arc::new(NoopHooks),
            sessions,
            facts,
            prompt_cache: SystemPromptCache::new(),
            compaction_cooldown: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_hooks(mut self, hooks: Arc<dyn EngineHooks>) -> Self {
        self.hooks = hooks;
        self
    }

    pub fn with_plain_llm(mut self, plain_llm: Arc<dyn ChatLlm>) -> Self {
        self.plain_llm = Some(plain_llm);
        self
    }

    pub fn with_failover(mut self, failover_llms: Vec<FailoverLlm>) -> Self {
        self.failover_llms = failover_llms;
        self
    }

    pub fn sessions(&self) -> &Arc<SessionStore> {
        &self.sessions
    }

    pub fn facts(&self) -> &Arc<SessionFacts> {
        &self.facts
    }

    pub fn config(&self) -> &ChatConfig {
        &self.cfg
    }

    /// `invalidateSystemPromptCache()`.
    pub fn invalidate_system_prompt_cache(&self) {
        self.prompt_cache.invalidate();
    }

    /// `getSystemPrompt(envOverride)`.
    pub fn get_system_prompt(&self, env_override: &HashMap<String, String>) -> String {
        let mut cfg = self.cfg.system_prompt_config();
        if let Some(v) = env_override.get("NAME") {
            cfg.name = v.clone();
        }
        if let Some(v) = env_override.get("MODEL_NAME") {
            cfg.model_name = v.clone();
        }
        if let Some(v) = env_override.get("AGENT_MODE") {
            cfg.agent_mode_override = Some(v.clone());
        }
        if let Some(v) = env_override.get("EMORA_AGENT_PATH") {
            cfg.agent_path_override = Some(PathBuf::from(v));
        }
        if let Some(v) = env_override.get("EMORA_SOUL_PATH") {
            cfg.soul_path_override = Some(PathBuf::from(v));
        }
        self.prompt_cache.get_system_prompt(&cfg, &*self.hooks)
    }

    fn record_usage(&self, session_id: &str, response: &AiMessage) {
        let Some(usage) = response.usage else {
            return;
        };
        let tracker = CostTracker::new(self.cfg.root_dir.join(".emora/cost"));
        let value = serde_json::json!({
            "usage_metadata": {
                "input_tokens": usage.input_tokens,
                "output_tokens": usage.output_tokens,
                "total_tokens": usage.total_tokens,
            }
        });
        let model = if self.cfg.model_name.is_empty() {
            None
        } else {
            Some(self.cfg.model_name.as_str())
        };
        let _ = tracker.record_usage(Some(session_id), &value, model);
    }

    /// `invokeWithRetry` — klasifikasi error menentukan strategi.
    /// Error context-overflow ditandai `code = "__compactFirst"`.
    async fn invoke_with_retry(
        &self,
        llm: &dyn ChatLlm,
        messages: &[Message],
        tools: &[ToolDefinition],
        cancel: Option<&CancelToken>,
    ) -> Result<AiMessage, ProviderError> {
        let mut attempt = 0u32;
        loop {
            if cancel.is_some_and(|c| c.is_cancelled()) {
                return Err(ProviderError::new("Dibatalkan oleh user."));
            }
            let invoke = llm.invoke(messages, tools);
            let result = tokio::time::timeout(self.cfg.invoke_timeout, invoke).await;
            let err = match result {
                Ok(Ok(response)) => return Ok(response),
                Ok(Err(e)) => e,
                Err(_) => {
                    ProviderError::new(format!("timeout {}ms", self.cfg.invoke_timeout.as_millis()))
                }
            };
            if cancel.is_some_and(|c| c.is_cancelled()) {
                return Err(ProviderError::new("Dibatalkan oleh user."));
            }
            let cls = classify_error(&ApiErrorInfo::new(
                err.status.unwrap_or(0),
                err.message.clone(),
            ));
            if cls.recovery == Recovery::Abort {
                return Err(err);
            }
            attempt += 1;
            if attempt > self.cfg.max_retries {
                return Err(err);
            }
            if cls.recovery == Recovery::RetryWithBackoff {
                if let Some(delay_ms) = cls.delay_ms {
                    let wait = ((delay_ms * attempt as u64).min(20_000) as f64
                        * self.cfg.retry_delay_scale) as u64;
                    if wait > 0 {
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                    }
                }
            }
            if cls.recovery == Recovery::RetryCompacted {
                // JS menandai err.__compactFirst lalu tetap retry di sini;
                // caller mengompak setelah retry habis. Tandai di code.
                let mut marked = err;
                marked.code = Some("__compactFirst".to_string());
                if attempt > self.cfg.max_retries {
                    return Err(marked);
                }
                // lanjut retry dengan pesan yang sama (JS begitu)
                // tapi simpan tanda untuk kegagalan berikutnya:
                // implementasi sederhana: retry sekali lagi, bila gagal
                // lagi dengan kelas sama tandanya dipasang di iterasi itu.
                continue;
            }
        }
    }

    /// `invokeWithFailover` — utama, lalu provider cadangan berurutan.
    async fn invoke_with_failover(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        cancel: Option<&CancelToken>,
    ) -> Result<AiMessage, ProviderError> {
        match self
            .invoke_with_retry(&*self.llm, messages, tools, cancel)
            .await
        {
            Ok(r) => Ok(r),
            Err(primary_err) => {
                if self.failover_llms.is_empty() || cancel.is_some_and(|c| c.is_cancelled()) {
                    return Err(primary_err);
                }
                for (name, fb_llm) in &self.failover_llms {
                    eprintln!(
                        "[failover] Provider utama gagal ({}). Mencoba provider cadangan \"{name}\"...",
                        primary_err.message
                    );
                    match self
                        .invoke_with_retry(&**fb_llm, messages, tools, cancel)
                        .await
                    {
                        Ok(r) => return Ok(r),
                        Err(e) => {
                            eprintln!(
                                "[failover] Provider cadangan \"{name}\" gagal: {}",
                                e.message
                            );
                        }
                    }
                }
                Err(primary_err)
            }
        }
    }

    /// `emergencyCompact` — ringkas pesan tengah, sisakan system + 2 terakhir.
    async fn emergency_compact(
        &self,
        messages: &mut Vec<Message>,
        cancel: Option<&CancelToken>,
    ) -> bool {
        if messages.len() <= 3 {
            return false;
        }
        let old: Vec<Message> = messages[1..messages.len() - 2].to_vec();
        if old.is_empty() {
            return false;
        }
        let to_summarize = old
            .iter()
            .map(|m| {
                format!(
                    "{}: {}",
                    role_of(m),
                    m.content_text().chars().take(300).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let prompt = vec![
            Message::system(
                "Ringkas percakapan ini menjadi fakta penting maksimal 150 kata. Tanpa basa-basi.",
            ),
            Message::human(to_summarize.chars().take(20_000).collect::<String>()),
        ];
        let invoke = self.llm.invoke(&prompt, &[]);
        let timeout = Duration::from_secs(30);
        let result = tokio::time::timeout(timeout, invoke).await;
        let _ = cancel;
        match result {
            Ok(Ok(res)) if !res.content.trim().is_empty() => {
                let summary = res.content.trim().to_string();
                messages.splice(
                    1..1 + old.len(),
                    [Message::human(format!(
                        "[RINGKASAN PERCAKAPAN SEBELUMNYA]\n{summary}"
                    ))],
                );
                true
            }
            _ => false,
        }
    }

    /// `ask(llm, tools, sessionId, input, opts)` — satu turn penuh.
    pub async fn ask(
        &self,
        session_id: &str,
        input: &str,
        mut opts: AskOptions<'_>,
    ) -> EngineResult<String> {
        let cancel_owned = opts.cancel.clone();
        let cancel = cancel_owned.as_ref();
        if cancel.is_some_and(|c| c.is_cancelled()) {
            return Err(EngineError::aborted());
        }
        let system_prompt = self.get_system_prompt(&opts.env_override);
        let mut memory = self.sessions.load_session(session_id);

        // Tier VOLATILE per-turn.
        let mut volatile_block =
            format!("[INFO SYSTEM]\nSession ID aktif user ini adalah: {session_id}");
        let facts_block = self.facts.format_facts_for_prompt(session_id);
        if !facts_block.is_empty() {
            volatile_block += &format!("\n\n{facts_block}");
        }
        if is_likely_short_chat(input) {
            volatile_block += "\n\n[FAST MODE — pesan turn ini terdeteksi kasual/sangat pendek]\nPesan user kemungkinan besar basa-basi/singkat, BUKAN pertanyaan faktual. Jika benar demikian, balas langsung tanpa memanggil tool apa pun supaya respon cepat. Kalau ternyata tetap butuh tool, panggil seperti biasa — ini cuma hint.";
        }
        if let Some(hook_context) = self.hooks.hook_context_for_turn(session_id, input) {
            if !hook_context.is_empty() {
                volatile_block += &format!("\n\n[KONTEKS DARI PLUGIN HOOKS]\n{hook_context}");
            }
        }

        // Slash invocation manual.
        let mut effective_input = input.to_string();
        if let Some(outcome) = self.hooks.resolve_slash_invocation(input) {
            match outcome {
                SlashOutcome::Ambiguous(message) => return Ok(message),
                SlashOutcome::Directive { name, directive } => {
                    effective_input = directive;
                    if let Some(on_event) = opts.on_event.as_deref_mut() {
                        on_event(ChatEvent::SkillRead { name });
                    }
                }
            }
        }

        // Thinking soft-switch (tidak menyentuh `input` tersimpan).
        let thinking = self
            .cfg
            .thinking
            .unwrap_or_else(|| get_thinking(&self.cfg.root_dir));
        effective_input = apply_thinking_tag(&effective_input, thinking, &self.cfg.model_name);

        let system_message = if self.cfg.provider == "anthropic" {
            Message::System(SystemContent::Blocks(vec![
                SystemBlock::cached(system_prompt),
                SystemBlock::text(volatile_block),
            ]))
        } else {
            Message::system(format!("{system_prompt}\n\n{volatile_block}"))
        };

        let mut messages: Vec<Message> = vec![system_message];
        messages.extend(memory_to_messages(&memory, self.cfg.max_context_messages));
        messages.push(Message::human(effective_input));

        // Link budget + kompaksi semantik.
        self.apply_link_budget(session_id, &mut messages, cancel)
            .await;

        // Lazy tool resolution.
        let all_tool_defs = ToolDefinition::from_registry(&self.tools);
        let active_tools = self.resolve_lazy_tools(input, &all_tool_defs);

        let response = match self
            .invoke_with_failover(&messages, &active_tools, cancel)
            .await
        {
            Ok(r) => r,
            Err(err) => {
                if err.code.as_deref() == Some("__compactFirst")
                    && !cancel.is_some_and(|c| c.is_cancelled())
                {
                    if self.emergency_compact(&mut messages, cancel).await {
                        match self
                            .invoke_with_failover(&messages, &active_tools, cancel)
                            .await
                        {
                            Ok(r) => r,
                            Err(e2) => {
                                return self
                                    .handle_invoke_error(
                                        e2,
                                        &messages,
                                        &all_tool_defs,
                                        session_id,
                                        &mut opts,
                                    )
                                    .await
                            }
                        }
                    } else {
                        return self
                            .handle_invoke_error(
                                err,
                                &messages,
                                &all_tool_defs,
                                session_id,
                                &mut opts,
                            )
                            .await;
                    }
                } else {
                    return self
                        .handle_invoke_error(err, &messages, &all_tool_defs, session_id, &mut opts)
                        .await;
                }
            }
        };

        self.record_usage(session_id, &response);
        let mut used_tools: HashSet<String> = HashSet::new();
        let mut final_text = response.content.clone();
        let mut tool_calls = response.tool_calls.clone();

        if !tool_calls.is_empty() {
            let mut work_messages = messages.clone();
            let mut ai_msg = response;
            let mut always_allowed: HashSet<String> = HashSet::new();
            let mut iterations = 0usize;
            while !tool_calls.is_empty() && !cancel.is_some_and(|c| c.is_cancelled()) {
                iterations += 1;
                if iterations > self.cfg.max_tool_iterations {
                    final_text += &format!(
                        "\n\n⚠️ Dihentikan: batas {} iterasi tool tercapai dalam satu giliran.",
                        self.cfg.max_tool_iterations
                    );
                    break;
                }
                work_messages.push(Message::Ai(ai_msg.clone()));

                // Approval + event (sekuensial), lalu eksekusi paralel.
                for tool_call in &tool_calls {
                    let is_internal_router = matches!(
                        tool_call.name.as_str(),
                        "invoke_subagent" | "send_message" | "manage_subagents"
                    );
                    if !is_internal_router {
                        if let Some(on_event) = opts.on_event.as_deref_mut() {
                            on_event(ChatEvent::ToolUse {
                                name: tool_call.name.clone(),
                                args: tool_call.args.clone(),
                            });
                        }
                    }
                    let decision = if always_allowed.contains(&tool_call.name) {
                        ApprovalDecision {
                            allowed: true,
                            auto_approved: true,
                            always_this_turn: false,
                            reason: None,
                        }
                    } else {
                        let decision = resolve_approval(
                            &tool_call.name,
                            &tool_call.args,
                            opts.mode,
                            opts.on_approval
                                .as_deref_mut()
                                .map(|cb| cb as &mut ApprovalCallback<'_>),
                        );
                        if decision.always_this_turn {
                            always_allowed.insert(tool_call.name.clone());
                        }
                        decision
                    };
                    if !decision.allowed {
                        return Err(EngineError::user_abort(
                            decision
                                .reason
                                .unwrap_or_else(|| "Ditolak oleh user.".to_string()),
                        ));
                    }
                }

                let tool_results = self
                    .execute_tools_parallel(session_id, &tool_calls, &mut opts)
                    .await;
                self.hooks.record_tool_sequence(
                    session_id,
                    &tool_calls
                        .iter()
                        .map(|t| t.name.clone())
                        .collect::<Vec<_>>(),
                );
                work_messages.extend(tool_results);

                ai_msg = self
                    .invoke_with_failover(&work_messages, &all_tool_defs, cancel)
                    .await
                    .map_err(EngineError::from)?;
                self.record_usage(session_id, &ai_msg);
                final_text = ai_msg.content.clone();
                for t in &tool_calls {
                    used_tools.insert(t.name.clone());
                }
                tool_calls = ai_msg.tool_calls.clone();
            }
        }

        self.hooks.evaluate_and_extract_skill(
            session_id,
            input,
            &final_text,
            &used_tools.into_iter().collect::<Vec<_>>(),
        );

        // Simpan riwayat + judul stage-1 + upgrade stage-2.
        memory.push(StoredMessage::user(input));
        memory.push(StoredMessage::assistant(final_text.clone()));
        if let Err(e) = self.sessions.save_session(session_id, &memory) {
            eprintln!("[chat] gagal simpan memory: {e}");
        } else {
            self.facts.update_search_index(session_id, &memory);
            self.sessions.touch_session(
                session_id,
                Some(&input.chars().take(200).collect::<String>()),
            );
            if self.cfg.title_upgrade {
                let store = self.sessions.clone();
                let llm = self.llm.clone();
                let sid = session_id.to_string();
                let user_message = input.to_string();
                tokio::spawn(async move {
                    crate::title::upgrade_title(&store, &llm, &sid, &user_message).await;
                });
            }
        }

        Ok(final_text)
    }

    async fn execute_tools_parallel(
        &self,
        session_id: &str,
        tool_calls: &[ToolCall],
        opts: &mut AskOptions<'_>,
    ) -> Vec<Message> {
        // Tool Rust sinkron; jalankan di blocking pool supaya paralel
        // seperti Promise.all JS. Hasil dijaga urutannya.
        let mut handles = Vec::new();
        for tool_call in tool_calls {
            let tools = self.tools.clone();
            let hooks = self.hooks.clone();
            let mut ctx = self.tool_ctx.clone();
            ctx.session_id = if session_id.is_empty() {
                "global".to_string()
            } else {
                session_id.to_string()
            };
            let sid = session_id.to_string();
            let tc = tool_call.clone();
            let started = Instant::now();
            handles.push((
                tc.name.clone(),
                started,
                tokio::task::spawn_blocking(move || {
                    execute_tool_with(&tools, &*hooks, &ctx, &sid, &tc)
                }),
            ));
        }
        let mut results = Vec::new();
        for (name, started, handle) in handles {
            let mut result = handle.await.unwrap_or_else(|e| Message::Tool {
                tool_call_id: String::new(),
                content: serde_json::json!({
                    "success": false,
                    "error": e.to_string(),
                })
                .to_string(),
                name: Some(name.clone()),
            });
            let is_internal_router = matches!(
                name.as_str(),
                "invoke_subagent" | "send_message" | "manage_subagents"
            );
            if !is_internal_router {
                if let Some(on_event) = opts.on_event.as_deref_mut() {
                    on_event(ChatEvent::ToolResult {
                        name: name.clone(),
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }
            }
            if let Message::Tool { content, .. } = &mut result {
                *content = truncate_tool_output(content);
            }
            results.push(result);
        }
        results
    }

    async fn apply_link_budget(
        &self,
        session_id: &str,
        messages: &mut Vec<Message>,
        cancel: Option<&CancelToken>,
    ) {
        let budget = self.cfg.link_budget;
        let total_chars: usize = messages
            .iter()
            .map(|m| m.content_text().encode_utf16().count())
            .sum();

        if total_chars > (budget as f64 * 0.8) as usize && messages.len() >= 10 {
            let old: Vec<Message> = messages[1..messages.len() - 4].to_vec();
            // Ekstrak fakta semantik (cooldown 10 menit, fire-and-forget).
            let should_extract = {
                let mut cooldown = self.compaction_cooldown.lock().unwrap();
                let last = cooldown.get(session_id).copied().unwrap_or(0);
                if now_ms().saturating_sub(last) > 10 * 60 * 1000 {
                    cooldown.insert(session_id.to_string(), now_ms());
                    true
                } else {
                    false
                }
            };
            if should_extract {
                let facts = self.facts.clone();
                let llm = self.llm.clone();
                let sid = session_id.to_string();
                tokio::spawn(async move {
                    facts.extract_semantic_facts(&sid, &old, &llm).await;
                });
            }
            // Kompresi semantik sinkron.
            let to_summarize = messages[1..messages.len() - 4]
                .iter()
                .map(|m| {
                    format!(
                        "{}: {}",
                        role_of(m),
                        m.content_text().chars().take(300).collect::<String>()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let prompt = vec![
                Message::system("Ringkas percakapan berikut menjadi poin-poin fakta penting maksimal 200 kata. Fokus pada keputusan, preferensi user, dan konteks teknis. Tanpa basa-basi."),
                Message::human(to_summarize.chars().take(30_000).collect::<String>()),
            ];
            if let Ok(res) = self.invoke_with_failover(&prompt, &[], cancel).await {
                if !res.content.trim().is_empty() {
                    let old_len = messages.len() - 5;
                    messages.splice(
                        1..1 + old_len,
                        [Message::human(format!(
                            "[RINGKASAN SEMANTIK PERCAKAPAN SEBELUMNYA]\n{}",
                            res.content.trim()
                        ))],
                    );
                }
            }
        }

        // enforceLinkBudget atas representasi {role, content}.
        let flat: Vec<ChatMessage> = messages
            .iter()
            .map(|m| ChatMessage::new(role_of(m), m.content_text()))
            .collect();
        let result = enforce_link_budget(flat, budget);
        if result.trimmed {
            // Petakan balik: yang dibuang adalah pesan lama dari indeks 1,
            // jadi pertahankan system + ekor sebanyak hasil.
            let keep_tail = result.messages.len().saturating_sub(1);
            let tail: Vec<Message> = messages[messages.len() - keep_tail..].to_vec();
            let system = messages[0].clone();
            *messages = std::iter::once(system).chain(tail).collect();
            eprintln!(
                "[chat] {} pesan lama dipangkas (link budget {budget} chars)",
                result.dropped
            );
        }
    }

    fn resolve_lazy_tools(&self, input: &str, all: &[ToolDefinition]) -> Vec<ToolDefinition> {
        if input.is_empty() || all.is_empty() {
            return all.to_vec();
        }
        let context_tokens = self
            .cfg
            .model_context_tokens
            .or_else(|| parse_context_tokens(&self.cfg.model_name).map(|n| n as f64));
        let resolution =
            resolve_lazy_tool_names(Some(input), context_tokens, self.cfg.lazy_bypass_tokens);
        match resolution.mode {
            LazyMode::Smalltalk => Vec::new(),
            LazyMode::Full | LazyMode::BypassLargeContext => all.to_vec(),
            LazyMode::Filtered => {
                let all_names: Vec<String> = all.iter().map(|t| t.name.clone()).collect();
                let keep = filter_tool_names(&all_names, resolution.names.as_deref());
                all.iter()
                    .filter(|t| keep.contains(&t.name))
                    .cloned()
                    .collect()
            }
        }
    }

    /// Jalur error invoke pertama: pesan auth 401, ReAct fallback untuk
    /// model tanpa tool-calling, selain itu throw.
    async fn handle_invoke_error(
        &self,
        err: ProviderError,
        messages: &[Message],
        all_tool_defs: &[ToolDefinition],
        session_id: &str,
        opts: &mut AskOptions<'_>,
    ) -> EngineResult<String> {
        if opts.cancel.as_ref().is_some_and(|c| c.is_cancelled())
            || err.message == "Dibatalkan oleh user."
        {
            return Err(EngineError::aborted());
        }
        if err.status == Some(401)
            || err.message.contains("Invalid API Key")
            || err.code.as_deref() == Some("invalid_api_key")
        {
            let active_provider = if self.cfg.provider.is_empty() {
                "ai".to_string()
            } else {
                self.cfg.provider.to_lowercase()
            };
            let key_url = match active_provider.as_str() {
                "groq" => Some("https://console.groq.com"),
                "gemini" => Some("https://aistudio.google.com/app/apikey"),
                "openrouter" => Some("https://openrouter.ai/keys"),
                "openai" => Some("https://platform.openai.com/api-keys"),
                "anthropic" => Some("https://console.anthropic.com/settings/keys"),
                "huggingface" => Some("https://huggingface.co/settings/tokens"),
                "mistral" => Some("https://console.mistral.ai/api-keys"),
                _ => None,
            };
            let mut key_help =
                "1. Ketik **`emora model`** atau **`emora setup`** di terminal untuk memasukkan API Key baru."
                    .to_string();
            match key_url {
                Some(url) => {
                    key_help +=
                        &format!("\n2. Dapatkan API Key baru untuk **{active_provider}** di: {url}")
                }
                None => {
                    key_help += &format!(
                        "\n2. Buat API Key baru dari dashboard provider **{active_provider}**."
                    )
                }
            }
            return Ok(format!(
                "⚠️ **[ERROR AUTHENTICATION - 401 Invalid API Key]**\n\nAPI Key yang dikonfigurasi di file `.env` untuk provider **{active_provider}** tidak valid atau sudah tidak aktif.\n\n💡 **Cara Mengatasi:**\n{key_help}"
            ));
        }

        let is_tool_err = [
            "--jinja",
            "requires jinja",
            "does not support tools",
            "does not support function",
            "tools are not supported",
        ]
        .iter()
        .any(|needle| err.message.contains(needle));
        if is_tool_err {
            let plain_llm: &dyn ChatLlm = match &self.plain_llm {
                Some(p) => &**p,
                None => &*self.llm,
            };
            let tools = self.tools.clone();
            let hooks = self.hooks.clone();
            let tool_ctx = self.tool_ctx.clone();
            let sid = session_id.to_string();
            let executor = move |tc: ToolCall| {
                let tools = tools.clone();
                let hooks = hooks.clone();
                let mut ctx = tool_ctx.clone();
                ctx.session_id = if sid.is_empty() {
                    "global".to_string()
                } else {
                    sid.clone()
                };
                let sid2 = sid.clone();
                Box::pin(async move {
                    let result = execute_tool_with(&tools, &*hooks, &ctx, &sid2, &tc);
                    result.content_text().to_string()
                }) as crate::llm::BoxFuture<'static, String>
            };
            let mut noop_event = |_: ChatEvent| {};
            let on_event: &mut (dyn FnMut(ChatEvent) + Send) = match opts.on_event.as_deref_mut() {
                Some(cb) => cb,
                None => &mut noop_event,
            };
            let react_opts = ReactOptions {
                invoke_timeout: self.cfg.invoke_timeout,
                ..Default::default()
            };
            match run_react_loop(
                plain_llm,
                messages,
                all_tool_defs,
                &executor,
                on_event,
                opts.cancel.as_ref(),
                &react_opts,
            )
            .await
            {
                Ok(text) => return Ok(text),
                Err(react_err) => {
                    let model_name = if self.cfg.model_name.is_empty() {
                        "(model kamu)".to_string()
                    } else {
                        self.cfg.model_name.clone()
                    };
                    let _ = model_name;
                    return Ok(format!(
                        "⚠️ **[ERROR: Ollama server / model tidak support tool calling]**\n\nEMORA mencoba menjalankan tools via native API dan ReAct engine, namun gagal dengan pesan:\n`{}`\n\n💡 **Cara Mengatasi (Pilih salah satu):**\n1. **Gunakan qwen2.5:0.5b / qwen2.5:1.5b** — jalankan `ollama pull qwen2.5:0.5b` lalu ganti model dengan **`emora model`**.\n2. **Update Ollama ke versi terbaru**:\n   `curl -fsSL https://ollama.com/install.sh | sh`\n3. **Ganti ke provider Cloud gratis (Groq / Gemini)** yang 100% mendukung tool-calling.",
                        react_err.message
                    ));
                }
            }
        }

        Err(err.into())
    }
}

fn execute_tool_with(
    tools: &ToolRegistry,
    hooks: &dyn EngineHooks,
    ctx: &ToolContext,
    session_id: &str,
    tool_call: &ToolCall,
) -> Message {
    let tool_result = |content: String| Message::Tool {
        tool_call_id: tool_call.id.clone(),
        content,
        name: Some(tool_call.name.clone()),
    };
    if tools.get(&tool_call.name).is_none() {
        return tool_result(
            serde_json::json!({
                "success": false,
                "error": format!("Tool '{}' tidak ditemukan", tool_call.name),
            })
            .to_string(),
        );
    }
    if let PreToolDecision::Blocked(reason) =
        hooks.pre_tool_use(session_id, &tool_call.name, &tool_call.args)
    {
        return tool_result(
            serde_json::json!({
                "success": false,
                "error": format!("[PreToolUse hook] {reason}"),
            })
            .to_string(),
        );
    }
    let mut content = tools.execute(ctx, &tool_call.name, &tool_call.args);
    if let Some(post_ctx) =
        hooks.post_tool_use(session_id, &tool_call.name, &tool_call.args, &content)
    {
        if !post_ctx.is_empty() {
            content += &format!("\n\n[PostToolUse hook]\n{post_ctx}");
        }
    }
    tool_result(content)
}

/// Truncation output tool > 12.000 char: head/tail 6.000, sejajarkan
/// newline terdekat (FEATURE #4 chat.js).
pub fn truncate_tool_output(content: &str) -> String {
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= 12_000 {
        return content.to_string();
    }
    let keep = 6_000;
    let mut head: String = chars[..keep].iter().collect();
    let mut tail: String = chars[chars.len() - keep..].iter().collect();
    if let Some(idx) = head.rfind('\n') {
        if idx > (keep as f64 * 0.8) as usize {
            head.truncate(idx);
        }
    }
    if let Some(idx) = tail.find('\n') {
        if idx < (keep as f64 * 0.2) as usize {
            tail = tail[idx..].to_string();
        }
    }
    format!("{head}\n\n... [TRUNCATED DUE TO LENGTH] ...\n\n{tail}")
}

fn role_of(message: &Message) -> &'static str {
    match message {
        Message::System(_) => "system",
        Message::Human(_) => "user",
        Message::Ai(_) => "assistant",
        Message::Tool { .. } => "tool",
    }
}

/// `memoryToMessages` — window N terakhir, hanya user/assistant.
pub fn memory_to_messages(memory: &[StoredMessage], max: usize) -> Vec<Message> {
    let start = memory.len().saturating_sub(max);
    memory[start..]
        .iter()
        .filter_map(|msg| match msg.role.as_str() {
            "user" => Some(Message::human(msg.content.clone())),
            "assistant" => Some(Message::ai(msg.content.clone())),
            _ => None,
        })
        .collect()
}

/// `isLikelyShortChat` — fast-path basa-basi.
pub fn is_likely_short_chat(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return false;
    }
    static SMALLTALK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = SMALLTALK.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(hai|halo+|hi|hei|hy|hello|hey|p+ag+i|si+ang|so+re|ma+lam|thanks?|thx|makasih|terima\s*kasih|oke*|ok|sip|mantap|ya|iya|gpp|santai|wkwk+|haha+|bye|dadah|see\s*ya)[\s!.,?]*$",
        )
        .unwrap()
    });
    if trimmed.encode_utf16().count() <= 40 && re.is_match(trimmed) {
        return true;
    }
    if trimmed.encode_utf16().count() <= 12 && !trimmed.contains('?') {
        return true;
    }
    false
}

/// Bangun daftar LLM failover dari env seperti JS `invokeWithFailover`:
/// `MODEL_FAILOVER` (default "groq,gemini,openrouter,ollama") minus
/// provider aktif. Provider yang gagal dibuat (mis. key hilang di
/// keluarga direct) dilewati — JS baru gagal saat mencobanya.
pub fn failover_llms_from_env(env: &Env, tools: Vec<ToolDefinition>) -> Vec<FailoverLlm> {
    let current = emora_provider::detect_provider(env);
    let config = env
        .get("MODEL_FAILOVER")
        .unwrap_or("groq,gemini,openrouter,ollama")
        .to_string();
    let mut out = Vec::new();
    for name in config
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|p| !p.is_empty() && *p != current)
    {
        if let Ok(client) = emora_provider::create_llm(
            env,
            tools.clone(),
            Some(&name),
            &emora_provider::CreateOptions::default(),
        ) {
            out.push((name, Arc::new(client) as Arc<dyn ChatLlm>));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_matrix() {
        // Tanpa callback: semua boleh (kecuali plan block).
        let d = resolve_approval("bash", &Value::Null, Mode::Autonomous, None);
        assert!(d.allowed);
        let d = resolve_approval("bash", &Value::Null, Mode::Plan, None);
        assert!(!d.allowed);
        assert!(d.reason.unwrap().contains("Mode plan aktif"));
        let d = resolve_approval("patch", &Value::Null, Mode::Plan, None);
        assert!(d.allowed);

        // Tool aman tidak pernah tanya.
        let asked = std::sync::atomic::AtomicBool::new(false);
        let mut cb = |_: &str, _: &Value, _: Mode| {
            asked.store(true, std::sync::atomic::Ordering::SeqCst);
            Approval::Denied
        };
        let d = resolve_approval("read_file", &Value::Null, Mode::Safe, Some(&mut cb));
        assert!(d.allowed && !asked.load(std::sync::atomic::Ordering::SeqCst));

        // Light write auto-approve di autonomous, tanya di safe.
        let d = resolve_approval("write_file", &Value::Null, Mode::Autonomous, Some(&mut cb));
        assert!(d.allowed && d.auto_approved && !asked.load(std::sync::atomic::Ordering::SeqCst));
        let d = resolve_approval("write_file", &Value::Null, Mode::Safe, Some(&mut cb));
        assert!(!d.allowed && asked.load(std::sync::atomic::Ordering::SeqCst));

        // Always.
        let mut always = |_: &str, _: &Value, _: Mode| Approval::AlwaysThisTurn;
        let d = resolve_approval("bash", &Value::Null, Mode::Safe, Some(&mut always));
        assert!(d.allowed && d.always_this_turn);
    }

    #[test]
    fn short_chat_detection() {
        assert!(is_likely_short_chat("hai"));
        assert!(is_likely_short_chat("terima kasih!"));
        assert!(is_likely_short_chat("ok"));
        assert!(!is_likely_short_chat(
            "jelaskan cara kerja compiler rust secara detail"
        ));
        assert!(!is_likely_short_chat(""));
        assert!(!is_likely_short_chat("apa ini?"));
    }

    #[test]
    fn tool_output_truncation() {
        let small = "x".repeat(100);
        assert_eq!(truncate_tool_output(&small), small);
        let big = format!("{}\n{}", "a".repeat(7000), "b".repeat(7000));
        let out = truncate_tool_output(&big);
        assert!(out.contains("[TRUNCATED DUE TO LENGTH]"));
        assert!(out.chars().count() < big.chars().count());
    }

    #[test]
    fn memory_window() {
        let memory: Vec<StoredMessage> = (0..30)
            .map(|i| {
                if i % 2 == 0 {
                    StoredMessage::user(format!("u{i}"))
                } else {
                    StoredMessage::assistant(format!("a{i}"))
                }
            })
            .collect();
        let msgs = memory_to_messages(&memory, 24);
        assert_eq!(msgs.len(), 24);
        assert_eq!(msgs[0].content_text(), "u6");
    }
}
