//! Skill registry — port `core/skillRegistry.js`.
//!
//! Divergensi/perbaikan dari JS:
//! - Basis path `root_dir` (JS: cwd) untuk skill/, skills/, plugins/.
//! - `<root>/skills/` juga discan sebagai builtin (JS /learn menulis ke
//!   folder yang tidak discan); dedup nama, `skill/` menang.
//! - Plugin yang di-disable seluruhnya (`__plugin__:<id>` di
//!   plugins_state.json) tidak menyumbang skill/command.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use emora_engine::wrap_untrusted_content;

use crate::plugin;
use crate::util::home_dir;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillKind {
    Skill,
    Command,
}

#[derive(Debug, Clone)]
pub struct SkillEntry {
    pub id: String,
    pub namespace: Option<String>,
    pub name: String,
    pub slash_name: String,
    pub kind: SkillKind,
    /// "builtin" | "global" | "plugin:<id>"
    pub source: String,
    pub plugin_id: Option<String>,
    pub plugin_dir: Option<PathBuf>,
    pub description: Option<String>,
    pub categories: Vec<String>,
    pub version: Option<String>,
    pub md_path: PathBuf,
    pub format_toml: bool,
    /// Folder skill (untuk toggle/meta), bila ada.
    pub dir: Option<PathBuf>,
}

pub fn sanitize_segment(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in raw.trim().trim_start_matches('/').to_lowercase().chars() {
        if c.is_whitespace() {
            if !last_dash {
                out.push('-');
                last_dash = true;
            }
        } else if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
            last_dash = false;
        }
    }
    out
}

pub fn parse_invocation(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return (None, String::new());
    }
    match trimmed.find(':') {
        None => (None, sanitize_segment(trimmed)),
        Some(i) => (
            Some(sanitize_segment(&trimmed[..i])),
            sanitize_segment(&trimmed[i + 1..]),
        ),
    }
}

/// Frontmatter flat persis JS: `key: value` per baris, quote di-strip
/// dari kedua ujung (regex JS `/^["']|["']$/g`).
pub fn parse_frontmatter(content: &str) -> (HashMap<String, String>, String) {
    let mut meta = HashMap::new();
    let Some(rest) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return (meta, content.to_string());
    };
    // Cari penutup \n---(\n|$)
    let mut search_from = 0usize;
    let close = loop {
        match rest[search_from..].find("\n---") {
            Some(rel) => {
                let idx = search_from + rel;
                let after = &rest[idx + 4..];
                if after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n") {
                    break Some((idx, after));
                }
                search_from = idx + 4;
            }
            None => break None,
        }
    };
    let Some((idx, after)) = close else {
        return (meta, content.to_string());
    };
    let fm = &rest[..idx];
    for line in fm.lines() {
        if let Some(colon) = line.find(':') {
            let key = line[..colon].trim();
            if !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                let mut val = line[colon + 1..].trim().to_string();
                if val.starts_with('"') || val.starts_with('\'') {
                    val.remove(0);
                }
                if val.ends_with('"') || val.ends_with('\'') {
                    val.pop();
                }
                meta.insert(key.to_string(), val);
            }
        }
    }
    let body = after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))
        .unwrap_or(after);
    (meta, body.to_string())
}

fn find_skill_file(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().to_lowercase() == "skill.md" && e.path().is_file() {
            return Some(e.path());
        }
    }
    None
}

