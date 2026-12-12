//! EMORA extensions — Rust port Fase 6: skill registry, plugin
//! manager + hooks + sidecar Node, MCP client/server, knowledge
//! library + validator, obsidian, records vault, artifacts, pattern
//! tracker, auto-skill evaluator, evolver, community hub.
//!
//! Basis path `root_dir` (JS: cwd) untuk skill/, skills/, plugins/,
//! mcp/, library/, .emora/, skill_factory/patterns.json. Artifacts
//! tetap workspace_dir/.emora_artifacts.
//!
//! [`build_registry`] + [`build_hooks`] adalah builder bersama yang
//! dipakai emora-cli runtime DAN emora-tui app (mengganti duplikasi
//! filtered_registry). Toolset filter dihormati: knowledge_library
//! group dev; tool MCP/plugin/obsidian lolos filter seperti JS
//! (tool tak dikenal manifest lolos).

pub mod artifact;
pub mod hub;
pub mod library;
pub mod mcp;
pub mod pattern;
pub mod plugin;
pub mod records;
pub mod skill;
pub mod skill_factory;
pub mod util;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::Value;

use emora_engine::{EngineHooks, PreToolDecision, SlashOutcome};
use emora_tools::{Tool, ToolContext, ToolRegistry};

/// Konteks bersama ekstensi: root, env snapshot, catalog_version
/// (AtomicU64 bersama hooks + tools).
#[derive(Clone)]
pub struct Extensions {
    pub root: PathBuf,
    pub vars: HashMap<String, String>,
    pub catalog_version: Arc<AtomicU64>,
    pub tavily_base: String,
    /// Client MCP aktif {name,type} hasil discovery terakhir.
    pub mcp_active: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

impl Extensions {
    pub fn new(root: PathBuf, vars: HashMap<String, String>) -> Self {
        let tavily_base = vars
            .get("TAVILY_BASE_URL")
            .cloned()
            .or_else(|| std::env::var("TAVILY_BASE_URL").ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://api.tavily.com".to_string());
        Extensions {
            root,
            vars,
            catalog_version: Arc::new(AtomicU64::new(0)),
            tavily_base,
            mcp_active: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    pub fn from_env(root: PathBuf, env: &emora_provider::Env) -> Self {
        Extensions::new(root, env_snapshot_map(env))
    }

    pub fn bump_catalog(&self) {
        self.catalog_version.fetch_add(1, Ordering::SeqCst);
    }

    pub fn knowledge_root(&self) -> library::KnowledgeRoot {
        library::resolve_knowledge_root(&self.root, &self.vars)
    }
}

fn env_snapshot_map(env: &emora_provider::Env) -> HashMap<String, String> {
    // Env provider tidak mengekspos semua pasangan; ambil kunci yang
    // relevan Fase 6 + process env untuk sisanya.
    let mut map: HashMap<String, String> = std::env::vars().collect();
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
            map.insert(key.to_string(), v.to_string());
        }
    }
    map
}

/// Tool dinamis dari entry plugin (sidecar).
pub struct PluginTool {
    pub root: PathBuf,
    pub info: plugin::PluginInfo,
    pub def: plugin::PluginToolDef,
}

impl Tool for PluginTool {
    fn name(&self) -> &str {
        &self.def.name
    }
    fn description(&self) -> &str {
        &self.def.description
    }
    fn schema(&self) -> Value {
        self.def.schema.clone()
    }
    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        match plugin::sidecar_call_tool(&self.root, &self.info, &self.def.name, args) {
            Ok(s) => s,
            Err(e) => format!("❌ Tool plugin \"{}\" error: {e}", self.def.name),
        }
    }
}

/// Registry bersama: builtin terfilter toolset + tool Fase 6 +
/// plugin (trusted saja untuk entry) + MCP discovery.
pub fn build_registry(ext: &Extensions) -> ToolRegistry {
    build_registry_opts(ext, true)
}

pub fn build_registry_opts(ext: &Extensions, discover_mcp: bool) -> ToolRegistry {
    let root = &ext.root;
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
    // Tool Fase 6 (group dev di manifest).
    add!(
        "skill_factory",
        skill_factory::SkillFactoryTool {
            root: root.clone(),
            vars: ext.vars.clone(),
            catalog_version: ext.catalog_version.clone(),
        }
    );
    add!(
        "knowledge_library",
        library::KnowledgeLibraryTool {
            root: root.clone(),
            vars: ext.vars.clone(),
            tavily_base: ext.tavily_base.clone(),
            catalog_version: ext.catalog_version.clone(),
        }
    );
    add!("artifact", artifact::ArtifactTool);
    // read_skill & emora_hub tidak ada di manifest -> lolos filter (JS).
    reg.register(Box::new(skill_factory::ReadSkillTool {
        root: root.clone(),
    }));
    reg.register(Box::new(hub::EmoraHubTool {
        root: root.clone(),
        vars: ext.vars.clone(),
    }));
    // Obsidian: hanya bila vault path ada + eksis; lolos filter.
    if let Some(vault) = ext
        .vars
        .get("OBSIDIAN_VAULT_PATH")
        .cloned()
        .or_else(|| std::env::var("OBSIDIAN_VAULT_PATH").ok())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        reg.register(Box::new(library::ObsidianVaultTool { vault }));
    }
    // Plugin entry tools: hanya trusted + node tersedia + tidak disabled.
    for info in plugin::list_plugins(root)
        .into_iter()
        .filter_map(|r| r.ok())
    {
        if !info.caps.has_entry || info.disabled {
            continue;
        }
        if !info.trusted {
            eprintln!(
                "  ℹ Plugin \"{}\" punya entry JS tapi belum trusted — tool tidak didaftarkan. Trust: emora plugin trust-hooks {}",
                info.id, info.id
            );
            continue;
        }
        if !plugin::node_available() {
            eprintln!(
                "  ℹ Plugin \"{}\": node tidak ditemukan — tool entry tidak didaftarkan.",
                info.id
            );
            continue;
        }
        match plugin::sidecar_list_tools(root, &info) {
            Ok(defs) => {
                for def in defs {
                    if plugin::is_enabled(root, &def.name) {
                        reg.replace(Box::new(PluginTool {
                            root: root.clone(),
                            info: info.clone(),
                            def,
                        }));
                    }
                }
            }
            Err(e) => eprintln!("  ✗ Plugin \"{}\" sidecar gagal: {e}", info.id),
        }
    }
    // MCP discovery sekuensial.
    if discover_mcp {
        let (tools, active_clients) = mcp::discover_tools(root, &ext.vars, true);
        *ext.mcp_active.lock().unwrap() = active_clients;
        for tool in tools {
            reg.replace(Box::new(tool));
        }
    }
    reg
}

