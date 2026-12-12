//! Knowledge library + validator + obsidian vault — port
//! `library/{index,storage,validator,connections}.js`,
//! `tools/knowledge_library.js`, `tools/obsidian_manual.js`.
//!
//! Perbaikan bug JS: relPath ekstensi obsidian (.md), read resolve
//! prefix `library/` terhadap root aktif, guard traversal
//! component-wise, catalog korup -> rebuild, validator confidence
//! tanpa *100 berlebih, tanpa Tavily -> canWrite true + warning
//! (intended; JS memblokir write karena frasa peringatan tak cocok),
//! safeResolve obsidian component-wise (JS prefix-string).
//! KL_VAULT dll dibaca dari Config/Env snapshot (JS: .env mentah).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

use crate::util;

#[derive(Debug, Clone)]
pub struct KnowledgeRoot {
    pub root: PathBuf,
    pub mode: String,
}

pub fn resolve_knowledge_root(root: &Path, vars: &HashMap<String, String>) -> KnowledgeRoot {
    let get = |k: &str| {
        vars.get(k)
            .cloned()
            .or_else(|| std::env::var(k).ok())
            .unwrap_or_default()
    };
    let mode_raw = get("KL_VAULT").to_lowercase();
    let mode = if ["default", "obsidian", "custom"].contains(&mode_raw.as_str()) {
        mode_raw
    } else {
        "default".to_string()
    };
    let lib_root = match mode.as_str() {
        "obsidian" => {
            let vault = get("OBSIDIAN_VAULT_PATH");
            if vault.is_empty() {
                root.join("library")
            } else {
                PathBuf::from(vault).join("EMORA/Knowledge")
            }
        }
        "custom" => {
            let p = get("KL_VAULT_PATH");
            if p.is_empty() {
                root.join("library")
            } else {
                PathBuf::from(p)
            }
        }
        _ => root.join("library"),
    };
    let _ = fs::create_dir_all(lib_root.join(".index"));
    KnowledgeRoot {
        root: lib_root,
        mode,
    }
}

#[derive(Debug, Clone)]
pub struct LibraryEntry {
    pub topic: String,
    pub subtopic: String,
    pub date: String,
    pub date_obj: String,
    pub filename: String,
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub size_bytes: u64,
    pub score: i64,
}

fn parse_date_folder(name: &str) -> Option<(i32, u32, u32)> {
    let parts: Vec<&str> = name.split('_').collect();
    if parts.len() != 3 || parts[0].len() != 2 || parts[1].len() != 2 || parts[2].len() != 4 {
        return None;
    }
    let dd: u32 = parts[0].parse().ok()?;
    let mm: u32 = parts[1].parse().ok()?;
    let yyyy: i32 = parts[2].parse().ok()?;
    if !(1..=31).contains(&dd) || !(1..=12).contains(&mm) {
        return None;
    }
    Some((yyyy, mm, dd))
}

pub fn format_date_folder(date: chrono::NaiveDate) -> String {
    date.format("%d_%m_%Y").to_string()
}

fn scan_library(lib: &KnowledgeRoot) -> Vec<LibraryEntry> {
    let mut entries = Vec::new();
    let Ok(topics) = fs::read_dir(&lib.root) else {
        return entries;
    };
    let mut topic_dirs: Vec<PathBuf> = topics
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    topic_dirs.sort();
    for topic_dir in topic_dirs {
        let topic = topic_dir.file_name().unwrap().to_string_lossy().to_string();
        if topic.starts_with('.') {
            continue;
        }
        let Ok(subs) = fs::read_dir(&topic_dir) else {
            continue;
        };
        let mut sub_dirs: Vec<PathBuf> = subs
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        sub_dirs.sort();
        for sub_dir in sub_dirs {
            let subtopic = sub_dir.file_name().unwrap().to_string_lossy().to_string();
            if subtopic.starts_with('.') {
                continue;
            }
            let Ok(dates) = fs::read_dir(&sub_dir) else {
                continue;
            };
            let mut date_dirs: Vec<PathBuf> = dates
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            date_dirs.sort();
            for date_dir in date_dirs {
                let date_folder = date_dir.file_name().unwrap().to_string_lossy().to_string();
                if date_folder.starts_with('.') {
                    continue;
                }
                let Some((yyyy, mm, dd)) = parse_date_folder(&date_folder) else {
                    continue;
                };
                let Ok(files) = fs::read_dir(&date_dir) else {
                    continue;
                };
                let mut file_paths: Vec<PathBuf> = files
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect();
                file_paths.sort();
                for abs_path in file_paths {
                    let filename = abs_path.file_name().unwrap().to_string_lossy().to_string();
                    if filename.starts_with('.') {
                        continue;
                    }
                    let size = fs::metadata(&abs_path).map(|m| m.len()).unwrap_or(0);
                    entries.push(LibraryEntry {
                        rel_path: format!("library/{topic}/{subtopic}/{date_folder}/{filename}"),
                        topic: topic.clone(),
                        subtopic: subtopic.clone(),
                        date: date_folder.clone(),
                        date_obj: format!("{yyyy:04}-{mm:02}-{dd:02}T00:00:00.000Z"),
                        filename,
                        abs_path,
                        size_bytes: size,
                        score: 0,
                    });
                }
            }
        }
    }
    entries
}

fn entry_to_json(e: &LibraryEntry) -> Value {
    json!({
        "topic": e.topic,
        "subtopic": e.subtopic,
        "date": e.date,
        "dateObj": e.date_obj,
        "filename": e.filename,
        "relPath": e.rel_path,
        "absPath": e.abs_path.to_string_lossy(),
        "sizeBytes": e.size_bytes,
    })
}

fn entry_from_json(v: &Value) -> Option<LibraryEntry> {
    Some(LibraryEntry {
        topic: v.get("topic")?.as_str()?.to_string(),
        subtopic: v.get("subtopic")?.as_str()?.to_string(),
        date: v.get("date")?.as_str()?.to_string(),
        date_obj: v
            .get("dateObj")
            .and_then(|d| d.as_str())
            .unwrap_or("")
            .to_string(),
        filename: v.get("filename")?.as_str()?.to_string(),
        rel_path: v.get("relPath")?.as_str()?.to_string(),
        abs_path: PathBuf::from(v.get("absPath")?.as_str()?),
        size_bytes: v.get("sizeBytes").and_then(|s| s.as_u64()).unwrap_or(0),
        score: 0,
    })
}