fn meta_json(dir: &Path) -> (Option<String>, Vec<String>, Option<String>) {
    let Some(v) = crate::util::read_json(&dir.join("meta.json")) else {
        return (None, Vec::new(), None);
    };
    let desc = v
        .get("description")
        .and_then(|d| d.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cats = v
        .get("categories")
        .and_then(|c| c.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let version = v
        .get("version")
        .and_then(|d| d.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (desc, cats, version)
}

fn split_categories(s: &str) -> Vec<String> {
    s.split(',')
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect()
}

fn scan_builtin_dir(base: &Path, seen: &mut HashSet<String>, out: &mut Vec<SkillEntry>) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let folder = dir.file_name().unwrap().to_string_lossy().to_string();
        if folder.ends_with(".disabled") {
            continue;
        }
        let name = sanitize_segment(&folder);
        if seen.contains(&name) {
            continue;
        }
        let Some(md_path) = find_skill_file(&dir) else {
            continue;
        };
        seen.insert(name.clone());
        let (mut description, mut categories, mut version) = meta_json(&dir);
        if let Ok(raw) = fs::read_to_string(&md_path) {
            let (meta, _) = parse_frontmatter(&raw);
            if let Some(d) = meta.get("description").filter(|s| !s.is_empty()) {
                description = Some(d.clone());
            }
            if let Some(c) = meta.get("categories") {
                categories = split_categories(c);
            }
            if let Some(v) = meta.get("version").filter(|s| !s.is_empty()) {
                version = Some(v.clone());
            }
        }
        out.push(SkillEntry {
            id: folder,
            namespace: None,
            slash_name: name.clone(),
            name,
            kind: SkillKind::Skill,
            source: "builtin".into(),
            plugin_id: None,
            plugin_dir: None,
            description,
            categories,
            version,
            md_path,
            format_toml: false,
            dir: Some(dir),
        });
    }
}

pub fn global_skill_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    vec![
        home.join(".emora/skills"),
        home.join(".agents/skills"),
        home.join(".gemini/skills"),
        home.join(".gemini/antigravity-cli/builtin/skills"),
    ]
}

fn scan_global(out: &mut Vec<SkillEntry>) {
    let mut visited: HashSet<PathBuf> = HashSet::new();
    for base in global_skill_dirs() {
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for dir in dirs {
            let folder = dir.file_name().unwrap().to_string_lossy().to_string();
            if folder.ends_with(".disabled") || !visited.insert(dir.clone()) {
                continue;
            }
            let Some(md_path) = find_skill_file(&dir) else {
                continue;
            };
            let (mut description, mut categories, mut version) = (None, Vec::new(), None);
            if let Ok(raw) = fs::read_to_string(&md_path) {
                let (meta, _) = parse_frontmatter(&raw);
                description = meta.get("description").filter(|s| !s.is_empty()).cloned();
                if let Some(c) = meta.get("categories") {
                    categories = split_categories(c);
                }
                version = meta.get("version").filter(|s| !s.is_empty()).cloned();
            }
            let name = sanitize_segment(&folder);
            out.push(SkillEntry {
                slash_name: format!("global:{name}"),
                id: folder.clone(),
                namespace: Some("global".into()),
                name,
                kind: SkillKind::Skill,
                source: "global".into(),
                plugin_id: Some("global".into()),
                plugin_dir: None,
                description: Some(
                    description.unwrap_or_else(|| format!("Global skill ({folder})")),
                ),
                categories,
                version,
                md_path,
                format_toml: false,
                dir: Some(dir),
            });
        }
    }
}

pub fn parse_toml_command(content: &str) -> (Option<String>, String) {
    let get = |key: &str| -> Option<String> {
        for line in content.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix(key) {
                let rest = rest.trim_start();
                if let Some(rest) = rest.strip_prefix('=') {
                    let rest = rest.trim();
                    if let Some(inner) = rest.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
                        return Some(
                            inner
                                .replace("\\n", "\n")
                                .replace("\\\"", "\"")
                                .replace("\\\\", "\\"),
                        );
                    }
                }
            }
        }
        None
    };
    let desc = get("description");
    let body = get("prompt").unwrap_or_else(|| content.to_string());
    (desc, body)
}

