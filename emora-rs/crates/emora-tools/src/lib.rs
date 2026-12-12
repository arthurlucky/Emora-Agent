//! EMORA built-in tools — Rust port (Fase 2).
//!
//! Replaces LangChain's `DynamicStructuredTool` + zod with a small
//! [`Tool`] trait: name, description, JSON-Schema for arguments, and a
//! synchronous `execute` returning the same human/LLM-readable string
//! the JS tools return (including `❌ …` error strings — tool failures
//! are data for the model, not exceptions).
//!
//! Ported in this phase: `read_file`, `write_file`, `list_files`,
//! `datetime`, `todo_write`, `bash`, `search_text`, `patch`, `undo`,
//! `redo`. The remaining ~36 tools land with the phases that need them
//! (provider/chat/gateway).

pub mod bash;
pub mod datetime;
pub mod file_tools;
pub mod patch;
pub mod search;
pub mod todo;
pub mod undo;

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use emora_core::tool_manifest::canonical_name;

/// Pengiriman file ke user chat (bash `sendFile`, Fase 7): gateway
/// menyuntikkan callback ini; argumen (session_id, path absolut, caption),
/// return string hasil seperti JS. Sinkron — implementasi gateway
/// memblokir thread tool sambil menunggu pengiriman async selesai.
pub type FileSender = Arc<dyn Fn(&str, &Path, Option<&str>) -> String + Send + Sync>;

/// Shared execution context (the JS tools read these from cwd/env/globals).
#[derive(Clone)]
pub struct ToolContext {
    /// EMORA install root; `.emora/` state (todos, undo, backends) lives here.
    pub root: PathBuf,
    /// Base for relative tool paths (JS: `$EMORA_BOUNDED_WORKSPACE` or home).
    pub workspace_dir: PathBuf,
    /// When set, resolved paths must stay inside (JS `EMORA_BOUNDED_WORKSPACE`).
    pub bounded_workspace: Option<PathBuf>,
    pub session_id: String,
    /// Currently running bash jobs (JS `activeBashJobs`, read by the TUI).
    pub bash_jobs: Arc<Mutex<HashMap<String, BashJob>>>,
    /// Callback kirim file gateway (bash `sendFile`); `None` di luar
    /// gateway (CLI/TUI) — sendFile melaporkan gateway tidak aktif.
    pub file_sender: Option<FileSender>,
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext")
            .field("root", &self.root)
            .field("workspace_dir", &self.workspace_dir)
            .field("bounded_workspace", &self.bounded_workspace)
            .field("session_id", &self.session_id)
            .field("file_sender", &self.file_sender.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct BashJob {
    pub command: String,
    pub pid: Option<u32>,
    pub start_ms: u128,
}

impl ToolContext {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let bounded = std::env::var("EMORA_BOUNDED_WORKSPACE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let workspace_dir = bounded
            .clone()
            .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        ToolContext {
            root: root.into(),
            workspace_dir,
            bounded_workspace: bounded,
            session_id: std::env::var("EMORA_SESSION_ID")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "_default".to_string()),
            bash_jobs: Arc::new(Mutex::new(HashMap::new())),
            file_sender: None,
        }
    }

    /// Test/embedding constructor with explicit dirs.
    pub fn with_dirs(root: impl Into<PathBuf>, workspace_dir: impl Into<PathBuf>) -> Self {
        ToolContext {
            root: root.into(),
            workspace_dir: workspace_dir.into(),
            bounded_workspace: None,
            session_id: "_default".to_string(),
            bash_jobs: Arc::new(Mutex::new(HashMap::new())),
            file_sender: None,
        }
    }

    pub fn undo_store(&self) -> undo::UndoStore {
        undo::UndoStore::new(self.root.join(".emora/undo"), self.session_id.clone())
    }

    /// Port of `utils/workspace.js: resolveWorkspacePath`.
    /// Divergence: the boundary check is component-wise (`Path::starts_with`)
    /// instead of JS string prefix, so `/bound-evil` no longer passes a
    /// `/bound` bound.
    pub fn resolve_workspace_path(&self, target: &str) -> Result<PathBuf, String> {
        let mut clean = target.trim().to_string();
        for prefix in ["./workspaces/", "workspaces/", "./workspaces", "workspaces"] {
            if let Some(rest) = clean.strip_prefix(prefix) {
                clean = rest.to_string();
                break;
            }
        }
        let candidate = Path::new(&clean);
        let resolved = if candidate.is_absolute() {
            normalize_path(candidate)
        } else {
            normalize_path(&self.workspace_dir.join(candidate))
        };
        if let Some(bound) = &self.bounded_workspace {
            let bound = normalize_path(bound);
            if !resolved.starts_with(&bound) {
                return Err(format!(
                    "Akses ditolak! Emora dibatasi hanya di dalam folder: {}",
                    bound.display()
                ));
            }
        }
        Ok(resolved)
    }
}

/// Lexical path normalisation (resolve `.`/`..` without touching disk),
/// mirroring Node's `path.resolve` for the cases tools produce.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// JSON Schema for the arguments object (sent to the LLM provider).
    fn schema(&self) -> Value;
    /// Run the tool. Errors are returned as `❌ …` strings, like the JS.
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String;
}

