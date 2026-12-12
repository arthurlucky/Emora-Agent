//! Port `core/ag_subagent_engine.js` (subagent background) +
//! `tools/subagent.js` (`delegateToSubagent`, dipakai swarm).
//!
//! State murni in-memory seperti JS. Divergensi: LLM dibuat lewat factory
//! yang diinjeksi pemanggil (JS: `createLLM(tools)` dari env), hash dedup
//! memakai hasher std bukan md5 (tidak persisten, hanya kunci internal),
//! dan loop yang dibatalkan tidak menimpa status jadi "done" (quirk JS
//! saat abort di tengah batch tool).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emora_provider::{Message, ToolDefinition};
use emora_tools::{ToolContext, ToolRegistry};

use crate::llm::{CancelToken, ChatLlm};
use crate::session::now_ms;

pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const MAX_ITERATIONS: usize = 20;
pub const MAX_MEMORY_MSGS: usize = 50;
pub const DEDUP_WINDOW_MS: u64 = 30_000;
pub const MAX_CONCURRENT: usize = 5;
pub const CLEANUP_INTERVAL_MS: u64 = 300_000;
pub const TOOL_OUTPUT_CAP: usize = 8_000;
pub const BLOCKED_TOOLS: &[&str] = &[
    "invoke_subagent",
    "send_message",
    "manage_subagents",
    "delegate_to_swarm",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Done,
    Error,
    Timeout,
    Killed,
}

impl SubagentStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SubagentStatus::Running => "running",
            SubagentStatus::Done => "done",
            SubagentStatus::Error => "error",
            SubagentStatus::Timeout => "timeout",
            SubagentStatus::Killed => "killed",
        }
    }

    fn is_terminal(&self) -> bool {
        !matches!(self, SubagentStatus::Running)
    }
}