fn scan_plugins(root: &Path, out: &mut Vec<SkillEntry>) {
    let plugins_dir = root.join("plugins");
    let Ok(entries) = fs::read_dir(&plugins_dir) else {
        return;
    };
    let mut plugin_dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.path())
        .collect();
    plugin_dirs.sort();
    for plugin_root in plugin_dirs {
        let folder = plugin_root
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let plugin_id = sanitize_segment(&folder);
        if plugin::is_plugin_disabled(root, &folder) {
            continue;
        }
        // skills/ nested + flat
        let skills_dir = plugin_root.join("skills");
        if let Ok(skill_entries) = fs::read_dir(&skills_dir) {
            let mut paths: Vec<PathBuf> = skill_entries.flatten().map(|e| e.path()).collect();
            paths.sort();
            for path in paths {
                let (dir, md_path, raw_id) = if path.is_dir() {
                    match find_skill_file(&path) {
                        Some(md) => (
                            Some(path.clone()),
                            md,
                            path.file_name().unwrap().to_string_lossy().to_string(),
                        ),
                        None => continue,
                    }
                } else if path.is_file()
                    && path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .to_lowercase()
                        .ends_with(".md")
                {
                    let fname = path.file_name().unwrap().to_string_lossy().to_string();
                    (None, path.clone(), fname[..fname.len() - 3].to_string())
                } else {
                    continue;
                };
                let (mut description, mut categories) = match &dir {
                    Some(d) => {
                        let (desc, cats, _) = meta_json(d);
                        (desc, cats)
                    }
                    None => (None, Vec::new()),
                };
                if description.is_none() || categories.is_empty() {
                    if let Ok(raw) = fs::read_to_string(&md_path) {
                        let (meta, body) = parse_frontmatter(&raw);
                        if description.is_none() {
                            description = meta
                                .get("description")
                                .filter(|s| !s.is_empty())
                                .cloned()
                                .or_else(|| {
                                    body.lines()
                                        .find(|l| !l.trim().is_empty())
                                        .map(|l| {
                                            l.trim().trim_start_matches('#').trim().to_string()
                                        })
                                        .filter(|s| !s.is_empty())
                                });
                        }
                        if categories.is_empty() {
                            if let Some(c) = meta.get("categories") {
                                categories = split_categories(c);
                            }
                        }
                    }
                }
                let name = sanitize_segment(&raw_id);
                out.push(SkillEntry {
                    slash_name: format!("{plugin_id}:{name}"),
                    id: raw_id,
                    namespace: Some(plugin_id.clone()),
                    name,
                    kind: SkillKind::Skill,
                    source: format!("plugin:{plugin_id}"),
                    plugin_id: Some(plugin_id.clone()),
                    plugin_dir: Some(plugin_root.clone()),
                    description,
                    categories,
                    version: None,
                    md_path,
                    format_toml: false,
                    dir,
                });
            }
        }
        // commands/ .md/.toml
        let commands_dir = plugin_root.join("commands");
        if let Ok(cmd_entries) = fs::read_dir(&commands_dir) {
            let mut paths: Vec<PathBuf> = cmd_entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            paths.sort();
            for path in paths {
                let fname = path.file_name().unwrap().to_string_lossy().to_string();
                let lower = fname.to_lowercase();
                let is_md = lower.ends_with(".md");
                let is_toml = lower.ends_with(".toml");
                if !is_md && !is_toml {
                    continue;
                }
                let raw_name = fname[..fname.rfind('.').unwrap()].to_string();
                let description = fs::read_to_string(&path).ok().and_then(|raw| {
                    if is_toml {
                        parse_toml_command(&raw).0
                    } else {
                        parse_frontmatter(&raw)
                            .0
                            .get("description")
                            .filter(|s| !s.is_empty())
                            .cloned()
                    }
                });
                let name = sanitize_segment(&raw_name);
                out.push(SkillEntry {
                    slash_name: format!("{plugin_id}:{name}"),
                    id: raw_name,
                    namespace: Some(plugin_id.clone()),
                    name,
                    kind: SkillKind::Command,
                    source: format!("plugin:{plugin_id}"),
                    plugin_id: Some(plugin_id.clone()),
                    plugin_dir: Some(plugin_root.clone()),
                    description,
                    categories: Vec::new(),
                    version: None,
                    md_path: path,
                    format_toml: is_toml,
                    dir: None,
                });
            }
        }
    }
}

