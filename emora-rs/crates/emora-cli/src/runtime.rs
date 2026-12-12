//! Runtime bersama perintah CLI: root EMORA, config, snapshot env,
//! pembangunan ChatEngine (provider + tools + failover), prompt approval
//! stdin, dan trust-folder check padanan bin/emora.js.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use emora_core::Config;
use emora_engine::{failover_llms_from_env, Approval, ChatConfig, ChatEngine, ChatEvent, Mode};
use emora_provider::{create_llm, CreateOptions, Env, ToolDefinition};
use emora_tools::{ToolContext, ToolRegistry};

#[derive(Debug, Clone)]
pub struct AppContext {
    pub root: PathBuf,
}

impl AppContext {
    pub fn new(root: PathBuf) -> Self {
        AppContext { root }
    }

    pub fn config(&self) -> Config {
        Config::load(&self.root)
    }

    /// Snapshot env efektif: nilai config.yml/.env di bawah, process env
    /// menang (padanan JS: core/config.js memuat config ke process.env,
    /// env asli tidak ditimpa). `extra` menang atas semuanya (profile
    /// yang baru dipilih, hasil wizard).
    pub fn env_snapshot(&self, extra: &[(String, String)]) -> Env {
        let cfg = self.config();
        let mut vars: HashMap<String, String> = HashMap::new();
        for key in cfg.keys() {
            if let Some(v) = cfg.get_raw(&key) {
                vars.insert(key, v);
            }
        }
        for (k, v) in std::env::vars() {
            vars.insert(k, v);
        }
        for (k, v) in extra {
            vars.insert(k.clone(), v.clone());
        }
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        Env::from_pairs(pairs)
    }

    pub fn memory_dir(&self, env: &Env) -> PathBuf {
        env.get("EMORA_MEMORY_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.root.join("memory"))
    }

    pub fn tool_registry(&self) -> ToolRegistry {
        filtered_registry(&self.root)
    }

    pub fn tool_definitions(registry: &ToolRegistry) -> Vec<ToolDefinition> {
        registry
            .names()
            .into_iter()
            .filter_map(|name| registry.get(name))
            .map(|t| ToolDefinition::new(t.name(), t.description(), t.schema()))
            .collect()
    }

    /// Bangun engine siap chat: create_llm + tools + failover dari env.
    /// Error provider diteruskan apa adanya (pesan JS-ish dari Fase 3).
    pub fn build_engine(&self, env: &Env, session_id: &str) -> Result<ChatEngine, String> {
        let registry = Arc::new(self.tool_registry());
        let definitions = Self::tool_definitions(&registry);
        let llm = create_llm(env, definitions.clone(), None, &CreateOptions::default())
            .map_err(|e| e.message)?;
        let mut cfg = ChatConfig::from_env(self.root.clone(), env);
        cfg.memory_dir = self.memory_dir(env);
        let mut tool_ctx = ToolContext::new(self.root.clone());
        tool_ctx.session_id = session_id.to_string();
        let engine = ChatEngine::new(cfg, Arc::new(llm), registry, tool_ctx)
            .with_failover(failover_llms_from_env(env, definitions));
        Ok(engine)
    }

    pub fn provider_model(&self, env: &Env) -> (String, String) {
        (
            emora_provider::detect_provider(env),
            env.get("MODEL_NAME").unwrap_or("default").to_string(),
        )
    }
}

/// Tulis pasangan config ke config.yml (setConfig JS). Secret tidak
/// pernah dicetak di sini.
pub fn apply_config_pairs(root: &Path, pairs: &[(String, String)]) -> Result<(), String> {
    let mut cfg = Config::load(root);
    for (k, v) in pairs {
        cfg.set(root, k, v).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Event tool untuk REPL/run: cetak ringkas ke stderr supaya stdout
/// bersih untuk jawaban.
pub fn print_event(event: ChatEvent) {
    match event {
        ChatEvent::SkillRead { name } => eprintln!("  📖 skill: {name}"),
        ChatEvent::ToolUse { name, .. } => eprintln!("  🔧 {name}…"),
        ChatEvent::ToolResult { name, duration_ms } => {
            eprintln!("  ✓ {name} ({duration_ms}ms)")
        }
    }
}

/// Approval via stdin: y = sekali, a = selalu turn ini, selain itu tolak.
pub fn stdin_approval(name: &str, args: &serde_json::Value, _mode: Mode) -> Approval {
    let args_str = args.to_string();
    let preview: String = args_str.chars().take(160).collect();
    eprint!("  ⚠ Tool \"{name}\" butuh izin. Args: {preview}\n  Izinkan? [y=sekali/a=selalu turn ini/N=tolak] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return Approval::Denied;
    }
    match line.trim().to_lowercase().as_str() {
        "y" | "ya" | "yes" => Approval::Approved,
        "a" | "always" | "selalu" => Approval::AlwaysThisTurn,
        _ => Approval::Denied,
    }
}

// ── Trust folder (bin/emora.js) ─────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDecision {
    /// cwd == root EMORA: tidak perlu trust.
    SameAsRoot,
    /// Sudah ada di ~/.emora_trusted_workspaces.
    Trusted,
    /// Belum dipercaya: harus tanya user.
    Ask,
}

pub fn trust_decision(cwd: &Path, root: &Path, trusted: &[PathBuf]) -> TrustDecision {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    if canon(cwd) == canon(root) {
        return TrustDecision::SameAsRoot;
    }
    if trusted.iter().any(|t| canon(t) == canon(cwd)) {
        return TrustDecision::Trusted;
    }
    TrustDecision::Ask
}

pub fn trusted_workspaces_file() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".emora_trusted_workspaces")
}

