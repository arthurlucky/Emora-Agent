//! Port `utils/toolsets.js` — grup tool on/off lewat preset, disimpan
//! `.emora/toolset.json` `{groups:[...]}`. Sumber grup: tool_manifest
//! emora-core. Filter diterapkan ke registry builtin saat engine dibangun
//! (padanan core/tools.js applyToolset; tool tak dikenal lolos di JS —
//! di Rust registry hanya berisi builtin, jadi semua dikenal).

use std::fs;
use std::path::{Path, PathBuf};

use crate::tool_manifest::{tools_by_group, PRESET_GROUPS, TOOL_GROUPS};

fn toolset_file(root: &Path) -> PathBuf {
    root.join(".emora/toolset.json")
}

fn all_groups() -> Vec<String> {
    TOOL_GROUPS.iter().map(|(g, _)| g.to_string()).collect()
}

pub fn is_known_group(group: &str) -> bool {
    TOOL_GROUPS.iter().any(|(g, _)| *g == group)
}

/// `getActiveGroups` — file rusak/grup kosong → semua grup.
pub fn get_active_groups(root: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(toolset_file(root)) else {
        return all_groups();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return all_groups();
    };
    let Some(arr) = v.get("groups").and_then(|g| g.as_array()) else {
        return all_groups();
    };
    let clean: Vec<String> = arr
        .iter()
        .filter_map(|g| g.as_str())
        .filter(|g| is_known_group(g))
        .map(str::to_string)
        .collect();
    if clean.is_empty() {
        all_groups()
    } else {
        clean
    }
}

pub fn set_groups(root: &Path, groups: &[String]) -> Result<Vec<String>, String> {
    let mut clean: Vec<String> = Vec::new();
    for g in groups {
        if is_known_group(g) && !clean.contains(g) {
            clean.push(g.clone());
        }
    }
    if clean.is_empty() {
        return Err(format!(
            "Grup kosong/tak dikenal. Pilihan: {}",
            all_groups().join(", ")
        ));
    }
    fs::create_dir_all(root.join(".emora")).map_err(|e| e.to_string())?;
    let body = serde_json::json!({ "groups": clean });
    fs::write(
        toolset_file(root),
        serde_json::to_string_pretty(&body).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    Ok(clean)
}

pub fn apply_preset(root: &Path, preset: &str) -> Result<Vec<String>, String> {
    let groups = PRESET_GROUPS
        .iter()
        .find(|(name, _)| *name == preset)
        .map(|(_, gs)| gs.iter().map(|g| g.to_string()).collect::<Vec<_>>())
        .ok_or_else(|| {
            format!(
                "Preset tidak dikenal: {preset}. Pilihan: {}",
                PRESET_GROUPS
                    .iter()
                    .map(|(n, _)| *n)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    set_groups(root, &groups)
}

/// `statusSummary()` — ✅/🚫 per grup + jumlah tool manifest + preset.
pub fn status_summary(root: &Path) -> String {
    let active = get_active_groups(root);
    let mut lines: Vec<String> = TOOL_GROUPS
        .iter()
        .map(|(g, _)| {
            format!(
                "{} {:<10} ({} tools)",
                if active.iter().any(|a| a == g) {
                    "✅"
                } else {
                    "🚫"
                },
                g,
                tools_by_group(g).len()
            )
        })
        .collect();
    lines.push(format!(
        "\nPreset: {}",
        PRESET_GROUPS
            .iter()
            .map(|(n, _)| *n)
            .collect::<Vec<_>>()
            .join(", ")
    ));
    lines.join("\n")
}

/// Nama tool aktif dari grup aktif (manifest).
pub fn active_tool_names(root: &Path) -> std::collections::HashSet<&'static str> {
    get_active_groups(root)
        .iter()
        .flat_map(|g| tools_by_group(g))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolset_persistence_and_filter() {
        let root = std::env::temp_dir().join(format!("emora-toolset-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert_eq!(get_active_groups(&root).len(), 6);
        let g = apply_preset(&root, "minimal").unwrap();
        assert_eq!(g, vec!["files".to_string()]);
        assert!(active_tool_names(&root).contains("read_file"));
        assert!(!active_tool_names(&root).contains("bash"));
        assert!(apply_preset(&root, "ngawur").is_err());
        assert!(set_groups(&root, &["ngawur".into()]).is_err());
        let s = status_summary(&root);
        assert!(s.contains("✅ files"));
        assert!(s.contains("🚫 terminal"));
        assert!(s.contains("Preset: full, coding, chat, minimal"));
        fs::remove_dir_all(root).ok();
    }
}