pub struct Catalog {
    pub count: usize,
    pub entries: Vec<LibraryEntry>,
}

pub fn rebuild_index(lib: &KnowledgeRoot) -> Catalog {
    let entries = scan_library(lib);
    let catalog = json!({
        "builtAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "count": entries.len(),
        "entries": entries.iter().map(entry_to_json).collect::<Vec<_>>(),
    });
    let _ = util::write_json_pretty(&lib.root.join(".index/catalog.json"), &catalog);
    Catalog {
        count: entries.len(),
        entries,
    }
}

pub fn load_index(lib: &KnowledgeRoot) -> Catalog {
    let path = lib.root.join(".index/catalog.json");
    let stale = match fs::metadata(&path).and_then(|m| m.modified()) {
        Ok(mtime) => SystemTime::now()
            .duration_since(mtime)
            .map(|d| d > Duration::from_secs(5 * 60))
            .unwrap_or(true),
        Err(_) => true,
    };
    if stale {
        return rebuild_index(lib);
    }
    match util::read_json(&path) {
        Some(v) => {
            let entries: Vec<LibraryEntry> = v
                .get("entries")
                .and_then(|e| e.as_array())
                .map(|a| a.iter().filter_map(entry_from_json).collect())
                .unwrap_or_default();
            Catalog {
                count: v
                    .get("count")
                    .and_then(|c| c.as_u64())
                    .unwrap_or(entries.len() as u64) as usize,
                entries,
            }
        }
        None => rebuild_index(lib), // korup -> rebuild (perbaikan)
    }
}

/// Search metadata persis JS: token substring +1, filter exact +10.
pub fn search_index(
    lib: &KnowledgeRoot,
    query: &str,
    max_results: usize,
    topic: &str,
    subtopic: &str,
) -> Vec<LibraryEntry> {
    let catalog = load_index(lib);
    let tokens: Vec<String> = query
        .to_lowercase()
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | '_' | '-' | ',' | '.'))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    let mut results: Vec<LibraryEntry> = Vec::new();
    for e in catalog.entries {
        if !topic.is_empty() && e.topic != topic {
            continue;
        }
        if !subtopic.is_empty() && e.subtopic != subtopic {
            continue;
        }
        let mut score = 0i64;
        if !topic.is_empty() && e.topic == topic {
            score += 10;
        }
        if !subtopic.is_empty() && e.subtopic == subtopic {
            score += 10;
        }
        let haystack =
            format!("{} {} {} {}", e.topic, e.subtopic, e.filename, e.date).to_lowercase();
        for t in &tokens {
            if haystack.contains(t.as_str()) {
                score += 1;
            }
        }
        if !tokens.is_empty() && topic.is_empty() && subtopic.is_empty() && score == 0 {
            continue;
        }
        let mut e = e;
        e.score = score;
        results.push(e);
    }
    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.date_obj.cmp(&a.date_obj))
    });
    results.truncate(max_results);
    results
}

pub fn list_topics(lib: &KnowledgeRoot) -> BTreeMap<String, Vec<String>> {
    let catalog = load_index(lib);
    let mut topics: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in catalog.entries {
        let subs = topics.entry(e.topic).or_default();
        if !subs.contains(&e.subtopic) {
            subs.push(e.subtopic);
        }
    }
    topics
}

/// Resolve relPath (prefix library/ opsional) terhadap root aktif,
/// guard traversal component-wise. Path absolut hanya bila di dalam root.
pub fn resolve_entry_path(lib: &KnowledgeRoot, rel: &str) -> Result<PathBuf, String> {
    let clean = rel
        .strip_prefix("library/")
        .or_else(|| rel.strip_prefix("library"))
        .unwrap_or(rel)
        .trim_start_matches('/');
    util::safe_join(&lib.root, clean)
}

pub fn read_entry(lib: &KnowledgeRoot, rel: &str) -> Result<String, String> {
    let abs = resolve_entry_path(lib, rel)?;
    if !abs.exists() {
        return Err(format!("File tidak ditemukan: {}", abs.display()));
    }
    fs::read_to_string(&abs).map_err(|e| e.to_string())
}

// ── Frontmatter ──────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum FmValue {
    Str(String),
    List(Vec<String>),
}

pub fn parse_library_frontmatter(txt: &str) -> Option<Vec<(String, FmValue)>> {
    let rest = txt
        .strip_prefix("---\n")
        .or_else(|| txt.strip_prefix("---\r\n"))?;
    let end = rest.find("\n---")?;
    let fm = &rest[..end];
    let mut out: Vec<(String, FmValue)> = Vec::new();
    for line in fm.lines() {
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim().to_lowercase();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
            continue;
        }
        let val = line[colon + 1..].trim();
        let value = if val.starts_with('[') && val.ends_with(']') && val.len() > 2 {
            FmValue::List(
                val[1..val.len() - 1]
                    .split(',')
                    .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
                    .collect(),
            )
        } else {
            FmValue::Str(
                val.trim_matches(|c| c == '"' || c == '\'')
                    .trim()
                    .to_string(),
            )
        };
        out.retain(|(k, _)| k != &key);
        out.push((key, value));
    }
    Some(out)
}

pub fn fm_get<'a>(fm: &'a [(String, FmValue)], key: &str) -> Option<&'a str> {
    fm.iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| match v {
            FmValue::Str(s) => Some(s.as_str()),
            FmValue::List(_) => None,
        })
}

pub fn build_frontmatter(meta: &[(String, FmValue)]) -> String {
    let mut lines = vec!["---".to_string()];
    for (k, v) in meta {
        match v {
            FmValue::Str(s) if !s.is_empty() => lines.push(format!("{k}: {s}")),
            FmValue::List(items) if !items.is_empty() => {
                lines.push(format!("{k}: [{}]", items.join(", ")))
            }
            _ => {}
        }
    }
    lines.push("---".into());
    lines.push(String::new());
    lines.join("\n")
}