pub fn load_trusted_workspaces() -> Vec<PathBuf> {
    std::fs::read_to_string(trusted_workspaces_file())
        .map(|raw| {
            raw.lines()
                .filter(|l| !l.trim().is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

pub fn remember_trusted_workspace(cwd: &Path) {
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trusted_workspaces_file())
    {
        let _ = writeln!(f, "{}", cwd.display());
    }
}

/// Registry builtin terfilter grup toolset aktif.
pub fn filtered_registry(root: &Path) -> ToolRegistry {
    let active = emora_core::toolset::active_tool_names(root);
    let mut reg = ToolRegistry::new();
    macro_rules! add {
        ($name:literal, $tool:expr) => {
            if active.contains($name) {
                reg.register(Box::new($tool));
            }
        };
    }
    add!("read_file", emora_tools::file_tools::ReadFile);
    add!("write_file", emora_tools::file_tools::WriteFile);
    add!("list_files", emora_tools::file_tools::ListFiles);
    add!("datetime", emora_tools::datetime::Datetime);
    add!("todo_write", emora_tools::todo::TodoWrite);
    add!("bash", emora_tools::bash::Bash);
    add!("search_text", emora_tools::search::SearchText);
    add!("patch", emora_tools::patch::Patch);
    add!("undo", emora_tools::undo::Undo);
    add!("redo", emora_tools::undo::Redo);
    reg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_decision_logic() {
        let root = PathBuf::from("/tmp/emora-root-xyz");
        assert_eq!(trust_decision(&root, &root, &[]), TrustDecision::SameAsRoot);
        let cwd = PathBuf::from("/tmp/proyek-abc");
        assert_eq!(trust_decision(&cwd, &root, &[]), TrustDecision::Ask);
        assert_eq!(
            trust_decision(&cwd, &root, std::slice::from_ref(&cwd)),
            TrustDecision::Trusted
        );
    }

    #[test]
    fn env_snapshot_config_under_process_and_extra() {
        let dir = std::env::temp_dir().join(format!("emora-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.yml"),
            "MODEL_PROVIDER: openrouter\nMODEL_NAME: dari-config\n",
        )
        .unwrap();
        let ctx = AppContext::new(dir.clone());
        let env = ctx.env_snapshot(&[]);
        assert_eq!(env.get("MODEL_PROVIDER"), Some("openrouter"));
        let env = ctx.env_snapshot(&[("MODEL_NAME".into(), "dari-extra".into())]);
        assert_eq!(env.get("MODEL_NAME"), Some("dari-extra"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn tool_definitions_cover_registry() {
        let reg = ToolRegistry::with_builtin_tools();
        let defs = AppContext::tool_definitions(&reg);
        assert_eq!(defs.len(), 10);
        assert!(defs.iter().any(|d| d.name == "bash"));
    }
}
