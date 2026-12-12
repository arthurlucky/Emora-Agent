//! Port of `tools/patch.js` — in-place edit with uniqueness check and
//! diff preview. Five line-matching tiers, strict → loose:
//! exact → trim-trailing → whitespace-normalized → ignore-comments →
//! case-insensitive, plus opt-in prefix-anchored risky fallback.
//! CRLF is pre-processed (normalised to LF, restored after).

use std::fs;

use serde_json::{json, Value};

use crate::{arg_bool, arg_str, Tool, ToolContext};

const LARGE_FILE_WARN_LINES: usize = 2000;
const DIFF_CONTEXT_LINES: usize = 2;
const MAX_HUNKS_SHOWN: usize = 5;

fn norm_exact(line: &str) -> String {
    line.to_string()
}
fn norm_trim_trailing(line: &str) -> String {
    line.trim_end_matches([' ', '\t']).to_string()
}
fn collapse_ws(s: &str) -> String {
    s.split([' ', '\t'])
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
fn norm_whitespace(line: &str) -> String {
    collapse_ws(line.trim())
}
fn norm_ignore_comments(line: &str) -> String {
    let t = line.trim_start();
    if t.starts_with("//") || t.starts_with('#') {
        String::new()
    } else {
        collapse_ws(line.trim())
    }
}
fn norm_case_insensitive(line: &str) -> String {
    collapse_ws(line.trim()).to_lowercase()
}

type NormFn = fn(&str) -> String;

const LINE_STRATEGIES: &[(&str, NormFn)] = &[
    ("exact", norm_exact),
    ("trim-trailing", norm_trim_trailing),
    ("whitespace-normalized", norm_whitespace),
    ("ignore-comments", norm_ignore_comments),
    ("case-insensitive", norm_case_insensitive),
];

fn find_line_block_matches(
    haystack: &[&str],
    needle: &[&str],
    norm: fn(&str) -> String,
) -> Vec<usize> {
    let mut matches = Vec::new();
    if needle.is_empty() || needle.len() > haystack.len() {
        return matches;
    }
    let norm_needle: Vec<String> = needle.iter().map(|l| norm(l)).collect();
    for i in 0..=(haystack.len() - needle.len()) {
        if (0..needle.len()).all(|j| norm(haystack[i + j]) == norm_needle[j]) {
            matches.push(i);
        }
    }
    matches
}

/// Last-resort: match the first 60% of old_string anywhere in the raw
/// content. Only with explicit `allow_risky_match`.
fn prefix_anchored_match(content: &str, needle: &str) -> Option<usize> {
    let prefix_len = needle.len() * 6 / 10;
    if prefix_len < 8 {
        return None;
    }
    // JS slices by UTF-16 units; byte-slice on a char boundary instead.
    let mut end = prefix_len.min(needle.len());
    while end > 0 && !needle.is_char_boundary(end) {
        end -= 1;
    }
    content.find(&needle[..end])
}

fn build_hunk(orig: &[&str], start: usize, old_count: usize, new_lines: &[&str]) -> String {
    let ctx_start = start.saturating_sub(DIFF_CONTEXT_LINES);
    let ctx_end = (start + old_count + DIFF_CONTEXT_LINES).min(orig.len());
    let mut lines = vec![format!(
        "@@ -{},{} +{},{} @@",
        start + 1,
        old_count,
        start + 1,
        new_lines.len()
    )];
    lines.extend(orig[ctx_start..start].iter().map(|l| format!("  {l}")));
    lines.extend(
        orig[start..start + old_count]
            .iter()
            .map(|l| format!("- {l}")),
    );
    lines.extend(new_lines.iter().map(|l| format!("+ {l}")));
    lines.extend(
        orig[start + old_count..ctx_end]
            .iter()
            .map(|l| format!("  {l}")),
    );
    lines.join("\n")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchOutcome {
    pub result: String,
    pub strategy: &'static str,
    pub replacements: usize,
    pub risky: bool,
    pub diff: String,
}

/// Core of `patchString` in JS. `Err` carries the same actionable
/// error message the JS returns.
pub fn patch_string(
    content: &str,
    old_str: &str,
    new_str: &str,
    replace_all: bool,
    allow_risky_match: bool,
) -> Result<PatchOutcome, String> {
    let is_crlf = content.contains("\r\n");
    let work_content = if is_crlf {
        content.replace("\r\n", "\n")
    } else {
        content.to_string()
    };
    let work_needle = if is_crlf {
        old_str.replace("\r\n", "\n")
    } else {
        old_str.to_string()
    };
    let work_new = if is_crlf {
        new_str.replace("\r\n", "\n")
    } else {
        new_str.to_string()
    };

    let haystack: Vec<&str> = work_content.split('\n').collect();
    let needle: Vec<&str> = work_needle.split('\n').collect();

    let mut chosen: Option<&'static str> = None;
    let mut matches: Vec<usize> = Vec::new();
    for (name, norm) in LINE_STRATEGIES {
        let found = find_line_block_matches(&haystack, &needle, *norm);
        if !found.is_empty() {
            chosen = Some(name);
            matches = found;
            break; // strictest winning tier — don't check looser ones
        }
    }

    let Some(strategy) = chosen else {
        if !allow_risky_match {
            return Err(
                "old_string tidak ditemukan di file (5 tingkat pencocokan per-baris sudah dicoba: \
                 exact, trim-trailing, whitespace-normalized, ignore-comments, case-insensitive). \
                 Cek ulang isi old_string, atau kirim potongan yang lebih presisi. \
                 Kalau yakin ini cuma soal format yang sangat berantakan, panggil ulang dengan \
                 allow_risky_match:true untuk mencoba pencocokan prefix 60% (BERISIKO, bisa salah tempat) — \
                 atau gunakan write_file untuk menulis ulang seluruh isi file."
                    .to_string(),
            );
        }
        let Some(idx) = prefix_anchored_match(&work_content, &work_needle) else {
            return Err(
                "old_string tidak ditemukan di file (termasuk fallback prefix-anchored)."
                    .to_string(),
            );
        };
        let after_start = (idx + work_needle.len()).min(work_content.len());
        let mut result = format!(
            "{}{}{}",
            &work_content[..idx],
            work_new,
            &work_content[after_start..]
        );
        if is_crlf {
            result = result.replace('\n', "\r\n");
        }
        return Ok(PatchOutcome {
            result,
            strategy: "prefix-anchored",
            replacements: 1,
            risky: true,
            diff: "(diff tidak ditampilkan untuk mode prefix-anchored — hasil TIDAK berbasis baris, WAJIB tinjau manual file setelah ini)".to_string(),
        });
    };

    if matches.len() > 1 && !replace_all {
        let preview = matches
            .iter()
            .take(10)
            .map(|idx| {
                let text: String = haystack[*idx].trim().chars().take(80).collect();
                format!("  • baris {}: {text}", idx + 1)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let more = if matches.len() > 10 {
            format!("\n  ... dan {} kecocokan lainnya", matches.len() - 10)
        } else {
            String::new()
        };
        return Err(format!(
            "old_string DITEMUKAN TAPI AMBIGU: {} kecocokan pada tingkat \"{strategy}\":\n{preview}{more}\n\n\
             Kirim ulang old_string dengan baris konteks tambahan di sekitarnya supaya unik, \
             ATAU panggil ulang dengan replace_all:true kalau memang SEMUA kecocokan ini harus diganti sama.",
            matches.len()
        ));
    }

    let new_lines: Vec<&str> = work_new.split('\n').collect();
    let mut working: Vec<&str> = haystack.clone();
    let mut hunks: Vec<String> = Vec::new();
    // Apply bottom-up so other match indexes stay valid.
    let mut ordered = matches.clone();
    ordered.sort_unstable_by(|a, b| b.cmp(a));
    for start in ordered {
        hunks.insert(0, build_hunk(&haystack, start, needle.len(), &new_lines));
        working.splice(start..start + needle.len(), new_lines.iter().copied());
    }

    let mut result = working.join("\n");
    if is_crlf {
        result = result.replace('\n', "\r\n");
    }
    let shown = &hunks[..hunks.len().min(MAX_HUNKS_SHOWN)];
    let omitted = hunks.len() - shown.len();
    let mut diff = shown.join("\n\n");
    if omitted > 0 {
        diff += &format!("\n\n... dan {omitted} perubahan lain yang sama (tidak ditampilkan)");
    }
    Ok(PatchOutcome {
        result,
        strategy,
        replacements: matches.len(),
        risky: false,
        diff,
    })
}

pub struct Patch;

impl Tool for Patch {
    fn name(&self) -> &'static str {
        "patch"
    }
    fn description(&self) -> &'static str {
        "Edit file in-place: ganti old_string dengan new_string, DENGAN pengecekan keunikan (menolak & minta konteks lebih spesifik kalau old_string ditemukan >1 kali) dan mengembalikan preview diff (@@ ... @@). 5 tingkat pencocokan otomatis dari paling strict: exact → trim-trailing → whitespace-normalized → ignore-comments → case-insensitive. Set replace_all:true untuk sengaja mengganti SEMUA kecocokan sekaligus. Set allow_risky_match:true HANYA sebagai upaya terakhir kalau ke-5 tingkat di atas gagal (fallback prefix-anchored, berisiko salah tempat — WAJIB tinjau ulang file setelahnya). Otomatis record snapshot ke .emora/undo/ sebelum edit (lihat tools/undo.js) — bisa di-undo kalau salah."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path file yang akan diedit"},
                "old_string": {"type": "string", "description": "Teks yang akan dicari (bisa multi-line). Sertakan cukup baris konteks di sekitarnya supaya unik di dalam file."},
                "new_string": {"type": "string", "description": "Teks pengganti"},
                "replace_all": {"type": "boolean", "default": false, "description": "Ganti SEMUA kecocokan sekaligus, bukan cuma yang unik. Default false (lebih aman)."},
                "allow_risky_match": {"type": "boolean", "default": false, "description": "Izinkan fallback prefix-anchored (berisiko) kalau 5 tingkat normal gagal. Default false."}
            },
            "required": ["path", "old_string", "new_string"]
        })
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        let filename = arg_str(args, "path").unwrap_or("");
        let old_string = arg_str(args, "old_string").unwrap_or("");
        let new_string = arg_str(args, "new_string").unwrap_or("");
        let replace_all = arg_bool(args, "replace_all", false);
        let allow_risky = arg_bool(args, "allow_risky_match", false);

        let fp = match ctx.resolve_workspace_path(filename) {
            Ok(p) => p,
            Err(e) => return format!("❌ Error: {e}"),
        };
        if !fp.exists() {
            return format!("❌ File tidak ditemukan: {filename}");
        }
        let content = match fs::read_to_string(&fp) {
            Ok(c) => c,
            Err(e) => return format!("❌ Error: {e}"),
        };
        let line_count = content.split('\n').count();
        let outcome = match patch_string(&content, old_string, new_string, replace_all, allow_risky)
        {
            Ok(o) => o,
            Err(e) => return format!("❌ {e}"),
        };
        let _ = ctx.undo_store().record_snapshot(&fp, "patch");
        if let Err(e) = fs::write(&fp, &outcome.result) {
            return format!("❌ Error: {e}");
        }
        let size_note = if line_count > LARGE_FILE_WARN_LINES {
            format!("\n⚠️ File ini {line_count} baris — cukup besar, tinjau diff di bawah dengan teliti.")
        } else {
            String::new()
        };
        let risky_note = if outcome.risky {
            "\n⚠️ MODE BERISIKO (prefix-anchored) — hasil TIDAK diverifikasi per-baris, WAJIB baca ulang file untuk pastikan lokasi edit benar."
        } else {
            ""
        };
        let repl_note = if outcome.replacements > 1 {
            format!(" ({}x diganti)", outcome.replacements)
        } else {
            String::new()
        };
        format!(
            "✅ Patch berhasil (strategi: {}{repl_note}). File \"{filename}\" updated.{size_note}{risky_note}\n\n```diff\n{}\n```",
            outcome.strategy, outcome.diff
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported from tools/__tests__/patch.test.js
    const SAMPLE: &str = "function greet(name) {\n    return \"Hello, \" + name;\n}\n\nfunction farewell(name) {\n    return \"Goodbye, \" + name;\n}";

    #[test]
    fn exact_match() {
        let r = patch_string(
            SAMPLE,
            "    return \"Hello, \" + name;",
            "    return `Hi, ${name}!`;",
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.strategy, "exact");
        assert!(r.result.contains("`Hi, ${name}!`"));
        assert!(r.diff.contains("@@"));
    }

    #[test]
    fn indent_mismatch_whitespace_normalized() {
        let r = patch_string(
            SAMPLE,
            "        return \"Hello, \" + name;",
            "    return `Hi, ${name}!`;",
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.strategy, "whitespace-normalized");
    }

    #[test]
    fn trailing_space_trim_trailing() {
        let r = patch_string(
            SAMPLE,
            "    return \"Hello, \" + name;   ",
            "    return `Hi, ${name}!`;",
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.strategy, "trim-trailing");
    }

    #[test]
    fn case_insensitive_tier() {
        let r = patch_string(
            SAMPLE,
            "function Greet(name) {",
            "function greet(name, lang) {",
            false,
            false,
        )
        .unwrap();
        assert_eq!(r.strategy, "case-insensitive");
    }

    #[test]
    fn not_found_error() {
        let err = patch_string(SAMPLE, "function doesntExist()", "x", false, false).unwrap_err();
        assert!(err.contains("tidak ditemukan"), "{err}");
    }

    #[test]
    fn prefix_anchored_only_with_opt_in() {
        let long_text = format!("{}TAIL_CONTENT", "X".repeat(200));
        let old = format!("{}NEEDLE_REPLACED", "X".repeat(150));
        assert!(patch_string(&long_text, &old, "REPLACED", false, false).is_err());
        let allowed = patch_string(&long_text, &old, "REPLACED", false, true).unwrap();
        assert_eq!(allowed.strategy, "prefix-anchored");
        assert!(allowed.risky);
    }

    #[test]
    fn ambiguous_rejected_by_default() {
        let content = "const x = 1;\nconst y = 1;\nconst z = 2;";
        assert!(patch_string(
            content,
            "const x = 1;\nconst y = 1;",
            "const x = 9;\nconst y = 9;",
            false,
            false
        )
        .is_ok());
        let dup = "if (ok) {\n  return 1;\n}\nif (ok) {\n  return 1;\n}\n";
        let err = patch_string(dup, "  return 1;", "  return 2;", false, false).unwrap_err();
        assert!(err.contains("AMBIGU"), "{err}");
        assert!(err.contains("baris 2"), "{err}");
        assert!(err.contains("baris 5"), "{err}");
    }

    #[test]
    fn replace_all_replaces_every_match() {
        let dup = "if (ok) {\n  return 1;\n}\nif (ok) {\n  return 1;\n}\n";
        let r = patch_string(dup, "  return 1;", "  return 2;", true, false).unwrap();
        assert_eq!(r.replacements, 2);
        assert_eq!(r.result.matches("return 2;").count(), 2);
    }
}