/// Event padanan EventEmitter JS (`spawn`/`done`/`error`/`timeout`/
/// `killed`/`tools`/`inbox`).
#[derive(Debug, Clone, PartialEq)]
pub enum SubagentEvent {
    Spawn {
        id: String,
        role: String,
        prompt: String,
    },
    Done {
        id: String,
        role: String,
    },
    Error {
        id: String,
        error: String,
    },
    Timeout {
        id: String,
        role: String,
    },
    Killed {
        id: String,
        role: String,
    },
    Tools {
        id: String,
        tools: Vec<String>,
    },
    Inbox {
        id: String,
        preview: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubagentInfo {
    pub id: String,
    pub role: String,
    pub prompt_preview: String,
    pub status: SubagentStatus,
    pub started_at: u64,
    pub elapsed_secs: u64,
    pub tools_used: Vec<String>,
    pub unread: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnOutcome {
    pub id: String,
    pub deduped: bool,
}

pub type LlmFactory = Arc<dyn Fn() -> Result<Arc<dyn ChatLlm>, String> + Send + Sync>;

struct AgentState {
    status: SubagentStatus,
    started_at: u64,
    memory: Vec<Message>,
    tools_used: Vec<String>,
    error: Option<String>,
}

struct Agent {
    id: String,
    role: String,
    prompt_preview: String,
    llm: Arc<dyn ChatLlm>,
    state: Mutex<AgentState>,
    cancel: Mutex<CancelToken>,
}

struct Inner {
    llm_factory: LlmFactory,
    tools: Arc<ToolRegistry>,
    tool_ctx: ToolContext,
    agents: Mutex<HashMap<String, Arc<Agent>>>,
    inbox: Mutex<HashMap<String, Vec<(String, u64)>>>,
    hashes: Mutex<HashMap<String, (String, u64)>>,
    on_event: Option<Arc<dyn Fn(SubagentEvent) + Send + Sync>>,
    max_concurrent: usize,
    dedup_window_ms: u64,
    default_timeout_ms: u64,
}

impl Inner {
    fn emit(&self, event: SubagentEvent) {
        if let Some(cb) = &self.on_event {
            cb(event);
        }
    }

    fn deliver(&self, id: &str, text: String) {
        let preview: String = text.chars().take(120).collect();
        self.inbox
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_default()
            .push((text, now_ms()));
        self.emit(SubagentEvent::Inbox {
            id: id.to_string(),
            preview,
        });
    }

    fn tool_definitions(&self) -> Vec<ToolDefinition> {
        ToolDefinition::from_registry(&self.tools)
            .into_iter()
            .filter(|t| !BLOCKED_TOOLS.contains(&t.name.as_str()))
            .collect()
    }
}

/// Engine subagent background (padanan singleton `engine` JS; di Rust
/// instance dibuat pemanggil, bukan global).
#[derive(Clone)]
pub struct SubagentEngine {
    inner: Arc<Inner>,
}

impl SubagentEngine {
    pub fn new(llm_factory: LlmFactory, tools: Arc<ToolRegistry>, tool_ctx: ToolContext) -> Self {
        SubagentEngine {
            inner: Arc::new(Inner {
                llm_factory,
                tools,
                tool_ctx,
                agents: Mutex::new(HashMap::new()),
                inbox: Mutex::new(HashMap::new()),
                hashes: Mutex::new(HashMap::new()),
                on_event: None,
                max_concurrent: MAX_CONCURRENT,
                dedup_window_ms: DEDUP_WINDOW_MS,
                default_timeout_ms: DEFAULT_TIMEOUT_MS,
            }),
        }
    }

    pub fn with_event_callback(mut self, cb: Arc<dyn Fn(SubagentEvent) + Send + Sync>) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("engine belum di-clone")
            .on_event = Some(cb);
        self
    }

    /// Override batas (test); default persis JS.
    pub fn with_limits(
        mut self,
        max_concurrent: usize,
        dedup_window_ms: u64,
        default_timeout_ms: u64,
    ) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("engine belum di-clone");
        inner.max_concurrent = max_concurrent;
        inner.dedup_window_ms = dedup_window_ms;
        inner.default_timeout_ms = default_timeout_ms;
        self
    }

    fn build_prompt(id: &str, role: &str) -> String {
        format!(
            "Kamu adalah Subagent EMORA yang berjalan di background.\nID: {id} | Peran: {role}\n\nATURAN:\n1. Kamu adalah worker mandiri. Selesaikan tugas yang diberikan dengan AKSI NYATA menggunakan tools yang tersedia.\n2. JANGAN PERNAH mengatakan \"sudah selesai\" atau \"file sudah dibuat\" TANPA benar-benar mengeksekusi tool yang relevan terlebih dahulu.\n3. Jika tool yang kamu butuhkan tidak tersedia, katakan terus terang. JANGAN mengarang hasil.\n4. Saat benar-benar selesai, berikan ringkasan FAKTA: tool apa yang dipanggil, file apa yang dibuat/diubah, dan hasilnya.\n5. Jawab dalam bahasa yang sama dengan instruksi yang diberikan."
        )
    }

    fn dedup_hash(role: &str, prompt: &str) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        format!("{role}::{prompt}").hash(&mut hasher);
        format!("{:012x}", hasher.finish() & 0xffff_ffff_ffff)
    }

    fn short_id() -> String {
        crate::session::random_uuid()[..8].to_string()
    }

