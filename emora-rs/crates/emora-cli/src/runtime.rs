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

    pub fn extensions(&self, env: &Env) -> emora_extensions::Extensions {
        let mut vars: HashMap<String, String> = std::env::vars().collect();
        let cfg = self.config();
        for key in cfg.keys() {
            if let Some(v) = cfg.get_raw(&key) {
                vars.insert(key, v);
            }
        }
        // Env snapshot menang (termasuk extra/profile).
        for key in [
            "KL_VAULT",
            "KL_VAULT_PATH",
            "OBSIDIAN_VAULT_PATH",
            "OBSIDIAN_MODE",
            "OBSIDIAN_API_KEY",
            "TAVILY_API_KEY",
            "TAVILY_BASE_URL",
            "EMORA_HUB",
            "EMORA_HUB_API_KEY",
            "EMORA_RECORDS_KEY",
            "MODEL_PROVIDER",
            "MODEL_NAME",
            "MODEL_URL",
        ] {
            if let Some(v) = env.get(key) {
                vars.insert(key.to_string(), v.to_string());
            }
        }
        emora_extensions::Extensions::new(self.root.clone(), vars)
    }

    pub fn tool_registry(&self) -> ToolRegistry {
        let env = self.env_snapshot(&[]);
        emora_extensions::build_registry(&self.extensions(&env))
    }

    pub fn tool_definitions(registry: &ToolRegistry) -> Vec<ToolDefinition> {
        registry
            .names()
            .into_iter()
            .filter_map(|name| registry.get(&name))
            .map(|t| ToolDefinition::new(t.name(), t.description(), t.schema()))
            .collect()
    }

    /// Bangun engine siap chat: create_llm + tools + failover dari env.
    /// Error provider diteruskan apa adanya (pesan JS-ish dari Fase 3).
    pub fn build_engine(&self, env: &Env, session_id: &str) -> Result<ChatEngine, String> {
        let ext = self.extensions(env);
        let registry = Arc::new(emora_extensions::build_registry(&ext));
        let definitions = Self::tool_definitions(&registry);
        let llm = create_llm(env, definitions.clone(), None, &CreateOptions::default())
            .map_err(|e| e.message)?;
        let mut cfg = ChatConfig::from_env(self.root.clone(), env);
        cfg.memory_dir = self.memory_dir(env);
        let mut tool_ctx = ToolContext::new(self.root.clone());
        tool_ctx.session_id = session_id.to_string();
        let llm_arc: Arc<dyn emora_engine::ChatLlm> = Arc::new(llm);
        let engine = ChatEngine::new(cfg, llm_arc.clone(), registry, tool_ctx)
            .with_hooks(emora_extensions::build_hooks_with_llm(&ext, llm_arc))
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

/// Registry bersama Fase 6 (builtin terfilter + ekstensi).
/// Nama lama dipertahankan untuk pemanggil/test Fase 5.
pub fn filtered_registry(root: &Path) -> ToolRegistry {
    let ctx = AppContext::new(root.to_path_buf());
    ctx.tool_registry()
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
