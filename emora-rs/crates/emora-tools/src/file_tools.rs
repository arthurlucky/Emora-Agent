//! Port of `tools/read_file.js`, `tools/write_file.js`, `tools/list_file.js`.
//! Messages, limits (100KB read / 500KB write / 12k char head+tail) match JS.

use std::fs;

use serde_json::{json, Value};

use crate::{arg_str, arg_u64, Tool, ToolContext};

const MAX_READ_BYTES: u64 = 100 * 1024;
const MAX_WRITE_BYTES: usize = 500 * 1024;
const MAX_OUTPUT_CHARS: usize = 12_000;

fn is_binary(buf: &[u8]) -> bool {
    buf[..buf.len().min(8192)].contains(&0)
}

/// JS `String.slice` counts UTF-16 units; slice by chars here (identical
/// for BMP text, never splits a surrogate pair).
fn head_tail(s: &str, note: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= MAX_OUTPUT_CHARS {
        return s.to_string();
    }
    let half = MAX_OUTPUT_CHARS / 2;
    let head: String = chars[..half].iter().collect();
    let tail: String = chars[chars.len() - half..].iter().collect();
    format!(
        "{head}\n…[{} chars dipotong{note}]…\n{tail}",
        chars.len() - MAX_OUTPUT_CHARS
    )
}

pub struct ReadFile;

impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }
    fn description(&self) -> &'static str {
        "Baca isi file teks (max 100KB, auto head+tail jika >12k chars). Tolak file biner."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 500, "description": "Path file, contoh: 'notes.txt'"},
                "offset": {"type": "integer", "minimum": 0, "description": "Baris mulai (0-based) untuk file besar"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 2000, "description": "Maks baris dibaca (default semua s/d 12k chars)"}
            },
            "required": ["path"]
        })
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        let Some(filename) = arg_str(args, "path").filter(|s| !s.is_empty()) else {
            return "❌ Error: path wajib diisi.".to_string();
        };
        let fp = match ctx.resolve_workspace_path(filename) {
            Ok(p) => p,
            Err(e) => return format!("❌ Error: {e}"),
        };
        let stat = match fs::metadata(&fp) {
            Ok(s) => s,
            Err(_) => {
                return format!(
                    "❌ Error: file tidak ditemukan: \"{filename}\". Cek dengan list_files dulu."
                )
            }
        };
        if !stat.is_file() {
            return format!("❌ Error: \"{filename}\" bukan file.");
        }
        if stat.len() > MAX_READ_BYTES {
            return format!(
                "❌ File \"{filename}\" {}KB > 100KB. Gunakan search_text dengan context_lines, atau baca per-bagian via offset/limit.",
                (stat.len() as f64 / 1024.0).round() as u64
            );
        }
        let buf = match fs::read(&fp) {
            Ok(b) => b,
            Err(e) => return format!("❌ Error: {e}"),
        };
        if is_binary(&buf) {
            return format!(
                "❌ File \"{filename}\" terdeteksi biner ({} bytes). read_file hanya untuk teks.",
                stat.len()
            );
        }
        let content = String::from_utf8_lossy(&buf).into_owned();
        if content.is_empty() {
            return format!("📄 File \"{filename}\" kosong.");
        }
        let lines: Vec<&str> = content.split('\n').collect();
        let offset = arg_u64(args, "offset").map(|v| v as usize);
        let limit = arg_u64(args, "limit").map(|v| v as usize);
        if offset.is_some() || limit.is_some() {
            let start = offset.unwrap_or(0);
            let end = limit.map(|l| start + l).unwrap_or(lines.len());
            if start >= lines.len() {
                return format!("❌ offset {start} di luar total {} baris.", lines.len());
            }
            let out = lines[start..end.min(lines.len())].join("\n");
            let header = format!(
                "📄 \"{filename}\" baris {start}-{} dari {}:\n",
                end.min(lines.len()) - 1,
                lines.len()
            );
            let out = head_tail(&out, ", gunakan offset/limit");
            return format!("{header}```\n{out}\n```");
        }
        let out = head_tail(&content, " — gunakan offset/limit atau search_text");
        format!(
            "📄 Isi \"{filename}\" ({} chars, {} baris):\n```\n{out}\n```",
            content.chars().count(),
            lines.len()
        )
    }
}

pub struct WriteFile;