/// Registry tanpa discovery MCP (untuk mcp serve: tanpa tool MCP).
pub fn build_registry_no_mcp(ext: &Extensions) -> ToolRegistry {
    build_registry_opts(ext, false)
}

pub struct ExtensionHooks {
    pub ext: Extensions,
    pub hook_runner: plugin::HookRunner,
    pub llm: Option<Arc<dyn emora_engine::ChatLlm>>,
}

pub fn build_hooks(ext: &Extensions) -> Arc<dyn EngineHooks> {
    Arc::new(ExtensionHooks {
        hook_runner: plugin::HookRunner::new(ext.root.clone()),
        ext: ext.clone(),
        llm: None,
    })
}

pub fn build_hooks_with_llm(
    ext: &Extensions,
    llm: Arc<dyn emora_engine::ChatLlm>,
) -> Arc<dyn EngineHooks> {
    Arc::new(ExtensionHooks {
        hook_runner: plugin::HookRunner::new(ext.root.clone()),
        ext: ext.clone(),
        llm: Some(llm),
    })
}

impl EngineHooks for ExtensionHooks {
    fn catalog_version(&self) -> u64 {
        self.ext.catalog_version.load(Ordering::SeqCst)
    }

    fn skill_catalog(&self) -> String {
        skill::build_catalog(&self.ext.root)
    }