    /// `spawn({role, prompt, timeoutMs})` — fire-and-forget.
    pub fn spawn(
        &self,
        role: &str,
        prompt: &str,
        timeout_ms: Option<u64>,
    ) -> Result<SpawnOutcome, String> {
        let inner = &self.inner;
        {
            let agents = inner.agents.lock().unwrap();
            let running = agents
                .values()
                .filter(|a| a.state.lock().unwrap().status == SubagentStatus::Running)
                .count();
            if running >= inner.max_concurrent {
                return Err(format!(
                    "Batas {} subagent bersamaan tercapai. Kill yang sudah selesai dulu.",
                    inner.max_concurrent
                ));
            }
        }
        let hash = Self::dedup_hash(role, prompt);
        if let Some((prev_id, at)) = inner.hashes.lock().unwrap().get(&hash) {
            if now_ms().saturating_sub(*at) < inner.dedup_window_ms {
                return Ok(SpawnOutcome {
                    id: prev_id.clone(),
                    deduped: true,
                });
            }
        }

        let id = Self::short_id();
        let timeout = timeout_ms
            .filter(|t| *t > 0)
            .unwrap_or(inner.default_timeout_ms);
        let llm =
            (inner.llm_factory)().map_err(|e| format!("Gagal membuat LLM untuk subagent: {e}"))?;
        let agent = Arc::new(Agent {
            id: id.clone(),
            role: role.to_string(),
            prompt_preview: prompt.chars().take(80).collect(),
            llm,
            state: Mutex::new(AgentState {
                status: SubagentStatus::Running,
                started_at: now_ms(),
                memory: vec![Message::system(Self::build_prompt(&id, role))],
                tools_used: Vec::new(),
                error: None,
            }),
            cancel: Mutex::new(CancelToken::new()),
        });
        inner
            .agents
            .lock()
            .unwrap()
            .insert(id.clone(), agent.clone());
        inner
            .hashes
            .lock()
            .unwrap()
            .insert(hash, (id.clone(), now_ms()));
        inner.emit(SubagentEvent::Spawn {
            id: id.clone(),
            role: role.to_string(),
            prompt: agent.prompt_preview.clone(),
        });
        self.launch(agent, prompt.to_string(), timeout, true);
        Ok(SpawnOutcome { id, deduped: false })
    }