impl Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }
    fn description(&self) -> &'static str {
        "Buat file BARU atau rewrite total (max 500KB). Untuk edit parsial file yang ada, gunakan patch (ada diff preview + uniqueness check). Otomatis snapshot untuk undo."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 500, "description": "Path file"},
                "content": {"type": "string", "maxLength": MAX_WRITE_BYTES, "description": "Konten teks (max 500KB)"}
            },
            "required": ["path", "content"]
        })
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        let filename = arg_str(args, "path").unwrap_or("");
        if filename.trim().is_empty() {
            return "❌ path kosong. Contoh: path='notes.txt'.".to_string();
        }
        let content = arg_str(args, "content").unwrap_or("");
        if content.chars().count() > MAX_WRITE_BYTES {
            return format!(
                "❌ Konten {}KB > 500KB. Pecah jadi beberapa file atau tulis bertahap via patch.",
                (content.chars().count() as f64 / 1024.0).round() as u64
            );
        }
        if content.contains('\0') {
            return "❌ Konten mengandung null-byte (biner). write_file hanya untuk teks."
                .to_string();
        }
        let fp = match ctx.resolve_workspace_path(filename) {
            Ok(p) => p,
            Err(e) => return format!("❌ Error: {e}"),
        };
        if let Some(dir) = fp.parent() {
            if let Err(e) = fs::create_dir_all(dir) {
                return format!("❌ Error: {e}");
            }
        }
        // Snapshot sebelum overwrite (untuk undo); kegagalan tidak memblokir.
        let _ = ctx.undo_store().record_snapshot(&fp, "write");
        match fs::write(&fp, content) {
            Ok(()) => format!(
                "✅ File \"{filename}\" ditulis ({} baris, {} chars). Untuk edit parsial berikutnya gunakan patch.",
                content.split('\n').count(),
                content.chars().count()
            ),
            Err(e) => format!("❌ Error: {e}"),
        }
    }
}

pub struct ListFiles;

impl Tool for ListFiles {
    fn name(&self) -> &'static str {
        "list_files"
    }
    fn description(&self) -> &'static str {
        "Tampilkan daftar file."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "subdir": {"type": "string", "description": "Sub-folder"}
            }
        })
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        let subdir = arg_str(args, "subdir").unwrap_or("");
        let dir = match ctx.resolve_workspace_path(subdir) {
            Ok(p) => p,
            Err(e) => return format!("❌ Error: {e}"),
        };
        match fs::read_dir(&dir) {
            Ok(entries) => {
                let mut items: Vec<String> = entries
                    .filter_map(Result::ok)
                    .map(|e| {
                        let name = e.file_name().to_string_lossy().to_string();
                        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                            format!("📁 {name}/")
                        } else {
                            format!("📄 {name}")
                        }
                    })
                    .collect();
                if items.is_empty() {
                    return "📂 Direktori kosong.".to_string();
                }
                items.sort();
                items.join("\n")
            }
            Err(e) => format!("❌ Error: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_ctx() -> (ToolContext, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-file-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        (ToolContext::with_dirs(&dir, &dir), dir)
    }

    #[test]
    fn write_read_list_round_trip() {
        let (ctx, dir) = temp_ctx();
        let w = WriteFile.execute(
            &ctx,
            &json!({"path": "sub/notes.txt", "content": "halo\ndunia"}),
        );
        assert!(w.contains("✅"), "{w}");
        let r = ReadFile.execute(&ctx, &json!({"path": "sub/notes.txt"}));
        assert!(r.contains("halo\ndunia"), "{r}");
        assert!(r.contains("2 baris"), "{r}");
        let l = ListFiles.execute(&ctx, &json!({"subdir": "sub"}));
        assert!(l.contains("📄 notes.txt"), "{l}");
        // write_file snapshot memungkinkan undo ke kondisi sebelum file ada
        let u = crate::undo::Undo.execute(&ctx, &json!({}));
        assert!(u.contains("Undone"), "{u}");
        assert!(!dir.join("sub/notes.txt").exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn read_errors_and_paging() {
        let (ctx, dir) = temp_ctx();
        assert!(ReadFile
            .execute(&ctx, &json!({"path": "tidak-ada.txt"}))
            .contains("tidak ditemukan"));
        fs::write(dir.join("bin.dat"), [0u8, 1, 2]).unwrap();
        assert!(ReadFile
            .execute(&ctx, &json!({"path": "bin.dat"}))
            .contains("biner"));
        fs::write(dir.join("a.txt"), "satu\ndua\ntiga").unwrap();
        let page = ReadFile.execute(&ctx, &json!({"path": "a.txt", "offset": 1, "limit": 1}));
        assert!(page.contains("baris 1-1 dari 3"), "{page}");
        assert!(page.contains("dua") && !page.contains("tiga"), "{page}");
        assert!(ReadFile
            .execute(&ctx, &json!({"path": "a.txt", "offset": 99}))
            .contains("di luar total"));
        fs::remove_dir_all(dir).ok();
    }
}