    fn library_summary(&self) -> String {
        let lib = self.ext.knowledge_root();
        library::library_summary(&lib)
    }

    fn hook_context_for_turn(&self, session_id: &str, prompt: &str) -> Option<String> {
        self.hook_runner.context_for_turn(session_id, prompt)
    }

    fn resolve_slash_invocation(&self, input: &str) -> Option<SlashOutcome> {
        let trimmed = input.trim();
        let rest = trimmed.strip_prefix('/')?;
        if rest.is_empty() {
            return None;
        }
        let mut parts = rest.splitn(2, char::is_whitespace);
        let name = parts.next()?;
        let args = parts.next().unwrap_or("").trim();
        let candidates = skill::resolve_candidates(&self.ext.root, name);
        match candidates.len() {
            0 => None,
            1 => {
                let entry = &candidates[0];
                match skill::build_directive(entry, args) {
                    Ok(directive) => Some(SlashOutcome::Directive {
                        name: entry.slash_name.clone(),
                        directive,
                    }),
                    Err(_) => None,
                }
            }
            _ => Some(SlashOutcome::Ambiguous(skill::format_ambiguity(
                name,
                &candidates,
            ))),
        }
    }

    fn pre_tool_use(
        &self,
        session_id: &str,
        tool_name: &str,
        tool_input: &Value,
    ) -> PreToolDecision {
        match self
            .hook_runner
            .pre_tool_use(session_id, tool_name, tool_input)
        {
            Ok(()) => PreToolDecision::Allowed,
            Err(reason) => PreToolDecision::Blocked(reason),
        }
    }

    fn post_tool_use(
        &self,
        session_id: &str,
        tool_name: &str,
        tool_input: &Value,
        tool_response: &str,
    ) -> Option<String> {
        self.hook_runner
            .post_tool_use(session_id, tool_name, tool_input, tool_response)
    }

    fn record_tool_sequence(&self, session_id: &str, tool_names: &[String]) {
        // Tulis di thread terpisah agar tidak memblokir lama; antre
        // internal pattern tracker menjaga konsistensi file.
        let root = self.ext.root.clone();
        let session = session_id.to_string();
        let sequence = tool_names.to_vec();
        std::thread::spawn(move || {
            pattern::record_tool_sequence(&root, &session, &sequence);
        });
    }

    fn evaluate_and_extract_skill(
        &self,
        _session_id: &str,
        input: &str,
        response: &str,
        used_tools: &[String],
    ) {
        if !pattern::evaluator_guard(input, used_tools) {
            return;
        }
        let Some(llm) = self
            .llm
            .clone()
            .or_else(|| records::llm_from_vars(&self.ext.vars).ok())
        else {
            return;
        };
        let root = self.ext.root.clone();
        let input = input.to_string();
        let response = response.to_string();
        let used = used_tools.to_vec();
        let version = self.ext.catalog_version.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(_) => return,
            };
            rt.block_on(async move {
                let llm2 = llm.clone();
                pattern::evaluate_and_extract(
                    &root,
                    &input,
                    &response,
                    &used,
                    &version,
                    move |system, user| {
                        let llm3 = llm2.clone();
                        async move { records::invoke_llm_text(&llm3, &system, &user).await }
                    },
                )
                .await;
            });
        });
    }
}

/// Definisi tool untuk provider dari registry.
pub fn tool_definitions(registry: &ToolRegistry) -> Vec<emora_provider::ToolDefinition> {
    registry
        .iter()
        .map(|t| emora_provider::ToolDefinition::new(t.name(), t.description(), t.schema()))
        .collect()
}

pub fn root_from_arg(root: &Path) -> PathBuf {
    root.to_path_buf()
}