/// Ordered tool registry; lookup resolves legacy aliases via the manifest.
pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        ToolRegistry { tools: Vec::new() }
    }

    /// All tools ported so far.
    pub fn with_builtin_tools() -> Self {
        let mut reg = ToolRegistry::new();
        reg.register(Box::new(file_tools::ReadFile));
        reg.register(Box::new(file_tools::WriteFile));
        reg.register(Box::new(file_tools::ListFiles));
        reg.register(Box::new(datetime::Datetime));
        reg.register(Box::new(todo::TodoWrite));
        reg.register(Box::new(bash::Bash));
        reg.register(Box::new(search::SearchText));
        reg.register(Box::new(patch::Patch));
        reg.register(Box::new(undo::Undo));
        reg.register(Box::new(undo::Redo));
        reg
    }

    pub fn register(&mut self, tool: Box<dyn Tool>) {
        self.tools.push(tool);
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.iter().map(|t| t.name().to_string()).collect()
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.tools.len();
        self.tools.retain(|t| t.name() != name);
        self.tools.len() != before
    }

    /// Register, mengganti tool bernama sama (reload plugin/MCP).
    pub fn replace(&mut self, tool: Box<dyn Tool>) {
        self.remove(tool.name());
        self.tools.push(tool);
    }

    pub fn iter(&self) -> impl Iterator<Item = &dyn Tool> {
        self.tools.iter().map(|t| t.as_ref())
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        let canon = canonical_name(name);
        self.tools
            .iter()
            .find(|t| t.name() == name)
            .or_else(|| self.tools.iter().find(|t| t.name() == canon))
            .map(|t| t.as_ref())
    }

    pub fn execute(&self, ctx: &ToolContext, name: &str, args: &Value) -> String {
        match self.get(name) {
            Some(tool) => tool.execute(ctx, args),
            None => format!("❌ Tool tidak dikenal: {name}"),
        }
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ── Argument helpers (zod-schema equivalents, lenient like the JS funcs) ──

pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(crate) fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub(crate) fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registry_resolves_aliases_and_unknown() {
        let reg = ToolRegistry::with_builtin_tools();
        assert_eq!(reg.names().len(), 10);
        assert!(reg.get("bash").is_some());
        let ctx = ToolContext::with_dirs("/tmp", "/tmp");
        assert!(reg
            .execute(&ctx, "tidak_ada", &json!({}))
            .contains("tidak dikenal"));
    }

    #[test]
    fn workspace_resolution_and_bound() {
        let mut ctx = ToolContext::with_dirs("/tmp/emora", "/tmp/ws");
        assert_eq!(
            ctx.resolve_workspace_path("notes.txt").unwrap(),
            PathBuf::from("/tmp/ws/notes.txt")
        );
        assert_eq!(
            ctx.resolve_workspace_path("workspaces/a/b.txt").unwrap(),
            PathBuf::from("/tmp/ws/a/b.txt")
        );
        assert_eq!(
            ctx.resolve_workspace_path("/etc/hosts").unwrap(),
            PathBuf::from("/etc/hosts")
        );
        ctx.bounded_workspace = Some(PathBuf::from("/tmp/ws"));
        assert!(ctx.resolve_workspace_path("../ws-evil/x").is_err());
        assert!(ctx.resolve_workspace_path("sub/../ok.txt").is_ok());
    }
}
