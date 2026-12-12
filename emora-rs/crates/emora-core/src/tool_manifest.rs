//! Port of `core/toolManifest.js` — single source of truth for tool
//! metadata (name, group, essential, network need, parallel safety,
//! legacy aliases). Table generated from the JS manifest; keep in sync
//! until the JS side is retired.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolMeta {
    pub name: &'static str,
    pub group: &'static str,
    pub essential: bool,
    pub needs_network: bool,
    /// false = must run serially (some backends error on ToolMessage order).
    pub parallel_safe: bool,
    pub alias_of: Option<&'static str>,
}

pub const TOOL_MANIFEST: &[ToolMeta] = &[
    ToolMeta {
        name: "read_file",
        group: "files",
        essential: true,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "write_file",
        group: "files",
        essential: true,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "list_files",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "search_text",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "find_folder",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "create_folder",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "delete_folder",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "patch",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "undo",
        group: "files",
        essential: true,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "redo",
        group: "files",
        essential: true,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "zip_compress",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "zip_extract",
        group: "files",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "bash",
        group: "terminal",
        essential: true,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "search_web",
        group: "web",
        essential: false,
        needs_network: true,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "fetch_page",
        group: "web",
        essential: false,
        needs_network: true,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "git_manager",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "verify",
        group: "dev",
        essential: true,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "project_manager",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "proj",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: Some("project_manager"),
    },
    ToolMeta {
        name: "backup_manager",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "skill_factory",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "knowledge_library",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "kl",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: Some("knowledge_library"),
    },
    ToolMeta {
        name: "session_memory",
        group: "dev",
        essential: true,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "mem",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: Some("session_memory"),
    },
    ToolMeta {
        name: "artifact_tool",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "artifact",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: Some("artifact_tool"),
    },
    ToolMeta {
        name: "datetime",
        group: "dev",
        essential: true,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "system_monitor",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "sys",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: Some("system_monitor"),
    },
    ToolMeta {
        name: "change_mode",
        group: "dev",
        essential: true,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "changeMode",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: Some("change_mode"),
    },
    ToolMeta {
        name: "todo_write",
        group: "dev",
        essential: true,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "cost_status",
        group: "dev",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "title_generator",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "title",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: true,
        alias_of: Some("title_generator"),
    },
    ToolMeta {
        name: "group_manager",
        group: "social",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "group",
        group: "social",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: Some("group_manager"),
    },
    ToolMeta {
        name: "emora_hub",
        group: "social",
        essential: false,
        needs_network: true,
        parallel_safe: true,
        alias_of: None,
    },
    ToolMeta {
        name: "swarm_delegate",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "swarm",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: Some("swarm_delegate"),
    },
    ToolMeta {
        name: "subagent",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "invoke_subagent",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "send_message",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "manage_subagents",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "scheduler",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: None,
    },
    ToolMeta {
        name: "scheduler_tool",
        group: "agents",
        essential: false,
        needs_network: false,
        parallel_safe: false,
        alias_of: Some("scheduler"),
    },
];

pub const TOOL_GROUPS: &[(&str, &str)] = &[
    ("files", "Operasi file & arsip"),
    ("terminal", "Shell & perintah sistem"),
    ("web", "Pencarian & fetch web"),
    ("dev", "Development, memori, verifikasi"),
    ("social", "Messaging & community hub"),
    ("agents", "Subagent, swarm, scheduler"),
];

pub const PRESET_GROUPS: &[(&str, &[&str])] = &[
    (
        "full",
        &["files", "terminal", "web", "dev", "social", "agents"],
    ),
    ("coding", &["files", "terminal", "dev", "agents"]),
    ("chat", &["web", "dev"]),
    ("minimal", &["files"]),
];

/// Canonical name (follow alias → primary name). Unknown names pass through.
pub fn canonical_name(name: &str) -> &str {
    match TOOL_MANIFEST.iter().find(|m| m.name == name) {
        Some(m) => m.alias_of.unwrap_or(m.name),
        None => name,
    }
}

/// Essential tools — always included even when another category matches.
pub fn essential_tools() -> Vec<&'static str> {
    TOOL_MANIFEST
        .iter()
        .filter(|m| m.essential && m.alias_of.is_none())
        .map(|m| m.name)
        .collect()
}

/// Group → canonical names (aliases excluded).
pub fn tools_by_group(group: &str) -> Vec<&'static str> {
    TOOL_MANIFEST
        .iter()
        .filter(|m| m.group == group && m.alias_of.is_none())
        .map(|m| m.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_shape() {
        assert_eq!(TOOL_MANIFEST.len(), 47);
        assert_eq!(canonical_name("scheduler_tool"), "scheduler");
        assert_eq!(canonical_name("bash"), "bash");
        assert_eq!(canonical_name("tidak_ada"), "tidak_ada");
        let essential = essential_tools();
        for name in ["bash", "read_file", "todo_write", "verify"] {
            assert!(essential.contains(&name), "{name} harus essential");
        }
        assert!(tools_by_group("web").contains(&"search_web"));
    }
}
