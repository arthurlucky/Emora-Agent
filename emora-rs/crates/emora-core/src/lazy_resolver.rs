//! Port of `core/lib/lazyResolver.js` — pure lazy-tool selection logic.
//!
//! Rules (fail-open everywhere it matters):
//! - context >= bypass threshold → full set
//! - pure smalltalk → no tools
//! - complex/explicit prompt → full set
//! - otherwise keyword match + ESSENTIAL always included
//! - no match → full set

use std::sync::OnceLock;

use regex::Regex;

use crate::tool_manifest::{canonical_name, essential_tools};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LazyMode {
    Full,
    BypassLargeContext,
    Smalltalk,
    Filtered,
}

impl LazyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            LazyMode::Full => "full",
            LazyMode::BypassLargeContext => "bypass-large-context",
            LazyMode::Smalltalk => "smalltalk",
            LazyMode::Filtered => "filtered",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LazyResolution {
    pub mode: LazyMode,
    /// `None` = full tool set (JS `names: null`).
    pub names: Option<Vec<String>>,
}

pub const DEFAULT_BYPASS_THRESHOLD: f64 = 32_000.0;

const SMALLTALK: &str = r"^(hai|halo+|hi|hei|hy|hello|hey|p+ag+i|si+ang|so+re|ma+lam|thanks?|thx|makasih|terima\s*kasih|oke*|ok|sip|mantap|ya|iya|gpp|santai|wkwk+|haha+|bye|dadah|see\s*ya)[\s!.,?]*$";

const RULES: &[(&str, &[&str])] = &[
    (
        r"\b(search|cari|google|web|http|url|buka|link|website|berita|news|harga|terbaru|terkini|crypto|btc|saham|cuaca|tavily|fetch)\b",
        &["search_web", "fetch_page"],
    ),
    (
        r"\b(file|baca|tulis|edit|patch|folder|direktori|zip|kompres|buat|hapus|undo|redo|download|unduh|upload|list|read|write)\b",
        &[
            "read_file",
            "write_file",
            "patch",
            "list_files",
            "search_text",
            "find_folder",
            "create_folder",
            "delete_folder",
            "zip_compress",
            "zip_extract",
            "undo",
            "redo",
        ],
    ),
    (
        r"\b(cmd|command|perintah|terminal|bash|shell|exec|git|commit|push|npm|node|python|run|install|verify|check|linter|cpu|ram|code|script|program|debug|error|bug|project|proyek|task|tugas|plan|monitor|health|status|test)\b",
        &[
            "bash",
            "verify",
            "git_manager",
            "project_manager",
            "system_monitor",
        ],
    ),
    (
        r"\b(fakta|memori|ingat|knowledge|artikel|buku|dokumen|skill|learn|artifact|laporan|todo|checklist|biaya|cost|token|usage|pemakaian|library|mode)\b",
        &[
            "session_memory",
            "knowledge_library",
            "skill_factory",
            "artifact_tool",
            "todo_write",
            "cost_status",
            "change_mode",
            "datetime",
        ],
    ),
    (
        r"\b(send|kirim|pesan|group|broadcast|grup|jadwal|cron|scheduler)\b",
        &["group_manager", "title_generator", "scheduler"],
    ),
    (
        r"\b(subagent|sub.?agent|delegasi|delegat|background|latar\s*belakang|spawn|inbox|parallel|swarm)\b",
        &[
            "invoke_subagent",
            "send_message",
            "manage_subagents",
            "swarm_delegate",
            "subagent",
        ],
    ),
    (
        r"\b(hub|community|komunitas|pasang plugin)\b",
        &["emora_hub"],
    ),
];

fn smalltalk_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!("(?i){SMALLTALK}")).unwrap())
}

fn rule_res() -> &'static [(Regex, &'static [&'static str])] {
    static RES: OnceLock<Vec<(Regex, &'static [&'static str])>> = OnceLock::new();
    RES.get_or_init(|| {
        RULES
            .iter()
            .map(|(re, tools)| (Regex::new(&format!("(?i){re}")).unwrap(), *tools))
            .collect()
    })
}

pub fn should_bypass(context_tokens: Option<f64>, bypass_threshold: f64) -> bool {
    match context_tokens {
        Some(n) if n.is_finite() && n > 0.0 => n >= bypass_threshold,
        _ => false,
    }
}

