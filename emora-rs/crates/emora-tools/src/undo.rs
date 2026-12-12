//! Port of `tools/undo.js` — snapshot-based undo/redo.
//!
//! Same on-disk layout as JS: `.emora/undo/<session>/_stack.json` plus
//! `<id>/content` + `<id>/meta.json` per snapshot, max 50 per session
//! (FIFO eviction), any new edit invalidates the redo stack. Files are
//! interchangeable with the JS implementation.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{Tool, ToolContext};

const MAX_SNAPSHOTS: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StackEntry {
    id: String,
    filepath: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stack {
    undo: Vec<StackEntry>,
    redo: Vec<StackEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Meta {
    filepath: String,
    action: String,
    existed: bool,
    ts: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub filepath: String,
    pub message: String,
}

pub struct UndoStore {
    root: PathBuf,
    session: String,
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    // JS: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    format!("{ms}-{:x}{:x}", std::process::id(), n)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

impl UndoStore {
    pub fn new(root: impl Into<PathBuf>, session: impl Into<String>) -> Self {
        UndoStore {
            root: root.into(),
            session: session.into(),
        }
    }

    fn session_dir(&self) -> PathBuf {
        self.root.join(&self.session)
    }

    fn stack_file(&self) -> PathBuf {
        self.session_dir().join("_stack.json")
    }

    fn snap_dir(&self, id: &str) -> PathBuf {
        self.session_dir().join(id)
    }

    fn read_stack(&self) -> Stack {
        fs::read_to_string(self.stack_file())
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn write_stack(&self, stack: &Stack) -> io::Result<()> {
        fs::create_dir_all(self.session_dir())?;
        fs::write(
            self.stack_file(),
            serde_json::to_string_pretty(stack).expect("stack serialises"),
        )
    }

    fn write_snapshot(&self, id: &str, filepath: &Path, action: &str) -> io::Result<()> {
        let dir = self.snap_dir(id);
        fs::create_dir_all(&dir)?;
        let existed = filepath.exists();
        if existed {
            let content = fs::read(filepath)?;
            fs::write(dir.join("content"), content)?;
        }
        let meta = Meta {
            filepath: filepath.to_string_lossy().to_string(),
            action: action.to_string(),
            existed,
            ts: now_ms(),
        };
        fs::write(
            dir.join("meta.json"),
            serde_json::to_string(&meta).expect("meta serialises"),
        )
    }

    /// Record a snapshot BEFORE a change (called by write_file/patch).
    /// A not-yet-existing file records only the path, so undo deletes it.
    pub fn record_snapshot(&self, filepath: &Path, action: &str) -> io::Result<()> {
        let id = new_id();
        self.write_snapshot(&id, filepath, action)?;
        let mut stack = self.read_stack();
        stack.undo.push(StackEntry {
            id,
            filepath: filepath.to_string_lossy().to_string(),
        });
        stack.redo.clear(); // any new action invalidates redo
        while stack.undo.len() > MAX_SNAPSHOTS {
            let old = stack.undo.remove(0);
            let _ = fs::remove_dir_all(self.snap_dir(&old.id));
        }
        self.write_stack(&stack)
    }

    fn restore(&self, meta: &Meta, snap_dir: &Path) -> io::Result<()> {
        let target = Path::new(&meta.filepath);
        if meta.existed {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(snap_dir.join("content"), target)?;
        } else if target.exists() {
            fs::remove_file(target)?;
        }
        Ok(())
    }

    /// Shared undo/redo mechanics: pop one stack, snapshot current state
    /// onto the other stack, restore.
    fn step(&self, undoing: bool) -> Result<UndoOutcome, String> {
        let mut stack = self.read_stack();
        let (from, _to) = if undoing {
            (&mut stack.undo, &mut stack.redo)
        } else {
            (&mut stack.redo, &mut stack.undo)
        };
        let Some(top) = from.pop() else {
            return Err(if undoing {
                "Nothing to undo.".to_string()
            } else {
                "Nothing to redo.".to_string()
            });
        };
        let snap_dir = self.snap_dir(&top.id);
        let meta: Meta = fs::read_to_string(snap_dir.join("meta.json"))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .ok_or_else(|| {
                if undoing {
                    format!("Snapshot {} corrupt (missing meta).", top.id)
                } else {
                    format!("Redo snapshot {} corrupt.", top.id)
                }
            })?;

        // Snapshot current state so the opposite direction can restore it.
        let counter_id = new_id();
        let counter_action = if undoing { "redo-pre" } else { "redo-post" };
        self.write_snapshot(&counter_id, Path::new(&meta.filepath), counter_action)
            .map_err(|e| e.to_string())?;

        self.restore(&meta, &snap_dir).map_err(|e| e.to_string())?;

        let entry = StackEntry {
            id: counter_id,
            filepath: meta.filepath.clone(),
        };
        if undoing {
            stack.redo.push(entry);
        } else {
            stack.undo.push(entry);
        }
        self.write_stack(&stack).map_err(|e| e.to_string())?;
        let _ = fs::remove_dir_all(&snap_dir);

        Ok(UndoOutcome {
            filepath: meta.filepath.clone(),
            message: format!(
                "{}: restored {}",
                if undoing { "Undone" } else { "Redone" },
                meta.filepath
            ),
        })
    }

    pub fn undo(&self) -> Result<UndoOutcome, String> {
        self.step(true)
    }

    pub fn redo(&self) -> Result<UndoOutcome, String> {
        self.step(false)
    }
}

pub struct Undo;

impl Tool for Undo {
    fn name(&self) -> &'static str {
        "undo"
    }
    fn description(&self) -> &'static str {
        "Batalkan perubahan file terakhir (write_file atau patch). Pakai snapshot yang direkam otomatis. Setiap new edit akan meng-invalidate redo stack."
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    fn execute(&self, ctx: &ToolContext, _args: &Value) -> String {
        match ctx.undo_store().undo() {
            Ok(r) => r.message,
            Err(e) => format!("❌ {e}"),
        }
    }
}

pub struct Redo;

impl Tool for Redo {
    fn name(&self) -> &'static str {
        "redo"
    }
    fn description(&self) -> &'static str {
        "Ulangi perubahan yang di-undo. Hanya bekerja jika tidak ada edit baru sejak undo terakhir."
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    fn execute(&self, ctx: &ToolContext, _args: &Value) -> String {
        match ctx.undo_store().redo() {
            Ok(r) => r.message,
            Err(e) => format!("❌ {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    fn temp_store() -> (UndoStore, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-undo-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        (UndoStore::new(dir.join(".emora/undo"), "sess"), dir)
    }

    // Ported from tools/__tests__/undo.test.js
    #[test]
    fn undo_redo_full_cycle() {
        let (store, dir) = temp_store();
        let file = dir.join("test.txt");
        let seed = "original content\nline2\n";
        fs::write(&file, seed).unwrap();

        store.record_snapshot(&file, "write").unwrap();
        fs::write(&file, "modified content\n").unwrap();

        let u = store.undo().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), seed);
        assert!(u.message.contains("Undone"));

        store.redo().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "modified content\n");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn nothing_to_undo() {
        let (store, dir) = temp_store();
        let err = store.undo().unwrap_err();
        assert!(err.contains("Nothing to undo"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn undo_restores_deleted_file() {
        let (store, dir) = temp_store();
        let file = dir.join("doomed.txt");
        fs::write(&file, "alive").unwrap();
        store.record_snapshot(&file, "write").unwrap();
        fs::remove_file(&file).unwrap();
        assert!(!file.exists());

        store.undo().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "alive");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn undo_of_create_deletes_file() {
        let (store, dir) = temp_store();
        let file = dir.join("new.txt");
        store.record_snapshot(&file, "write").unwrap(); // belum ada
        fs::write(&file, "baru").unwrap();
        store.undo().unwrap();
        assert!(!file.exists());
        fs::remove_dir_all(dir).ok();
    }
}
