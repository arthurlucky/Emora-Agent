//! Port of `tools/search_text.js` — workspace grep.
//!
//! JS shells out to ripgrep when present, else a JS fallback. The Rust
//! port searches natively (the `ignore` walker honours `.gitignore`
//! like ripgrep) and reports `engine: "rust-native"`; the JSON result
//! shape, ignore list, and options are the same.

use std::fs;
use std::path::Path;

use globset::{Glob, GlobMatcher};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::{json, Value};

use crate::{arg_bool, arg_str, arg_u64, Tool, ToolContext};

const DEFAULT_IGNORE_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    ".nuxt",
    ".output",
    "downloads",
    "uploads",
    "memory",
    "backups",
    "skill_factory",
];

pub struct SearchOptions<'a> {
    pub query: &'a str,
    pub regex: bool,
    pub case_sensitive: bool,
    pub context_lines: usize,
    pub glob: Option<&'a str>,
    pub max_results: usize,
}

fn glob_matcher(pattern: &str) -> Option<GlobMatcher> {
    Glob::new(pattern).ok().map(|g| g.compile_matcher())
}

pub fn search(root: &Path, opts: &SearchOptions) -> Result<Vec<Value>, String> {
    let pattern = if opts.regex {
        opts.query.to_string()
    } else {
        regex::escape(opts.query)
    };
    let matcher = RegexBuilder::new(&pattern)
        .case_insensitive(!opts.case_sensitive)
        .build()
        .map_err(|e| e.to_string())?;
    let glob = opts.glob.and_then(glob_matcher);

    let mut results = Vec::new();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(|entry| {
            !(entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                && DEFAULT_IGNORE_DIRS.contains(&entry.file_name().to_string_lossy().as_ref()))
        })
        .build();

    for entry in walker {
        if results.len() >= opts.max_results {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        if let Some(g) = &glob {
            let rel = path.strip_prefix(root).unwrap_or(path);
            if !g.is_match(rel) && !g.is_match(path) {
                continue;
            }
        }
        let Ok(content) = fs::read_to_string(path) else {
            continue; // biner / tidak terbaca → skip diam-diam
        };
        let lines: Vec<&str> = content.split('\n').collect();
        for (i, line) in lines.iter().enumerate() {
            if results.len() >= opts.max_results {
                break;
            }
            if !matcher.is_match(line) {
                continue;
            }
            let before: Vec<Value> = (i.saturating_sub(opts.context_lines)..i)
                .map(|b| json!({"line": b + 1, "text": lines[b]}))
                .collect();
            let after: Vec<Value> = ((i + 1)..=(i + opts.context_lines).min(lines.len() - 1))
                .filter(|a| *a < lines.len())
                .map(|a| json!({"line": a + 1, "text": lines[a]}))
                .collect();
            results.push(json!({
                "file": path.to_string_lossy(),
                "line": i + 1,
                "text": line.trim(),
                "context": {"before": before, "after": after}
            }));
        }
    }
    Ok(results)
}

pub struct SearchText;

impl Tool for SearchText {
    fn name(&self) -> &'static str {
        "search_text"
    }
    fn description(&self) -> &'static str {
        "Cari teks/pola di seluruh file workspace (mirip `grep -rn`). Pakai `rg` (ripgrep) kalau tersedia di sistem, otomatis fallback ke pencarian JS kalau tidak. Mendukung regex (regex:true), context line di sekitar match (context_lines), filter glob per jenis file (glob: \"**/*.js\"), dan pembatasan folder (path). Selalu mengabaikan node_modules/.git/dist/dll secara default."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Teks atau pola regex yang dicari"},
                "regex": {"type": "boolean", "default": false, "description": "Perlakukan query sebagai regular expression. Default false (substring literal)."},
                "case_sensitive": {"type": "boolean", "default": false, "description": "Default false — pencarian tidak peduli huruf besar/kecil."},
                "context_lines": {"type": "integer", "minimum": 0, "maximum": 20, "default": 0, "description": "Jumlah baris konteks ditampilkan sebelum & sesudah tiap match (mirip grep -C)."},
                "glob": {"type": "string", "description": "Filter file, mis. \"**/*.js\" atau \"src/**/*.ts\". Kosongkan untuk semua file."},
                "path": {"type": "string", "description": "Batasi pencarian ke sub-folder ini (relatif ke workspace). Kosongkan untuk seluruh workspace."},
                "max_results": {"type": "integer", "minimum": 1, "maximum": 500, "default": 100, "description": "Maksimal jumlah match yang dikembalikan."}
            },
            "required": ["query"]
        })
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        let query = arg_str(args, "query").unwrap_or("");
        let sub_path = arg_str(args, "path");
        let root = match ctx.resolve_workspace_path(sub_path.unwrap_or("")) {
            Ok(p) => p,
            Err(e) => return format!("❌ Error: {e}"),
        };
        if !root.exists() {
            return format!("❌ Folder tidak ditemukan: {}", sub_path.unwrap_or(""));
        }
        let opts = SearchOptions {
            query,
            regex: arg_bool(args, "regex", false),
            case_sensitive: arg_bool(args, "case_sensitive", false),
            context_lines: arg_u64(args, "context_lines").unwrap_or(0).min(20) as usize,
            glob: arg_str(args, "glob"),
            max_results: arg_u64(args, "max_results").unwrap_or(100).clamp(1, 500) as usize,
        };
        match search(&root, &opts) {
            Ok(results) => serde_json::to_string_pretty(&json!({
                "engine": "rust-native",
                "matches": results.len(),
                "results": results
            }))
            .unwrap(),
            Err(e) => format!("❌ Error: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    // Ported from tools/__tests__/search_text.test.js
    fn fixture() -> (ToolContext, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-search-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("node_modules")).unwrap();
        fs::write(
            dir.join("a.js"),
            "function hello() {\n  console.log(\"Hello World\");\n}\nfunction goodbye() {\n  console.log(\"Hello World\");\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("sub/b.py"),
            "def hello():\n    print(\"hello world\")\n",
        )
        .unwrap();
        fs::write(
            dir.join("node_modules/ignored.js"),
            "Hello World should be ignored",
        )
        .unwrap();
        (ToolContext::with_dirs(&dir, &dir), dir)
    }

    fn run(ctx: &ToolContext, args: Value) -> Value {
        serde_json::from_str(&SearchText.execute(ctx, &args)).unwrap()
    }

    #[test]
    fn substring_case_insensitive_default() {
        let (ctx, dir) = fixture();
        let parsed = run(
            &ctx,
            json!({"query": "hello world", "path": dir.to_string_lossy()}),
        );
        assert!(parsed["matches"].as_u64().unwrap() >= 3, "{parsed}");
        assert!(!parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"].as_str().unwrap().contains("node_modules")));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn case_sensitive_no_match() {
        let (ctx, dir) = fixture();
        let parsed = run(
            &ctx,
            json!({"query": "HELLO WORLD", "path": dir.to_string_lossy(), "case_sensitive": true}),
        );
        assert_eq!(parsed["matches"], 0);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn regex_mode() {
        let (ctx, dir) = fixture();
        let parsed = run(
            &ctx,
            json!({"query": r"function \w+\(\)", "path": dir.to_string_lossy(), "regex": true}),
        );
        assert!(parsed["matches"].as_u64().unwrap() >= 2, "{parsed}");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn glob_limits_file_type() {
        let (ctx, dir) = fixture();
        let parsed = run(
            &ctx,
            json!({"query": "hello", "path": dir.to_string_lossy(), "glob": "**/*.py"}),
        );
        assert!(parsed["matches"].as_u64().unwrap() >= 1, "{parsed}");
        assert!(parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["file"].as_str().unwrap().ends_with(".py")));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn context_lines_included() {
        let (ctx, dir) = fixture();
        let parsed = run(
            &ctx,
            json!({"query": "console.log", "path": dir.to_string_lossy(), "context_lines": 1}),
        );
        assert!(parsed["matches"].as_u64().unwrap() >= 1, "{parsed}");
        let first = &parsed["results"][0];
        assert!(first["context"]["before"].is_array());
        assert!(first["context"]["after"].is_array());
        fs::remove_dir_all(dir).ok();
    }
}
