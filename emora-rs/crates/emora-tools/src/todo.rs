//! Port of `tools/todo_write.js` — structured task tracker.
//! Same contract: caller sends the WHOLE list each time, max one
//! `in_progress`, persisted per-session in `.emora/todos/<session>.json`
//! in the same JSON shape as JS.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{Tool, ToolContext};

pub const VALID_STATUS: [&str; 3] = ["pending", "in_progress", "completed"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    #[serde(rename = "activeForm")]
    pub active_form: String,
    pub status: String,
}

pub struct TodoStore {
    root: PathBuf,
}

impl TodoStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        TodoStore { root: root.into() }
    }

    fn file(&self, session_id: &str) -> PathBuf {
        let session = if session_id.is_empty() {
            "_default"
        } else {
            session_id
        };
        self.root.join(format!("{session}.json"))
    }

    pub fn get_todos(&self, session_id: &str) -> Vec<TodoItem> {
        fs::read_to_string(self.file(session_id))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save_todos(&self, session_id: &str, todos: &[TodoItem]) -> std::io::Result<()> {
        fs::create_dir_all(&self.root)?;
        fs::write(
            self.file(session_id),
            serde_json::to_string_pretty(todos).expect("todos serialise"),
        )
    }
}

fn render_checklist(todos: &[TodoItem]) -> String {
    if todos.is_empty() {
        return "(daftar todo kosong)".to_string();
    }
    todos
        .iter()
        .map(|t| {
            let icon = match t.status.as_str() {
                "in_progress" => "▶",
                "completed" => "☑",
                _ => "☐",
            };
            let label = if t.status == "in_progress" && !t.active_form.is_empty() {
                &t.active_form
            } else {
                &t.content
            };
            format!("{icon} {label}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Core logic shared by the tool wrapper and tests. Returns the exact
/// strings the JS tool returns.
pub fn write_todos(store: &TodoStore, session_id: &str, todos: &[TodoItem]) -> String {
    if let Some(invalid) = todos
        .iter()
        .find(|t| !VALID_STATUS.contains(&t.status.as_str()))
    {
        return format!(
            "❌ Status tidak valid: \"{}\". Pilihan: {}",
            invalid.status,
            VALID_STATUS.join(", ")
        );
    }
    let in_progress = todos.iter().filter(|t| t.status == "in_progress").count();
    if in_progress > 1 {
        return format!(
            "❌ Ditemukan {in_progress} item berstatus in_progress. Maksimal 1 — selesaikan/pause yang lain dulu (jadikan pending) sebelum lanjut ke task berikutnya."
        );
    }
    if let Err(e) = store.save_todos(session_id, todos) {
        return format!("❌ Error: {e}");
    }
    let done = todos.iter().filter(|t| t.status == "completed").count();
    format!(
        "📋 Todo diperbarui ({done}/{} selesai):\n{}",
        todos.len(),
        render_checklist(todos)
    )
}

pub struct TodoWrite;

impl Tool for TodoWrite {
    fn name(&self) -> &'static str {
        "todo_write"
    }
    fn description(&self) -> &'static str {
        "Buat/perbarui daftar task terstruktur (checklist) yang terlihat oleh user — untuk task MULTI-LANGKAH yang butuh 3+ tahap berbeda atau task kompleks yang perlu perencanaan. JANGAN dipakai untuk task 1 langkah sederhana (overhead, bukan bantuan). SELALU kirim SELURUH daftar terbaru tiap kali memanggil (bukan cuma item yang berubah). Tandai SATU item sebagai in_progress SAAT kamu mulai mengerjakannya, lalu segera ubah ke completed SETELAH benar-benar selesai (jangan menumpuk banyak completed sekaligus di akhir — update secara real-time supaya user bisa lihat progress). Maksimal satu item boleh in_progress dalam satu waktu."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "description": "SELURUH daftar todo terbaru (replace total, bukan diff).",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {"type": "string", "description": "Deskripsi task, bentuk imperatif. Contoh: 'Perbaiki bug validasi form'"},
                            "activeForm": {"type": "string", "description": "Bentuk present-continuous, ditampilkan saat status in_progress. Contoh: 'Memperbaiki bug validasi form'"},
                            "status": {"type": "string", "enum": VALID_STATUS, "description": "pending | in_progress | completed"}
                        },
                        "required": ["content", "activeForm", "status"]
                    }
                }
            },
            "required": ["todos"]
        })
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        let todos: Vec<TodoItem> = match args
            .get("todos")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
        {
            Some(t) => t,
            None => {
                return "❌ Argumen todos tidak valid (harus array {content, activeForm, status})."
                    .to_string()
            }
        };
        let store = TodoStore::new(ctx.root.join(".emora/todos"));
        write_todos(&store, &ctx.session_id, &todos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_store() -> (TodoStore, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-todo-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        (TodoStore::new(dir.join(".emora/todos")), dir)
    }

    fn item(content: &str, active: &str, status: &str) -> TodoItem {
        TodoItem {
            content: content.into(),
            active_form: active.into(),
            status: status.into(),
        }
    }

    // Ported from tools/__tests__/todo_write.test.js
    #[test]
    fn save_and_read_back() {
        let (store, dir) = temp_store();
        let res = write_todos(
            &store,
            "sess-1",
            &[
                item("Tulis fungsi A", "Menulis fungsi A", "in_progress"),
                item("Tulis test A", "Menulis test A", "pending"),
            ],
        );
        assert!(res.contains("0/2 selesai"), "{res}");
        assert!(res.contains("▶ Menulis fungsi A"), "{res}");
        assert!(res.contains("☐ Tulis test A"), "{res}");
        let stored = store.get_todos("sess-1");
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].status, "in_progress");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn reject_multiple_in_progress() {
        let (store, dir) = temp_store();
        let res = write_todos(
            &store,
            "sess-2",
            &[
                item("A", "Mengerjakan A", "in_progress"),
                item("B", "Mengerjakan B", "in_progress"),
            ],
        );
        assert!(res.contains("❌") && res.contains("Maksimal 1"), "{res}");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn reject_invalid_status() {
        let (store, dir) = temp_store();
        let res = write_todos(&store, "sess-3", &[item("A", "Mengerjakan A", "done")]);
        assert!(
            res.contains("❌") && res.contains("Status tidak valid"),
            "{res}"
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn empty_session_returns_empty() {
        let (store, dir) = temp_store();
        assert!(store.get_todos("belum-pernah-ada").is_empty());
        fs::remove_dir_all(dir).ok();
    }
}