    fn launch(&self, agent: Arc<Agent>, user_message: String, timeout_ms: u64, emit_error: bool) {
        let inner = self.inner.clone();
        let cancel = agent.cancel.lock().unwrap().clone();
        tokio::spawn(async move {
            let loop_fut = run_agent_loop(&inner, &agent, user_message, &cancel);
            match tokio::time::timeout(Duration::from_millis(timeout_ms), loop_fut).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    let mut state = agent.state.lock().unwrap();
                    if state.status == SubagentStatus::Running {
                        state.status = SubagentStatus::Error;
                        state.error = Some(err.clone());
                        drop(state);
                        if emit_error {
                            inner.deliver(&agent.id, format!("[ERROR] Subagent crash: {err}"));
                            inner.emit(SubagentEvent::Error {
                                id: agent.id.clone(),
                                error: err,
                            });
                        } else {
                            inner.deliver(&agent.id, format!("[ERROR] {err}"));
                        }
                    }
                }
                Err(_) => {
                    // Timeout: hanya bila masih running (kill mendahului).
                    let mut state = agent.state.lock().unwrap();
                    if state.status == SubagentStatus::Running {
                        state.status = SubagentStatus::Timeout;
                        drop(state);
                        cancel.cancel();
                        if emit_error {
                            inner.deliver(
                                &agent.id,
                                format!(
                                    "[TIMEOUT] Subagent {} dihentikan otomatis setelah {}s.",
                                    agent.id,
                                    (timeout_ms as f64 / 1000.0).round() as u64
                                ),
                            );
                            inner.emit(SubagentEvent::Timeout {
                                id: agent.id.clone(),
                                role: agent.role.clone(),
                            });
                        } else {
                            inner.deliver(
                                &agent.id,
                                format!("[TIMEOUT] Subagent {} timeout.", agent.id),
                            );
                        }
                    }
                }
            }
        });
    }

    /// `readInbox` — destructive read.
    pub fn read_inbox(&self, id: &str) -> Vec<String> {
        let mut inbox = self.inner.inbox.lock().unwrap();
        let msgs = inbox.entry(id.to_string()).or_default();
        std::mem::take(msgs)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    pub fn peek_inbox(&self, id: &str) -> usize {
        self.inner
            .inbox
            .lock()
            .unwrap()
            .get(id)
            .map(|v| v.len())
            .unwrap_or(0)
    }

    /// `list()` / `getActiveSubagents`.
    pub fn list(&self) -> Vec<SubagentInfo> {
        let agents = self.inner.agents.lock().unwrap();
        let mut out: Vec<SubagentInfo> = agents
            .values()
            .map(|a| {
                let state = a.state.lock().unwrap();
                let mut tools_used: Vec<String> = Vec::new();
                for t in &state.tools_used {
                    if !tools_used.contains(t) {
                        tools_used.push(t.clone());
                    }
                }
                SubagentInfo {
                    id: a.id.clone(),
                    role: a.role.clone(),
                    prompt_preview: a.prompt_preview.clone(),
                    status: state.status,
                    started_at: state.started_at,
                    elapsed_secs: now_ms().saturating_sub(state.started_at) / 1000,
                    tools_used,
                    unread: self.peek_inbox(&a.id),
                    error: state.error.clone(),
                }
            })
            .collect();
        out.sort_by_key(|a| a.started_at);
        out
    }

    /// `kill(id)` — tanpa syarat status (JS: done pun jadi killed).
    pub fn kill(&self, id: &str) -> bool {
        let agent = self.inner.agents.lock().unwrap().get(id).cloned();
        let Some(agent) = agent else {
            return false;
        };
        agent.cancel.lock().unwrap().cancel();
        agent.state.lock().unwrap().status = SubagentStatus::Killed;
        self.inner.emit(SubagentEvent::Killed {
            id: agent.id.clone(),
            role: agent.role.clone(),
        });
        true
    }

    pub fn kill_all(&self) -> usize {
        let ids: Vec<String> = self.inner.agents.lock().unwrap().keys().cloned().collect();
        ids.iter().filter(|id| self.kill(id)).count()
    }

    /// `sendMessage(id, message)` — hidupkan lagi agent done/error.
    pub fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let agent = self
            .inner
            .agents
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| format!("Subagent {id} tidak ditemukan."))?;
        {
            let mut state = agent.state.lock().unwrap();
            match state.status {
                SubagentStatus::Running => {
                    return Err(format!(
                        "Subagent {id} sedang sibuk, tunggu sampai selesai."
                    ))
                }
                SubagentStatus::Killed | SubagentStatus::Timeout => {
                    return Err(format!(
                        "Subagent {id} sudah mati ({}).",
                        state.status.as_str()
                    ))
                }
                SubagentStatus::Done | SubagentStatus::Error => {}
            }
            state.status = SubagentStatus::Running;
            state.started_at = now_ms();
            state.error = None;
        }
        *agent.cancel.lock().unwrap() = CancelToken::new();
        let timeout = self.inner.default_timeout_ms;
        self.launch(agent, message.to_string(), timeout, false);
        Ok(())
    }

    /// `cleanup()` — buang agent terminal > 5 menit, hash > 60 detik,
    /// inbox yatim kosong. (JS menjalankannya via interval; pemanggil
    /// Rust menjadwalkan sendiri.)
    pub fn cleanup(&self) {
        let now = now_ms();
        {
            let mut agents = self.inner.agents.lock().unwrap();
            agents.retain(|_, a| {
                let state = a.state.lock().unwrap();
                !(state.status.is_terminal()
                    && now.saturating_sub(state.started_at) > CLEANUP_INTERVAL_MS)
            });
        }
        self.inner
            .hashes
            .lock()
            .unwrap()
            .retain(|_, (_, at)| now.saturating_sub(*at) <= 60_000);
        let agents = self.inner.agents.lock().unwrap();
        self.inner
            .inbox
            .lock()
            .unwrap()
            .retain(|id, msgs| agents.contains_key(id) || !msgs.is_empty());
    }
}