pub fn resolve_lazy_tool_names(
    input_prompt: Option<&str>,
    context_tokens: Option<f64>,
    bypass_threshold: f64,
) -> LazyResolution {
    let full = LazyResolution {
        mode: LazyMode::Full,
        names: None,
    };
    let Some(prompt) = input_prompt else {
        return full;
    };
    if should_bypass(context_tokens, bypass_threshold) {
        return LazyResolution {
            mode: LazyMode::BypassLargeContext,
            names: None,
        };
    }
    let text = prompt.trim();
    if text.is_empty() {
        return full;
    }
    let lower = text.to_lowercase();
    if smalltalk_re().is_match(&lower) {
        return LazyResolution {
            mode: LazyMode::Smalltalk,
            names: Some(Vec::new()),
        };
    }
    // JS compares UTF-16 length; chars are close enough for a 600 cutoff,
    // but keep UTF-16 parity anyway.
    if lower.contains("semua tool")
        || lower.contains("lengkap")
        || text.encode_utf16().count() > 600
    {
        return full;
    }

    // Insertion-ordered dedup, mirroring the JS Set.
    let mut matched: Vec<String> = Vec::new();
    let push = |name: &str, matched: &mut Vec<String>| {
        let canon = canonical_name(name).to_string();
        if !matched.contains(&canon) {
            matched.push(canon);
        }
    };
    for (re, tools) in rule_res() {
        if re.is_match(text) {
            for t in *tools {
                push(t, &mut matched);
            }
        }
    }
    if matched.is_empty() {
        return full;
    }
    for t in essential_tools() {
        push(t, &mut matched);
    }
    LazyResolution {
        mode: LazyMode::Filtered,
        names: Some(matched),
    }
}

/// Filter tool names by a resolved name list. `None` (full) returns all;
/// an empty filter result fails open to the full set (stale names).
pub fn filter_tool_names(all: &[String], names: Option<&[String]>) -> Vec<String> {
    let Some(names) = names else {
        return all.to_vec();
    };
    let want: Vec<&str> = names.iter().map(|n| canonical_name(n)).collect();
    let out: Vec<String> = all
        .iter()
        .filter(|t| want.contains(&canonical_name(t)))
        .cloned()
        .collect();
    if out.is_empty() {
        all.to_vec()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(prompt: &str) -> LazyResolution {
        resolve_lazy_tool_names(Some(prompt), None, DEFAULT_BYPASS_THRESHOLD)
    }

    // Ported from core/__tests__/lazyResolver.test.js
    #[test]
    fn bypass_for_large_context() {
        assert!(should_bypass(Some(100_000.0), DEFAULT_BYPASS_THRESHOLD));
        assert!(!should_bypass(Some(8_000.0), DEFAULT_BYPASS_THRESHOLD));
        let r = resolve_lazy_tool_names(
            Some("baca file ini"),
            Some(1_000_000.0),
            DEFAULT_BYPASS_THRESHOLD,
        );
        assert_eq!(r.mode, LazyMode::BypassLargeContext);
        assert_eq!(r.names, None);
    }

    #[test]
    fn smalltalk_no_tools() {
        let r = resolve("halo");
        assert_eq!(r.names, Some(Vec::new()));
    }

    #[test]
    fn web_match_plus_essential() {
        let r = resolve("cari berita crypto terbaru");
        assert_eq!(r.mode, LazyMode::Filtered);
        let names = r.names.unwrap();
        assert!(names.iter().any(|n| n == "search_web"));
        for e in essential_tools() {
            assert!(names.iter().any(|n| n == e), "essential {e} hilang");
        }
    }

    #[test]
    fn legacy_name_normalised() {
        let tools = vec!["scheduler".to_string(), "bash".to_string()];
        let want = vec!["scheduler_tool".to_string(), "bash".to_string()];
        let out = filter_tool_names(&tools, Some(&want));
        assert!(out.iter().any(|n| n == "scheduler"));
    }

    #[test]
    fn no_match_full_fail_open() {
        let r = resolve("xyz qwerty blabla tanpa keyword");
        assert_eq!(r.mode, LazyMode::Full);
        assert_eq!(r.names, None);
    }
}