/// Daftar lengkap skill+command (builtin skill/ + skills/, global, plugin).
pub fn list_all(root: &Path) -> Vec<SkillEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    scan_builtin_dir(&root.join("skill"), &mut seen, &mut out);
    scan_builtin_dir(&root.join("skills"), &mut seen, &mut out);
    scan_global(&mut out);
    scan_plugins(root, &mut out);
    out
}

pub fn catalog_line(entry: &SkillEntry) -> String {
    let tag = if entry.kind == SkillKind::Command {
        "command"
    } else {
        "skill"
    };
    let desc = entry.description.as_deref().unwrap_or("(tanpa deskripsi)");
    let cat = if entry.categories.is_empty() {
        String::new()
    } else {
        format!(" {{{}}}", entry.categories.join(","))
    };
    format!("- /{} [{tag}{cat}]: {desc}", entry.slash_name)
}

/// Katalog system prompt: hanya entry ber-description truthy.
pub fn build_catalog(root: &Path) -> String {
    let lines: Vec<String> = list_all(root)
        .iter()
        .filter(|e| {
            e.description
                .as_deref()
                .map(|d| !d.is_empty())
                .unwrap_or(false)
        })
        .map(catalog_line)
        .collect();
    if lines.is_empty() {
        "(Belum ada skill tersimpan.)".to_string()
    } else {
        lines.join("\n")
    }
}

fn dedupe_same_plugin(matches: Vec<SkillEntry>) -> Vec<SkillEntry> {
    let mut order: Vec<String> = Vec::new();
    let mut by_key: HashMap<String, SkillEntry> = HashMap::new();
    for m in matches {
        let key = match &m.plugin_id {
            Some(pid) => format!("{pid}:{}", m.name),
            None => format!("builtin:{}", m.name),
        };
        let prio = |e: &SkillEntry| if e.kind == SkillKind::Command { 2 } else { 1 };
        match by_key.get(&key) {
            None => {
                order.push(key.clone());
                by_key.insert(key, m);
            }
            Some(existing) if prio(&m) > prio(existing) => {
                by_key.insert(key, m);
            }
            _ => {}
        }
    }
    order
        .into_iter()
        .filter_map(|k| by_key.remove(&k))
        .collect()
}

pub fn resolve_candidates(root: &Path, raw_name: &str) -> Vec<SkillEntry> {
    let (namespace, name) = parse_invocation(raw_name);
    if name.is_empty() {
        return Vec::new();
    }
    let all = list_all(root);
    let matches: Vec<SkillEntry> = match &namespace {
        Some(ns) => all
            .into_iter()
            .filter(|s| s.plugin_id.as_deref() == Some(ns.as_str()) && s.name == name)
            .collect(),
        None => {
            if let Some(hit) = all
                .iter()
                .find(|s| s.source == "builtin" && s.name == name)
                .cloned()
            {
                vec![hit]
            } else {
                all.into_iter()
                    .filter(|s| s.plugin_id.is_some() && s.name == name)
                    .collect()
            }
        }
    };
    dedupe_same_plugin(matches)
}

pub fn resolve(root: &Path, raw_name: &str) -> Option<SkillEntry> {
    let c = resolve_candidates(root, raw_name);
    if c.len() == 1 {
        c.into_iter().next()
    } else {
        None
    }
}

pub fn read_content(entry: &SkillEntry, args: &str) -> Result<(String, bool), String> {
    let raw = fs::read_to_string(&entry.md_path).map_err(|e| e.to_string())?;
    let mut body = if entry.format_toml {
        parse_toml_command(&raw).1
    } else if entry.kind == SkillKind::Command {
        parse_frontmatter(&raw).1
    } else {
        raw
    };
    if let Some(dir) = &entry.plugin_dir {
        let dir_s = dir.to_string_lossy().to_string();
        body = body
            .replace("${CLAUDE_PLUGIN_ROOT}", &dir_s)
            .replace("${PLUGIN_ROOT}", &dir_s);
    }
    let has_placeholder = entry.kind == SkillKind::Command && body.contains("$ARGUMENTS");
    let substituted = if has_placeholder {
        body.replace("$ARGUMENTS", args)
    } else {
        body
    };
    Ok((substituted, has_placeholder))
}