fn wrap_with_frontmatter(content: &str, meta: &[(String, FmValue)]) -> String {
    if parse_library_frontmatter(content).is_some() {
        content.to_string()
    } else {
        format!("{}{}", build_frontmatter(meta), content)
    }
}

pub fn find_by_source_url(lib: &KnowledgeRoot, url: &str) -> Option<LibraryEntry> {
    load_index(lib).entries.into_iter().find(|e| {
        fs::read_to_string(&e.abs_path)
            .ok()
            .and_then(|txt| parse_library_frontmatter(&txt))
            .and_then(|fm| fm_get(&fm, "source").map(|s| s == url))
            .unwrap_or(false)
    })
}

pub fn find_backlinks(lib: &KnowledgeRoot, target_rel: &str) -> Vec<LibraryEntry> {
    let target = target_rel.strip_prefix("library/").unwrap_or(target_rel);
    load_index(lib)
        .entries
        .into_iter()
        .filter(|e| e.rel_path != target_rel)
        .filter(|e| {
            fs::read_to_string(&e.abs_path)
                .map(|txt| txt.contains(target))
                .unwrap_or(false)
        })
        .collect()
}

fn to_obsidian_note(lib: &KnowledgeRoot, content: &str, topic: &str, subtopic: &str) -> String {
    // Wikilink-kan referensi path internal polos.
    let re = regex::Regex::new(
        r"(^|[\s(])((?:[a-z0-9_-]+)/(?:[a-z0-9_-]+)/\d{2}_\d{2}_\d{4}/[a-z0-9_.-]+\.(?:md|txt))",
    )
    .unwrap();
    let mut out = re
        .replace_all(content, |caps: &regex::Captures| {
            let p = &caps[2];
            let base = p
                .rsplit('/')
                .next()
                .unwrap_or(p)
                .trim_end_matches(".md")
                .trim_end_matches(".txt");
            format!("{}[[{}]]", &caps[1], base)
        })
        .to_string();
    if let Ok(siblings) = fs::read_dir(lib.root.join(topic)) {
        let mut names: Vec<String> = siblings
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n != subtopic && !n.starts_with('.'))
            .collect();
        names.sort();
        if !names.is_empty() && !out.contains("## Related") {
            out.push_str("\n\n## Related\n");
            for s in names {
                out.push_str(&format!("- [[{s}]]\n"));
            }
        }
    }
    out
}

pub struct WriteResult {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub updated: bool,
}

// Parameter mengikuti writeEntry JS apa adanya.
#[allow(clippy::too_many_arguments)]
pub fn write_entry(
    lib: &KnowledgeRoot,
    topic: &str,
    subtopic: &str,
    filename: &str,
    content: &str,
    date: chrono::NaiveDate,
    meta: &[(String, FmValue)],
    source_url: &str,
) -> Result<WriteResult, String> {
    let topic = util::guard_component(topic)?;
    let subtopic = util::guard_component(subtopic)?;
    let filename = util::guard_component(filename)?;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();

    if !source_url.is_empty() {
        if let Some(existing) = find_by_source_url(lib, source_url) {
            let mut target = existing.abs_path.clone();
            let mut rel = existing.rel_path.clone();
            if lib.mode == "obsidian" && target.extension().map(|e| e == "txt").unwrap_or(false) {
                let new_path = target.with_extension("md");
                fs::rename(&target, &new_path).map_err(|e| e.to_string())?;
                target = new_path;
                rel = rel.trim_end_matches(".txt").to_string() + ".md";
            }
            let body = if lib.mode == "obsidian" {
                to_obsidian_note(lib, content, &topic, &subtopic)
            } else {
                content.to_string()
            };
            let mut m: Vec<(String, FmValue)> = meta.to_vec();
            m.push(("title".into(), FmValue::Str(meta_title(meta, &filename))));
            m.push(("topic".into(), FmValue::Str(topic.clone())));
            m.push(("subtopic".into(), FmValue::Str(subtopic.clone())));
            m.push(("source".into(), FmValue::Str(source_url.to_string())));
            m.push(("updated".into(), FmValue::Str(today)));
            fs::write(&target, wrap_with_frontmatter(&body, &m)).map_err(|e| e.to_string())?;
            rebuild_index(lib);
            return Ok(WriteResult {
                rel_path: rel,
                abs_path: target,
                updated: true,
            });
        }
    }

    let date_folder = format_date_folder(date);
    let dir = lib.root.join(&topic).join(&subtopic).join(&date_folder);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (fname, body) = if lib.mode == "obsidian" {
        let stem = filename
            .rsplit_once('.')
            .map(|(s, _)| s.to_string())
            .unwrap_or_else(|| filename.clone());
        (
            format!("{stem}.md"),
            to_obsidian_note(lib, content, &topic, &subtopic),
        )
    } else {
        (filename.clone(), content.to_string())
    };
    let mut m: Vec<(String, FmValue)> = meta.to_vec();
    m.push(("title".into(), FmValue::Str(meta_title(meta, &fname))));
    m.push(("topic".into(), FmValue::Str(topic.clone())));
    m.push(("subtopic".into(), FmValue::Str(subtopic.clone())));
    m.push(("source".into(), FmValue::Str(source_url.to_string())));
    m.push((
        "created".into(),
        FmValue::Str(date.format("%Y-%m-%d").to_string()),
    ));
    let abs_path = dir.join(&fname);
    fs::write(&abs_path, wrap_with_frontmatter(&body, &m)).map_err(|e| e.to_string())?;
    rebuild_index(lib);
    Ok(WriteResult {
        // Perbaikan: relPath memakai fname final (.md di mode obsidian).
        rel_path: format!("library/{topic}/{subtopic}/{date_folder}/{fname}"),
        abs_path,
        updated: false,
    })
}