async fn run_agent_loop(
    inner: &Arc<Inner>,
    agent: &Arc<Agent>,
    user_message: String,
    cancel: &CancelToken,
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Ok(());
    }
    {
        let mut state = agent.state.lock().unwrap();
        state.status = SubagentStatus::Running;
        state.memory.push(Message::human(user_message));
    }
    let tool_defs = inner.tool_definitions();
    let mut iterations = 0usize;
    while iterations < MAX_ITERATIONS {
        iterations += 1;
        if cancel.is_cancelled() {
            return Ok(());
        }
        // Memory compaction: system + penanda + 20 terakhir.
        let messages = {
            let mut state = agent.state.lock().unwrap();
            if state.memory.len() > MAX_MEMORY_MSGS {
                let sys = state.memory[0].clone();
                let recent: Vec<Message> = state.memory[state.memory.len() - 20..].to_vec();
                let mut compacted = vec![
                    sys,
                    Message::human(
                        "[CONTEXT COMPACTED] Pesan-pesan sebelumnya telah diringkas untuk menghemat memori. Lanjutkan tugasmu.",
                    ),
                ];
                compacted.extend(recent);
                state.memory = compacted;
            }
            state.memory.clone()
        };

        let response = match agent.llm.invoke(&messages, &tool_defs).await {
            Ok(r) => r,
            Err(e) => {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                return Err(e.message);
            }
        };
        let tool_calls = response.tool_calls.clone();
        agent
            .state
            .lock()
            .unwrap()
            .memory
            .push(Message::Ai(response.clone()));

        if tool_calls.is_empty() {
            let mut content = response.content.clone();
            if content.is_empty() {
                content = "(kosong)".to_string();
            }
            {
                let mut state = agent.state.lock().unwrap();
                if state.status != SubagentStatus::Running {
                    return Ok(());
                }
                state.status = SubagentStatus::Done;
            }
            inner.deliver(&agent.id, content);
            inner.emit(SubagentEvent::Done {
                id: agent.id.clone(),
                role: agent.role.clone(),
            });
            return Ok(());
        }

        inner.emit(SubagentEvent::Tools {
            id: agent.id.clone(),
            tools: tool_calls.iter().map(|t| t.name.clone()).collect(),
        });
        for tc in &tool_calls {
            if cancel.is_cancelled() {
                return Ok(());
            }
            let available =
                inner.tools.get(&tc.name).is_some() && !BLOCKED_TOOLS.contains(&tc.name.as_str());
            let content = if !available {
                format!("Error: Tool \"{}\" tidak tersedia untuk subagent.", tc.name)
            } else {
                agent.state.lock().unwrap().tools_used.push(tc.name.clone());
                let mut result = inner.tools.execute(&inner.tool_ctx, &tc.name, &tc.args);
                if result.chars().count() > TOOL_OUTPUT_CAP {
                    let half = TOOL_OUTPUT_CAP / 2;
                    let head: String = result.chars().take(half).collect();
                    let tail: String = result.chars().skip(result.chars().count() - half).collect();
                    result = format!("{head}\n...[TRUNCATED]...\n{tail}");
                }
                result
            };
            agent.state.lock().unwrap().memory.push(Message::Tool {
                tool_call_id: tc.id.clone(),
                content,
                name: Some(tc.name.clone()),
            });
        }
    }

    // Batas iterasi tercapai.
    let used = {
        let mut state = agent.state.lock().unwrap();
        if state.status != SubagentStatus::Running {
            return Ok(());
        }
        state.status = SubagentStatus::Done;
        let mut uniq: Vec<String> = Vec::new();
        for t in &state.tools_used {
            if !uniq.contains(t) {
                uniq.push(t.clone());
            }
        }
        if uniq.is_empty() {
            "(tidak ada)".to_string()
        } else {
            uniq.join(", ")
        }
    };
    inner.deliver(
        &agent.id,
        format!(
            "[SYSTEM] Subagent selesai setelah {iterations} iterasi tool.\nTools digunakan: {used}"
        ),
    );
    inner.emit(SubagentEvent::Done {
        id: agent.id.clone(),
        role: agent.role.clone(),
    });
    Ok(())
}

// ── delegateToSubagent (tools/subagent.js) ───────────────────────────────────

#[derive(Debug, Clone)]
pub struct DelegateParams {
    pub task: String,
    pub context: String,
    pub timeout_ms: u64,
    pub allowed_tools: Vec<String>,
}

