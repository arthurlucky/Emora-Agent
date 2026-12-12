//! EMORA chat engine — Rust port (Fase 4) of `core/chat.js`,
//! `core/reactEngine.js`, `core/sessionStore.js`, `core/memory.js`,
//! `core/sessionMemory.js`, `core/ag_subagent_engine.js`,
//! `core/swarmEngine.js` (+ `tools/subagent.js`), `core/agentMode.js`,
//! `core/promptSafety.js`, and `core/titleGenerator.js`.
//!
//! Data format follows the JS exactly — JSON files, not SQLite (the
//! migration plan guessed SQLite, the JS is file-based):
//! `memory/<sessionId>.json`, `memory/sessions.meta.json`,
//! `memory/<sessionId>.facts.json`, `.emora/cost/`, `.emora/mode.json`,
//! `.emora/thinking.json` are all read/written compatibly.
//!
//! Known divergences from JS (also in RUST_MIGRATION.md):
//! - Skill registry / plugin hooks / knowledge library / pattern tracker
//!   / auto skill evaluator are Fase 6; the engine takes an
//!   [`EngineHooks`] trait whose default no-op mirrors "nothing
//!   installed" fail-open behaviour.
//! - `onApproval` is synchronous (JS awaits it); approvals for a whole
//!   tool batch are checked before any tool runs (JS runs them in
//!   parallel inside Promise.all, so siblings could execute before a
//!   denial landed).
//! - Lazy tool resolution applies to the primary invoke too (JS only
//!   used the resolved set when building a failover LLM).
//! - Failover LLMs are injected (`failover_llms_from_env` builds them
//!   from `MODEL_FAILOVER` like JS) instead of created lazily mid-error.
//! - No streaming surface in `ask` — JS `ask` also aggregates via
//!   `llm.invoke`; token streaming stays in emora-provider.
//! - Memory dir is explicit config (JS memory.js defaults to
//!   `<root>/memory`, sessionStore.js to `./memory` cwd-relative).
//! - Subagent dedup hash is a std hasher, not md5 (internal only), and
//!   an aborted subagent loop no longer overwrites its status to done.

pub mod chat;
pub mod facts;
pub mod hooks;
pub mod llm;
pub mod prompt;
pub mod react;
pub mod session;
pub mod subagent;
pub mod swarm;
pub mod title;

pub use chat::{
    failover_llms_from_env, get_mode, is_likely_short_chat, is_tool_allowed, memory_to_messages,
    resolve_approval, set_mode, truncate_tool_output, Approval, ApprovalDecision, AskOptions,
    ChatConfig, ChatEngine, ChatEvent, Mode,
};
pub use facts::{Fact, RememberOutcome, SearchHit, SessionFacts};
pub use hooks::{EngineHooks, NoopHooks, PreToolDecision, SlashOutcome};
pub use llm::{BoxFuture, CancelToken, ChatLlm, EngineError, EngineResult};
pub use prompt::{
    apply_thinking_tag, get_thinking, is_small_model, parse_context_tokens, parse_model_size,
    recommend_agent_mode, resolve_agent_path, sanitize_own_context_file,
    scan_for_injection_patterns, set_thinking, truncate_with_head_tail, wrap_untrusted_content,
    AgentFileMode, SystemPromptCache, SystemPromptConfig, ThinkingMode,
};
pub use react::{
    build_react_prompt, parse_react_output, run_react_loop, ParsedReact, ReactOptions,
};
pub use session::{
    generate_title_from_prompt, is_uuid, random_uuid, SessionInfo, SessionMeta, SessionStore,
    StoredMessage,
};
pub use subagent::{
    delegate_to_subagent, DelegateParams, DelegateResult, LlmFactory, SpawnOutcome, SubagentEngine,
    SubagentEvent, SubagentInfo, SubagentStatus,
};
pub use swarm::run_swarm_mesh;
pub use title::upgrade_title;