fn meta_title(meta: &[(String, FmValue)], fallback: &str) -> String {
    meta.iter()
        .find(|(k, _)| k == "title")
        .and_then(|(_, v)| match v {
            FmValue::Str(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| fallback.to_string())
}

pub fn library_summary(lib: &KnowledgeRoot) -> String {
    let topics = list_topics(lib);
    if topics.is_empty() {
        return "(Library kosong. Gunakan knowledge_library action:write untuk menambah knowledge pertama.)".to_string();
    }
    let catalog = load_index(lib);
    let mut lines = vec![format!(
        "Total {} dokumen di {} topik:",
        catalog.count,
        topics.len()
    )];
    for (topic, subs) in &topics {
        lines.push(format!("• {topic}: {}", subs.join(", ")));
    }
    lines.join("\n")
}

// ── Connections skill <-> knowledge ──────────────────────────────────────

pub fn parse_skill_connections(md: &str) -> (bool, Vec<String>) {
    let Some(rest) = md
        .strip_prefix("---\n")
        .or_else(|| md.strip_prefix("---\r\n"))
    else {
        return (false, Vec::new());
    };
    let Some(end) = rest.find("\n---") else {
        return (false, Vec::new());
    };
    let fm = &rest[..end];
    let use_k = fm.lines().any(|l| {
        let t = l.trim().to_lowercase();
        t.starts_with("use_knowledge:") && t.contains("true")
    });
    let mut connections: Vec<String> = Vec::new();
    let mut in_block = false;
    for line in fm.lines() {
        let t = line.trim();
        if t.to_lowercase().starts_with("connection:") {
            let after = t["connection:".len()..].trim();
            if after.starts_with('[') && after.ends_with(']') {
                for p in after[1..after.len() - 1].split(',') {
                    let p = p.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
                    if !p.is_empty() && !connections.contains(&p) {
                        connections.push(p);
                    }
                }
                in_block = false;
            } else {
                in_block = true;
            }
            continue;
        }
        if in_block {
            if let Some(item) = t.strip_prefix('-') {
                let p = item
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string();
                if !p.is_empty() && !connections.contains(&p) {
                    connections.push(p);
                }
            } else if !t.is_empty() && !line.starts_with(' ') && !line.starts_with('\t') {
                in_block = false;
            }
        }
    }
    (use_k || !connections.is_empty(), connections)
}

pub fn read_connected_knowledge(
    root: &Path,
    lib: &KnowledgeRoot,
    skill_name: &str,
    max_total_chars: usize,
) -> (bool, String, Vec<String>) {
    let safe = match util::safe_segment(skill_name) {
        Ok(s) => s,
        Err(_) => return (false, String::new(), Vec::new()),
    };
    let mut raw = None;
    for fname in ["skill.md", "SKILL.md"] {
        if let Ok(content) = fs::read_to_string(root.join("skill").join(&safe).join(fname)) {
            raw = Some(content);
            break;
        }
    }
    let Some(raw) = raw else {
        return (false, String::new(), Vec::new());
    };
    let (use_k, connections) = parse_skill_connections(&raw);
    if !use_k || connections.is_empty() {
        return (false, String::new(), Vec::new());
    }
    // Resolve logical path -> file aktual.
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for p in &connections {
        let clean = p
            .strip_prefix("knowledge/")
            .unwrap_or(p)
            .trim_start_matches('/');
        let Ok(abs) = util::safe_join(&lib.root, clean) else {
            continue;
        };
        if abs.is_file() {
            files.push((format!("library/{clean}"), abs));
        } else if abs.is_dir() {
            collect_md_txt(&abs, clean, &mut files);
        }
    }
    if files.is_empty() {
        return (true, String::new(), Vec::new());
    }
    let mut content = String::new();
    let mut used = Vec::new();
    for (rel, abs) in files {
        if content.chars().count() >= max_total_chars {
            break;
        }
        if let Ok(text) = fs::read_to_string(&abs) {
            let remaining = max_total_chars - content.chars().count();
            let slice: String = text.chars().take(remaining).collect();
            content.push_str(&format!("\n───── {rel} ─────\n{slice}\n"));
            used.push(rel);
        }
    }
    (true, content.trim().to_string(), used)
}

fn collect_md_txt(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let child_rel = format!("{rel}/{name}");
        if path.is_dir() {
            collect_md_txt(&path, &child_rel, out);
        } else if name.to_lowercase().ends_with(".md") || name.to_lowercase().ends_with(".txt") {
            out.push((format!("library/{child_rel}"), path));
        }
    }
}

// ── Validator Tavily ─────────────────────────────────────────────────────

const STOPWORDS: &[&str] = &[
    "yang", "dan", "di", "ke", "dari", "ini", "itu", "untuk", "dengan", "pada", "adalah", "juga",
    "akan", "atau", "dalam", "telah", "tidak", "ada", "bisa", "the", "and", "is", "in", "of", "to",
    "a", "an", "for", "are", "was", "be", "by", "this", "that", "it", "as", "with", "have", "has",
    "been", "they", "their",
];

pub fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .filter(|t| t.chars().count() > 3)
        .filter(|t| !STOPWORDS.contains(t))
        .map(str::to_string)
        .collect()
}