impl DelegateParams {
    pub fn new(task: impl Into<String>) -> Self {
        DelegateParams {
            task: task.into(),
            context: String::new(),
            timeout_ms: 300_000,
            allowed_tools: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DelegateResult {
    pub success: bool,
    pub result: String,
    pub tokens_used: u64,
    pub error: Option<String>,
}

/// `delegateToSubagent` — sub-agent terisolasi (default tanpa tool),
/// maks 15 iterasi tool, timeout 300 detik.
pub async fn delegate_to_subagent(
    llm: &Arc<dyn ChatLlm>,
    tools: &Arc<ToolRegistry>,
    tool_ctx: &ToolContext,
    params: &DelegateParams,
) -> DelegateResult {
    let fail = |error: String| DelegateResult {
        success: false,
        result: String::new(),
        tokens_used: 0,
        error: Some(error),
    };
    let allowed: Vec<String> = params
        .allowed_tools
        .iter()
        .filter(|n| n.as_str() != "delegate_to_subagent")
        .cloned()
        .collect();
    let tool_defs: Vec<ToolDefinition> = ToolDefinition::from_registry(tools)
        .into_iter()
        .filter(|t| allowed.contains(&t.name))
        .collect();

    let access_line = if tool_defs.is_empty() {
        "Kamu murni TERISOLASI (brain-in-a-vat) dan TIDAK memiliki akses ke tools (tidak bisa membaca file, tidak bisa mengeksekusi script, tidak bisa search web).".to_string()
    } else {
        format!(
            "Kamu HANYA memiliki akses ke alat (tools) berikut: {}. Gunakan alat tersebut dengan bijak.",
            tool_defs
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let context_block = if params.context.is_empty() {
        String::new()
    } else {
        format!("KONTEKS TAMBAHAN:\n{}\n", params.context)
    };
    let system_prompt = format!(
        "Kamu adalah sub-agent spesialis yang diutus untuk menyelesaikan tugas.\n{access_line}\n\nATURAN UTAMA:\n- Selesaikan tugas HANYA berdasarkan instruksi dan konteks yang diberikan di bawah.\n- Jangan pernah menyuruh user atau main agent untuk memberikan akses atau menjalankan command jika kamu tidak punya toolsnya.\n- Jika ada informasi yang kurang, buat asumsi yang masuk akal dan cantumkan asumsi tersebut.\n- Berikan hasil yang sudah final, lengkap, dan dapat langsung digunakan oleh main agent.\n- Langsung ke poin permasalahan, tidak perlu basa-basi.\n\n{context_block}\nTUGAS KAMU:"
    );
    let mut messages = vec![
        Message::system(system_prompt),
        Message::human(params.task.clone()),
    ];

    let work = async {
        let mut tokens_used = 0u64;
        for _ in 0..15 {
            let response = llm.invoke(&messages, &tool_defs).await?;
            if let Some(usage) = response.usage {
                if usage.total_tokens > 0 {
                    tokens_used = usage.total_tokens;
                }
            }
            let tool_calls = response.tool_calls.clone();
            messages.push(Message::Ai(response));
            if tool_calls.is_empty() {
                break;
            }
            for tc in &tool_calls {
                let content = if tool_defs.iter().any(|t| t.name == tc.name) {
                    tools.execute(tool_ctx, &tc.name, &tc.args)
                } else {
                    format!("Error: Tool {} tidak ditemukan.", tc.name)
                };
                messages.push(Message::Tool {
                    tool_call_id: tc.id.clone(),
                    content,
                    name: Some(tc.name.clone()),
                });
            }
        }
        Ok::<(Vec<Message>, u64), emora_provider::ProviderError>((messages, tokens_used))
    };

    match tokio::time::timeout(Duration::from_millis(params.timeout_ms), work).await {
        Err(_) => fail("Timeout: Sub-agent memakan waktu terlalu lama.".to_string()),
        Ok(Err(e)) => fail(e.message),
        Ok(Ok((messages, mut tokens_used))) => {
            let result = match messages.last() {
                Some(Message::Ai(ai)) => ai.content.clone(),
                Some(other) => other.content_text().to_string(),
                None => String::new(),
            };
            let result = result.trim().to_string();
            if tokens_used == 0 {
                tokens_used = (result.split_whitespace().count() as f64 * 1.3).floor() as u64;
            }
            DelegateResult {
                success: true,
                result,
                tokens_used,
                error: None,
            }
        }
    }
}