pub fn build_directive(entry: &SkillEntry, args: &str) -> Result<String, String> {
    let (raw_content, had_placeholder) = read_content(entry, args)?;
    let kind_label = if entry.kind == SkillKind::Command {
        "Command"
    } else {
        "Skill"
    };
    let args_line = if !args.is_empty() && !had_placeholder {
        format!("\n\n[ARGUMEN TAMBAHAN DARI USER]\n{args}")
    } else {
        String::new()
    };
    let content = if entry.source == "builtin" {
        raw_content
    } else {
        wrap_untrusted_content(
            &raw_content,
            entry.plugin_id.as_deref().unwrap_or(&entry.source),
            if entry.kind == SkillKind::Command {
                "command"
            } else {
                "skill"
            },
        )
    };
    Ok(format!(
        "[MANUAL {} INVOCATION — user mengetik \"/{}\" secara langsung]\nUser secara eksplisit meminta {} \"{}\" (sumber: {}) dijalankan SEKARANG. Ikuti instruksi di bawah ini persis, JANGAN bertanya dulu apakah boleh menjalankannya — user sudah memilihnya secara manual:\n\n{}{}",
        kind_label.to_uppercase(),
        entry.slash_name,
        kind_label.to_lowercase(),
        entry.id,
        entry.source,
        content,
        args_line
    ))
}

pub fn format_ambiguity(raw_name: &str, candidates: &[SkillEntry]) -> String {
    let options = candidates
        .iter()
        .map(|c| format!("/{}", c.slash_name))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "⚠️ \"/{}\" ada di lebih dari satu plugin. Sebutkan salah satu: {options}",
        sanitize_segment(raw_name)
    )
}

/// Toggle builtin: rename folder <-> folder.disabled. Mengembalikan
/// status baru (true = aktif). Mencari di skill/ lalu skills/.
pub fn toggle_builtin(root: &Path, name: &str) -> Result<bool, String> {
    let safe = crate::util::safe_segment(name)?;
    for base in [root.join("skill"), root.join("skills")] {
        let active = base.join(&safe);
        let disabled = base.join(format!("{safe}.disabled"));
        if active.is_dir() {
            fs::rename(&active, &disabled).map_err(|e| e.to_string())?;
            return Ok(false);
        }
        if disabled.is_dir() {
            fs::rename(&disabled, &active).map_err(|e| e.to_string())?;
            return Ok(true);
        }
    }
    Err(format!("Skill builtin \"{safe}\" tidak ditemukan."))
}

/// Daftar builtin termasuk yang disabled (untuk /skills on/off).
pub fn list_builtin_with_state(root: &Path) -> Vec<(String, bool, Option<String>)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for base in [root.join("skill"), root.join("skills")] {
        if let Ok(entries) = fs::read_dir(&base) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.path())
                .collect();
            dirs.sort();
            for dir in dirs {
                let folder = dir.file_name().unwrap().to_string_lossy().to_string();
                let (name, enabled) = match folder.strip_suffix(".disabled") {
                    Some(n) => (n.to_string(), false),
                    None => (folder, true),
                };
                if find_skill_file(&dir).is_none() || !seen.insert(name.clone()) {
                    continue;
                }
                let (desc, _, _) = meta_json(&dir);
                out.push((name, enabled, desc));
            }
        }
    }
    out
}

/// Audit sederhana: skill tanpa deskripsi / meta rusak / folder kosong.
pub fn audit(root: &Path) -> Vec<String> {
    let mut issues = Vec::new();
    for e in list_all(root) {
        if e.description
            .as_deref()
            .map(|d| d.is_empty())
            .unwrap_or(true)
        {
            issues.push(format!(
                "/{} ({}): tidak punya deskripsi — tidak masuk katalog",
                e.slash_name, e.source
            ));
        }
        if let Some(dir) = &e.dir {
            let meta = dir.join("meta.json");
            if meta.exists() && crate::util::read_json(&meta).is_none() {
                issues.push(format!("/{}: meta.json rusak (invalid JSON)", e.slash_name));
            }
        }
    }
    issues
}