pub fn jaccard(a: &[String], b: &[String]) -> f64 {
    let set_a: HashSet<&String> = a.iter().collect();
    let set_b: HashSet<&String> = b.iter().collect();
    let inter = set_a.intersection(&set_b).count();
    let union = set_a.union(&set_b).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

#[derive(Debug, Clone)]
pub struct ValidationSource {
    pub url: String,
    pub title: String,
    pub similarity: f64,
    pub consistent: bool,
}

#[derive(Debug, Clone)]
pub struct Validation {
    pub confidence: i64,
    pub level: String,
    pub sources: Vec<ValidationSource>,
    pub warnings: Vec<String>,
    pub can_write: bool,
    pub summary: String,
}

pub fn tavily_search(
    base_url: &str,
    api_key: &str,
    query: &str,
    max_results: usize,
    depth: &str,
    include_answer: bool,
) -> Result<Value, String> {
    let url = format!("{}/search", base_url.trim_end_matches('/'));
    let resp = util::http_post_json(
        &url,
        &json!({
            "api_key": api_key,
            "query": query,
            "max_results": max_results,
            "search_depth": depth,
            "include_answer": include_answer,
        }),
        &[],
        15,
    )?;
    resp.json()
        .ok_or_else(|| format!("Tavily HTTP {}: respons bukan JSON", resp.status))
}

pub fn validate_knowledge(
    tavily_base: &str,
    tavily_key: Option<&str>,
    topic: &str,
    subtopic: &str,
    content: &str,
    query: &str,
) -> Validation {
    let search_query = if query.is_empty() {
        format!("{topic} {subtopic}").replace('_', " ")
    } else {
        query.to_string()
    };
    let results: Vec<(String, String, String)> = match tavily_key {
        Some(key) if !key.is_empty() => {
            tavily_search(tavily_base, key, &search_query, 6, "basic", false)
                .ok()
                .and_then(|v| v.get("results").and_then(|r| r.as_array()).cloned())
                .map(|a| {
                    a.iter()
                        .map(|r| {
                            (
                                r.get("url")
                                    .and_then(|u| u.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                r.get("title")
                                    .and_then(|u| u.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                r.get("content")
                                    .and_then(|u| u.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    if results.is_empty() {
        return Validation {
            confidence: 0,
            level: "unverified".into(),
            sources: Vec::new(),
            warnings: vec![
                "Tidak ada koneksi internet atau TAVILY_API_KEY tidak dikonfigurasi — validasi dilewati."
                    .into(),
            ],
            can_write: true,
            summary: "Tidak dapat divalidasi (tidak ada akses web search). Simpan sebagai unverified.".into(),
        };
    }
    let content_tokens = tokenize(content);
    let mut total_sim = 0.0;
    let mut consistent_count = 0usize;
    let mut sources = Vec::new();
    for (url, title, snippet) in &results {
        let sim = jaccard(&content_tokens, &tokenize(snippet));
        let consistent = sim >= 0.08;
        if consistent {
            consistent_count += 1;
        }
        total_sim += sim;
        sources.push(ValidationSource {
            url: url.clone(),
            title: title.clone(),
            similarity: (sim * 1000.0).round() / 10.0,
            consistent,
        });
    }
    let avg_sim = total_sim / results.len() as f64;
    let coverage = consistent_count as f64 / results.len() as f64;
    // Perbaikan: JS (avgSim*40 + coverage*60) * 100 -> selalu mentok 100.
    let confidence = ((avg_sim * 40.0 + coverage * 60.0).round() as i64).clamp(0, 100);
    let level = if confidence >= 60 {
        "high"
    } else if confidence >= 35 {
        "medium"
    } else if confidence >= 15 {
        "low"
    } else {
        "unverified"
    }
    .to_string();
    let mut warnings = Vec::new();
    if consistent_count < 2 {
        warnings.push(format!(
            "Hanya {consistent_count} dari {} sumber web yang konsisten dengan konten ini (minimum: 2). Pertimbangkan untuk merevisi atau menambah referensi manual.",
            results.len()
        ));
    }
    if content_tokens.len() < 30 {
        warnings.push(
            "Konten terlalu pendek (<30 token bermakna). Pertimbangkan untuk memperluas.".into(),
        );
    }
    let summary = format!(
        "Confidence {confidence}% ({level}) — {consistent_count}/{} sumber konsisten, avg similarity {:.1}%.",
        results.len(),
        avg_sim * 100.0
    );
    Validation {
        can_write: level != "unverified",
        confidence,
        level,
        sources,
        warnings,
        summary,
    }
}

pub fn format_validation(v: &Validation) -> String {
    let icon = match v.level.as_str() {
        "high" => "✅",
        "medium" => "🔶",
        "low" => "⚠️",
        _ => "❓",
    };
    let mut out = format!("{icon} Validasi: {}\n", v.summary);
    if !v.warnings.is_empty() {
        out.push_str(
            &v.warnings
                .iter()
                .map(|w| format!("⚠ {w}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        out.push('\n');
    }
    if !v.sources.is_empty() {
        out.push_str("\nSumber web yang diperiksa:\n");
        out.push_str(
            &v.sources
                .iter()
                .map(|s| {
                    format!(
                        "  {} {} ({}% overlap)",
                        if s.consistent { "✓" } else { "✗" },
                        if s.title.is_empty() { &s.url } else { &s.title },
                        s.similarity
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    out
}

// ── Tool knowledge_library ───────────────────────────────────────────────

pub struct KnowledgeLibraryTool {
    pub root: PathBuf,
    pub vars: HashMap<String, String>,
    pub tavily_base: String,
    pub catalog_version: ArcVersion,
}

pub type ArcVersion = std::sync::Arc<std::sync::atomic::AtomicU64>;

impl emora_tools::Tool for KnowledgeLibraryTool {
    fn name(&self) -> &str {
        "knowledge_library"
    }
    fn description(&self) -> &str {
        "Pusat pengetahuan EMORA (Knowledge Library). Berisi dokumen dari berbagai topik (pertanian, medis, astronomi, dll) yang terorganisir per tanggal sehingga selalu relevan dengan waktu. WORKFLOW WAJIB: (1) Selalu 'check' dulu sebelum menjawab pertanyaan factual. (2) Kalau ditemukan → 'read' file yang paling relevan. (3) Kalau tidak ditemukan → 'collect' untuk kumpulkan info baru → format konten → 'write' setelah user konfirmasi. JANGAN baca isi library secara massal — muat HANYA file yang relevan."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["check","read","read_latest","collect","write","list_topics","rebuild_index","backlinks"]},
                "query": {"type": "string"},
                "topic": {"type": "string"},
                "subtopic": {"type": "string"},
                "max_results": {"type": "number"},
                "rel_path": {"type": "string"},
                "rel_paths": {"type": "array", "items": {"type": "string"}},
                "filename": {"type": "string"},
                "content": {"type": "string"},
                "date_override": {"type": "string"},
                "skip_validation": {"type": "boolean"},
                "search_query": {"type": "string"}
            },
            "required": ["action"]
        })
    }
    fn execute(&self, _ctx: &emora_tools::ToolContext, args: &Value) -> String {
        match self.run(args) {
            Ok(s) => s,
            Err(e) => format!("❌ knowledge_library error: {e}"),
        }
    }
}

impl KnowledgeLibraryTool {
    fn run(&self, args: &Value) -> Result<String, String> {
        let lib = resolve_knowledge_root(&self.root, &self.vars);
        let s = |k: &str| {
            args.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let action = s("action");
        let query = s("query");
        let topic = s("topic");
        let subtopic = s("subtopic");
        match action.as_str() {
            "check" => {
                if query.is_empty() && topic.is_empty() && subtopic.is_empty() {
                    return Ok("Berikan minimal salah satu dari: query, topic, atau subtopic untuk mencari.".into());
                }
                let max = args
                    .get("max_results")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(8) as usize;
                let q = if query.is_empty() {
                    format!("{topic} {subtopic}")
                } else {
                    query.clone()
                };
                let results = search_index(&lib, &q, max, &topic, &subtopic);
                if results.is_empty() {
                    let topics = list_topics(&lib);
                    let hint = if topics.is_empty() {
                        "\n\nLibrary masih kosong.".to_string()
                    } else {
                        format!(
                            "\n\nTopik yang tersedia di library: {}",
                            topics.keys().cloned().collect::<Vec<_>>().join(", ")
                        )
                    };
                    let label = if query.is_empty() {
                        format!("{topic}/{subtopic}")
                    } else {
                        query
                    };
                    return Ok(format!(
                        "Tidak ditemukan knowledge untuk query \"{label}\" di library.{hint}\n\nGunakan action 'collect' untuk mengumpulkan informasi baru dari web, atau action 'list_topics' untuk melihat isi library secara lengkap."
                    ));
                }
                let catalog = load_index(&lib);
                let formatted = results
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        format!(
                            "[{}] {}/{}/{}/{}\n    relPath: {} | ukuran: {} KB | skor: {}",
                            i + 1,
                            r.topic,
                            r.subtopic,
                            r.date,
                            r.filename,
                            r.rel_path,
                            (r.size_bytes as f64 / 1024.0 * 10.0).round() / 10.0,
                            r.score
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(format!(
                    "Ditemukan {} file relevan (library memiliki {} total entri):\n\n{formatted}\n\nGunakan action 'read' dengan rel_path salah satu di atas untuk membaca isinya.",
                    results.len(),
                    catalog.count
                ))
            }
            "read" => {
                let rel_path = s("rel_path");
                let rel_paths: Vec<String> = args
                    .get("rel_paths")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if rel_path.is_empty() && rel_paths.is_empty() {
                    return Ok(
                        "Berikan rel_path (dari hasil 'check') untuk file yang ingin dibaca."
                            .into(),
                    );
                }
                if !rel_paths.is_empty() {
                    let mut parts = Vec::new();
                    for p in rel_paths.iter().take(5) {
                        parts.push(format!("=== {p} ===\n{}", read_entry(&lib, p)?));
                    }
                    return Ok(parts.join("\n\n---\n\n"));
                }
                Ok(format!(
                    "=== {rel_path} ===\n\n{}",
                    read_entry(&lib, &rel_path)?
                ))
            }
            "read_latest" => {
                if topic.is_empty() || subtopic.is_empty() {
                    return Ok("Berikan topic dan subtopic untuk read_latest.".into());
                }
                let results = search_index(&lib, "", 1, &topic, &subtopic);
                let Some(latest) = results.first() else {
                    return Ok(format!(
                        "Tidak ada file untuk {topic}/{subtopic} di library."
                    ));
                };
                let text = fs::read_to_string(&latest.abs_path).map_err(|e| e.to_string())?;
                Ok(format!(
                    "=== {} ({}) ===\n\n{text}",
                    latest.rel_path, latest.date
                ))
            }
            "collect" => {
                let key = self
                    .vars
                    .get("TAVILY_API_KEY")
                    .cloned()
                    .or_else(|| std::env::var("TAVILY_API_KEY").ok())
                    .unwrap_or_default();
                if key.is_empty() {
                    return Ok("TAVILY_API_KEY tidak dikonfigurasi. Tidak bisa melakukan web search otomatis.\nOpsi: (1) Isi TAVILY_API_KEY di .env, atau (2) Tulis knowledge secara manual dan gunakan action 'write' dengan konten yang sudah disiapkan.".into());
                }
                let q = {
                    let sq = s("search_query");
                    if !sq.is_empty() {
                        sq
                    } else if !query.is_empty() {
                        query.clone()
                    } else {
                        format!("{topic} {subtopic}").replace('_', " ")
                    }
                };
                if q.trim().is_empty() {
                    return Ok(
                        "Berikan search_query, query, atau kombinasi topic+subtopic untuk collect."
                            .into(),
                    );
                }
                let data = tavily_search(&self.tavily_base, &key, &q, 8, "advanced", true)?;
                let answer = data.get("answer").and_then(|a| a.as_str()).unwrap_or("");
                let sources: Vec<(String, String, String)> = data
                    .get("results")
                    .and_then(|r| r.as_array())
                    .map(|a| {
                        a.iter()
                            .take(6)
                            .map(|r| {
                                (
                                    r.get("title")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    r.get("url")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    r.get("content")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .chars()
                                        .take(400)
                                        .collect(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if sources.is_empty() {
                    return Ok(format!(
                        "Tidak ada hasil web search untuk \"{q}\". Coba query yang lebih spesifik."
                    ));
                }
                let mut out = format!("[COLLECT RESULT] Query: \"{q}\"\n\n");
                if !answer.is_empty() {
                    out.push_str(&format!("Ringkasan otomatis:\n{answer}\n\n"));
                }
                out.push_str(&format!("Sumber ditemukan ({}):\n", sources.len()));
                for (i, (title, url, snippet)) in sources.iter().enumerate() {
                    out.push_str(&format!(
                        "[{}] {title}\n    URL: {url}\n    Snippet: {snippet}\n\n",
                        i + 1
                    ));
                }
                out.push_str(&format!(
                    "---\nLangkah selanjutnya:\n1. Analisis dan format konten dari sumber di atas menjadi dokumen knowledge yang akurat.\n2. Tentukan topic=\"{}\", subtopic=\"{}\", filename=\"<nama_file>.txt\"\n3. Konfirmasi dengan user apakah konten sudah benar.\n4. Gunakan action 'write' untuk menyimpannya ke library setelah dikonfirmasi.",
                    if topic.is_empty() { "?" } else { &topic },
                    if subtopic.is_empty() { "?" } else { &subtopic }
                ));
                Ok(out)
            }
            "write" => {
                let filename = s("filename");
                let content = s("content");
                if topic.is_empty()
                    || subtopic.is_empty()
                    || filename.is_empty()
                    || content.is_empty()
                {
                    return Ok("Wajib isi: topic, subtopic, filename, dan content untuk menyimpan knowledge.".into());
                }
                if content.trim().chars().count() < 50 {
                    return Ok(
                        "Konten terlalu pendek (min 50 karakter). Pastikan isinya informatif."
                            .into(),
                    );
                }
                let mut date = chrono::Local::now().date_naive();
                if let Some((yyyy, mm, dd)) = parse_date_folder(&s("date_override")) {
                    if let Some(d) = chrono::NaiveDate::from_ymd_opt(yyyy, mm, dd) {
                        date = d;
                    }
                }
                let skip = args
                    .get("skip_validation")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let validation_note = if !skip {
                    let key = self
                        .vars
                        .get("TAVILY_API_KEY")
                        .cloned()
                        .or_else(|| std::env::var("TAVILY_API_KEY").ok());
                    let validation = validate_knowledge(
                        &self.tavily_base,
                        key.as_deref(),
                        &topic,
                        &subtopic,
                        &content,
                        &format!("{topic} {subtopic}").replace('_', " "),
                    );
                    let note = format!("\n\n{}", format_validation(&validation));
                    if !validation.can_write {
                        return Ok(format!(
                            "Penulisan DIBATALKAN — confidence terlalu rendah ({}%).{note}\n\nSaran: Perbaiki konten, tambah referensi, atau gunakan skip_validation=true jika konten sudah diverifikasi manual.",
                            validation.confidence
                        ));
                    }
                    note
                } else {
                    "\n\n⚠ Validasi dilewati (skip_validation=true). Konten disimpan tanpa verifikasi otomatis.".into()
                };
                let result =
                    write_entry(&lib, &topic, &subtopic, &filename, &content, date, &[], "")?;
                self.catalog_version
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(format!(
                    "✅ Knowledge berhasil disimpan:\n  Path: {}\n  Topik: {topic} → {subtopic}\n  Tanggal: {}\n  Ukuran: {} karakter{validation_note}",
                    result.rel_path,
                    date.format("%d/%m/%Y"),
                    content.chars().count()
                ))
            }
            "list_topics" => {
                let topics = list_topics(&lib);
                if topics.is_empty() {
                    return Ok("Library masih kosong. Gunakan action 'write' untuk menambah knowledge pertama.".into());
                }
                let catalog = load_index(&lib);
                let body = topics
                    .iter()
                    .map(|(t, subs)| {
                        format!(
                            "📁 {t}/\n{}",
                            subs.iter()
                                .map(|s| format!("   └─ {s}/"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                Ok(format!(
                    "Library memiliki {} file di {} topik:\n\n{body}",
                    catalog.count,
                    topics.len()
                ))
            }
            "rebuild_index" => {
                let catalog = rebuild_index(&lib);
                Ok(format!(
                    "Index dibangun ulang. Ditemukan {} file di library.",
                    catalog.count
                ))
            }
            "backlinks" => {
                let rel_path = s("rel_path");
                if rel_path.is_empty() {
                    return Ok("Wajib isi rel_path untuk action backlinks.".into());
                }
                let links = find_backlinks(&lib, &rel_path);
                if links.is_empty() {
                    return Ok(format!("Belum ada file lain yang menyebut {rel_path}."));
                }
                Ok(format!(
                    "🔗 {} backlinks untuk {rel_path}:\n{}",
                    links.len(),
                    links
                        .iter()
                        .map(|l| format!("  - {}", l.rel_path))
                        .collect::<Vec<_>>()
                        .join("\n")
                ))
            }
            _ => Ok(format!("Action tidak dikenal: {action}")),
        }
    }
}

// ── Tool obsidian_vault ──────────────────────────────────────────────────

pub struct ObsidianVaultTool {
    pub vault: PathBuf,
}

impl ObsidianVaultTool {
    fn safe_resolve(&self, rel: &str) -> Option<PathBuf> {
        util::safe_join(&self.vault, rel).ok()
    }
}

impl emora_tools::Tool for ObsidianVaultTool {
    fn name(&self) -> &str {
        "obsidian_vault"
    }
    fn description(&self) -> &str {
        "Akses vault Obsidian user lewat FILESYSTEM (mode manual, tanpa REST API). Actions: search (cari teks di semua note .md), read (baca 1 note), write (buat/timpa note), append (tambah di akhir note), list (daftar notes di folder), tree (struktur folder). Path relatif terhadap root vault. Tersedia hanya kalau OBSIDIAN_VAULT_PATH dikonfigurasi."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["search","read","write","append","list","tree"]},
                "path": {"type": "string"},
                "query": {"type": "string"},
                "content": {"type": "string"},
                "folder": {"type": "string"}
            },
            "required": ["action"]
        })
    }
    fn execute(&self, _ctx: &emora_tools::ToolContext, args: &Value) -> String {
        if !self.vault.exists() {
            return json!({
                "success": false,
                "error": "Vault tidak dikonfigurasi. Jalankan `emora obsidian setup` pilih mode manual."
            })
            .to_string();
        }
        let s = |k: &str| {
            args.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let action = s("action");
        let rel_path = s("path");
        let query = s("query");
        let content = s("content");
        let folder = s("folder");
        let result: Result<String, String> = (|| match action.as_str() {
            "tree" => {
                let base = self.safe_resolve(&folder).ok_or("❌ Path di luar vault.")?;
                let mut lines = Vec::new();
                fn walk(dir: &Path, depth: usize, lines: &mut Vec<String>) {
                    if depth > 3 {
                        return;
                    }
                    let Ok(entries) = fs::read_dir(dir) else {
                        return;
                    };
                    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                    paths.sort();
                    for path in paths {
                        let name = path.file_name().unwrap().to_string_lossy().to_string();
                        if name.starts_with('.') {
                            continue;
                        }
                        lines.push(format!(
                            "{}{}{}",
                            "  ".repeat(depth),
                            if path.is_dir() { "📁 " } else { "📄 " },
                            name
                        ));
                        if path.is_dir() && lines.len() < 60 {
                            walk(&path, depth + 1, lines);
                        }
                    }
                }
                walk(&base, 0, &mut lines);
                let shown: Vec<String> = lines.into_iter().take(60).collect();
                Ok(format!(
                    "Struktur {}:\n{}",
                    if folder.is_empty() { "(root)" } else { &folder },
                    if shown.is_empty() {
                        "(kosong)".to_string()
                    } else {
                        shown.join("\n")
                    }
                ))
            }
            "list" => {
                let base = self.safe_resolve(&folder).ok_or("❌ Path di luar vault.")?;
                let mut files = Vec::new();
                fn walk(dir: &Path, root: &Path, files: &mut Vec<String>) {
                    if files.len() >= 100 {
                        return;
                    }
                    let Ok(entries) = fs::read_dir(dir) else {
                        return;
                    };
                    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                    paths.sort();
                    for path in paths {
                        if path.is_dir() {
                            walk(&path, root, files);
                        } else if path.extension().map(|e| e == "md").unwrap_or(false) {
                            files.push(
                                path.strip_prefix(root)
                                    .unwrap_or(&path)
                                    .to_string_lossy()
                                    .to_string(),
                            );
                        }
                    }
                }
                walk(&base, &self.vault, &mut files);
                if files.is_empty() {
                    return Ok(format!(
                        "Tidak ada note .md di \"{}\".",
                        if folder.is_empty() { "(root)" } else { &folder }
                    ));
                }
                Ok(format!(
                    "Notes ({} dari {}):\n{}",
                    files.len().min(20),
                    files.len(),
                    files
                        .iter()
                        .take(20)
                        .map(|f| format!("- {f}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                ))
            }
            "search" => {
                if query.is_empty() {
                    return Ok("❌ query wajib untuk action search.".into());
                }
                let mut hits: Vec<(String, Vec<usize>)> = Vec::new();
                fn walk(
                    dir: &Path,
                    root: &Path,
                    query: &str,
                    hits: &mut Vec<(String, Vec<usize>)>,
                ) {
                    if hits.len() >= 20 {
                        return;
                    }
                    let Ok(entries) = fs::read_dir(dir) else {
                        return;
                    };
                    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                    paths.sort();
                    for path in paths {
                        let name = path.file_name().unwrap().to_string_lossy().to_string();
                        if path.is_dir() && !name.starts_with('.') {
                            walk(&path, root, query, hits);
                        } else if name.ends_with(".md") {
                            if let Ok(text) = fs::read_to_string(&path) {
                                let lines: Vec<usize> = text
                                    .lines()
                                    .enumerate()
                                    .filter(|(_, l)| {
                                        l.to_lowercase().contains(&query.to_lowercase())
                                    })
                                    .map(|(i, _)| i + 1)
                                    .take(3)
                                    .collect();
                                if !lines.is_empty() {
                                    hits.push((
                                        path.strip_prefix(root)
                                            .unwrap_or(&path)
                                            .to_string_lossy()
                                            .to_string(),
                                        lines,
                                    ));
                                }
                            }
                        }
                        if hits.len() >= 20 {
                            return;
                        }
                    }
                }
                walk(&self.vault, &self.vault, &query, &mut hits);
                if hits.is_empty() {
                    return Ok(format!("Tidak ada hasil untuk \"{query}\"."));
                }
                Ok(format!(
                    "Ditemukan {} file:\n{}",
                    hits.len(),
                    hits.iter()
                        .map(|(f, lines)| format!(
                            "- {f} (baris {})",
                            lines
                                .iter()
                                .map(|l| l.to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                        .collect::<Vec<_>>()
                        .join("\n")
                ))
            }
            "read" => {
                let abs = self
                    .safe_resolve(&rel_path)
                    .ok_or("❌ Path di luar vault.")?;
                let text = fs::read_to_string(&abs).map_err(|e| e.to_string())?;
                if text.chars().count() > 8000 {
                    Ok(format!(
                        "{}\n…(dipotong, total {} chars)",
                        text.chars().take(8000).collect::<String>(),
                        text.chars().count()
                    ))
                } else {
                    Ok(text)
                }
            }
            "write" => {
                let abs = self
                    .safe_resolve(&rel_path)
                    .ok_or("❌ Path di luar vault.")?;
                if let Some(parent) = abs.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                fs::write(&abs, &content).map_err(|e| e.to_string())?;
                Ok(format!(
                    "✅ Note tersimpan: {rel_path} ({} chars)",
                    content.chars().count()
                ))
            }
            "append" => {
                let abs = self
                    .safe_resolve(&rel_path)
                    .ok_or("❌ Path di luar vault.")?;
                if let Some(parent) = abs.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let existing = fs::read_to_string(&abs).unwrap_or_default();
                let sep = if !existing.is_empty() && !existing.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                fs::write(&abs, format!("{existing}{sep}{content}")).map_err(|e| e.to_string())?;
                Ok(format!("✅ Ditambahkan ke {rel_path}."))
            }
            _ => Ok(format!("❌ Action tidak dikenal: {action}")),
        })();
        result.unwrap_or_else(|e| {
            if e.starts_with('❌') {
                e
            } else {
                format!("❌ {e}")
            }
        })
    }
}
