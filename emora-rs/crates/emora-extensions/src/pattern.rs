//! Pattern tracker (`utils/patternTracker.js`), auto-skill evaluator
//! (`core/auto_skill_evaluator.js`), evolver jujur (`core/evolver.js`).
//!
//! Perbaikan: script evaluator ditulis `run.sh.disabled`
//! NON-executable (JS chmod 755), skill yang bukan hasil
//! auto_evaluator tidak ditimpa, evolver tanpa klaim patch fiktif.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::util;

pub const SKILL_THRESHOLD: u64 = 5;

static PATTERN_LOCK: Mutex<()> = Mutex::new(());

fn patterns_file(root: &Path) -> PathBuf {
    root.join("skill_factory/patterns.json")
}

fn load_patterns(root: &Path) -> Value {
    util::read_json(&patterns_file(root)).unwrap_or_else(|| json!({"patterns": {}}))
}

fn save_patterns(root: &Path, data: &Value) -> Result<(), String> {
    util::write_atomic(
        &patterns_file(root),
        serde_json::to_string_pretty(data).unwrap().as_bytes(),
    )
}

pub fn get_patterns(root: &Path) -> Value {
    load_patterns(root)
        .get("patterns")
        .cloned()
        .unwrap_or_else(|| json!({}))
}

pub fn get_pattern(root: &Path, key: &str) -> Option<Value> {
    get_patterns(root).get(key).cloned()
}

/// Catat urutan tool (sequence >= 2). Return Some(key) saat count
/// tepat mencapai threshold dan skill belum dibuat.
pub fn record_tool_sequence(root: &Path, session_id: &str, sequence: &[String]) -> Option<String> {
    if sequence.len() < 2 {
        return None;
    }
    let _guard = PATTERN_LOCK.lock().unwrap();
    let mut data = load_patterns(root);
    let key = sequence.join(">");
    let now = chrono::Utc::now().timestamp_millis();
    let patterns = data.get_mut("patterns").and_then(|p| p.as_object_mut())?;
    let entry = patterns.entry(key.clone()).or_insert_with(|| {
        json!({
            "sequence": sequence,
            "count": 0,
            "sessions": [],
            "first_seen": now,
            "last_seen": null,
            "skill_created": false,
            "skill_name": null,
        })
    });
    let count = entry.get("count").and_then(|c| c.as_u64()).unwrap_or(0) + 1;
    entry["count"] = json!(count);
    entry["last_seen"] = json!(now);
    if let Some(sessions) = entry.get_mut("sessions").and_then(|s| s.as_array_mut()) {
        if !sessions.iter().any(|s| s.as_str() == Some(session_id)) {
            sessions.push(json!(session_id));
        }
    }
    let skill_created = entry
        .get("skill_created")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let _ = save_patterns(root, &data);
    if count == SKILL_THRESHOLD && !skill_created {
        Some(key)
    } else {
        None
    }
}

pub fn mark_skill_created(root: &Path, key: &str, skill_name: &str) {
    let _guard = PATTERN_LOCK.lock().unwrap();
    let mut data = load_patterns(root);
    if let Some(entry) = data.get_mut("patterns").and_then(|p| p.get_mut(key)) {
        entry["skill_created"] = json!(true);
        entry["skill_name"] = json!(skill_name);
    }
    let _ = save_patterns(root, &data);
}

pub fn reset_pattern(root: &Path, key: &str) {
    let _guard = PATTERN_LOCK.lock().unwrap();
    let mut data = load_patterns(root);
    if let Some(entry) = data.get_mut("patterns").and_then(|p| p.get_mut(key)) {
        entry["count"] = json!(0);
        entry["skill_created"] = json!(false);
        entry["skill_name"] = Value::Null;
    }
    let _ = save_patterns(root, &data);
}

pub fn delete_pattern(root: &Path, key: &str) {
    let _guard = PATTERN_LOCK.lock().unwrap();
    let mut data = load_patterns(root);
    if let Some(patterns) = data.get_mut("patterns").and_then(|p| p.as_object_mut()) {
        patterns.remove(key);
    }
    let _ = save_patterns(root, &data);
}

// ── Auto-skill evaluator ─────────────────────────────────────────────────

pub const EVALUATOR_SYSTEM: &str = "Kamu adalah AI Code Reviewer & Auto-Skill Extractor.\nTugasmu adalah menganalisis interaksi User dan Assistant sebelumnya. \nTentukan apakah respons dan tindakan Assistant merepresentasikan alur kerja (workflow) yang berharga, kompleks, atau reusable yang pantas dijadikan \"Skill\" standar AI Agent.\n\nKriteria Skill yang BAGUS:\n1. Tidak terlalu sepele (contoh: jangan buat skill hanya untuk menyapa, ls, echo, atau baca 1 file).\n2. Memecahkan masalah nyata dengan urutan langkah yang jelas (misal: \"Refactor kode\", \"Setup CI/CD\", \"Ekstrak informasi dari Web ke Markdown\").\n3. Terfokus pada \"Tugas/Goal\", bukan sekadar urutan tools.\n\nJika hasilnya BAGUS, buatkan struktur file untuk skill baru.\nOutput harus HANYA berupa JSON (tanpa tag ```json):\n{\n  \"is_good\": true/false,\n  \"reason\": \"Alasan spesifik kenapa hasil ini layak/tidak dijadikan skill\",\n  \"skill_name\": \"nama_skill_singkat\",\n  \"skill_content\": \"---\\nname: nama_skill_singkat\\ndescription: Deskripsi singkat\\ncategories: productivity, devops\\n---\\n\\n# Panduan\\nInstruksi lengkap cara melakukan tugas ini...\",\n  \"references\": [\n    { \"filename\": \"context.md\", \"content\": \"Referensi tambahan jika perlu\" }\n  ],\n  \"script\": \"Script shell (.sh) opsional jika bisa diautomasi\"\n}";

pub fn evaluator_guard(input: &str, used_tools: &[String]) -> bool {
    if used_tools.is_empty() {
        return false;
    }
    if input.chars().count() < 20 && used_tools.len() < 2 {
        return false;
    }
    true
}

/// Tulis hasil evaluator; return nama skill bila ditulis.
pub fn apply_evaluator_result(
    root: &Path,
    result: &Value,
    catalog_version: &Arc<AtomicU64>,
) -> Option<String> {
    if result.get("is_good").and_then(|b| b.as_bool()) != Some(true) {
        return None;
    }
    let skill_name = result.get("skill_name")?.as_str()?;
    let skill_content = result.get("skill_content")?.as_str()?;
    let safe_name: String = skill_name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if safe_name.is_empty() {
        return None;
    }
    let skill_path = root.join("skill").join(&safe_name);
    // Jangan timpa skill yang bukan hasil auto_evaluator.
    if skill_path.exists() {
        let meta = util::read_json(&skill_path.join("meta.json"));
        let source = meta
            .as_ref()
            .and_then(|m| m.get("source"))
            .and_then(|s| s.as_str())
            .unwrap_or("");
        if source != "auto_evaluator" {
            return None;
        }
    }
    fs::create_dir_all(&skill_path).ok()?;
    fs::write(skill_path.join("skill.md"), skill_content).ok()?;
    if let Some(refs) = result.get("references").and_then(|r| r.as_array()) {
        if !refs.is_empty() {
            let ref_dir = skill_path.join("references");
            let _ = fs::create_dir_all(&ref_dir);
            for r in refs {
                if let (Some(fname), Some(content)) = (
                    r.get("filename").and_then(|f| f.as_str()),
                    r.get("content").and_then(|c| c.as_str()),
                ) {
                    if let Ok(safe) = util::safe_segment(fname) {
                        let _ = fs::write(ref_dir.join(safe), content);
                    }
                }
            }
        }
    }
    let script = result.get("script").and_then(|s| s.as_str()).unwrap_or("");
    if !script.is_empty() {
        let script_dir = skill_path.join("scripts");
        let _ = fs::create_dir_all(&script_dir);
        let script_path = script_dir.join("run.sh.disabled");
        let _ = fs::write(&script_path, script);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o644));
        }
    }
    let meta = json!({
        "name": safe_name,
        "description": result.get("reason").and_then(|r| r.as_str()).unwrap_or(""),
        "source": "auto_evaluator",
        "created_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "has_script": !script.is_empty(),
        "version": "1.0.0",
    });
    let _ = util::write_json_pretty(&skill_path.join("meta.json"), &meta);
    catalog_version.fetch_add(1, Ordering::SeqCst);
    Some(safe_name)
}

/// Evaluasi async dengan LLM injeksi; semua error ditelan (JS silent).
pub async fn evaluate_and_extract<F, Fut>(
    root: &Path,
    input: &str,
    response: &str,
    used_tools: &[String],
    catalog_version: &Arc<AtomicU64>,
    llm: F,
) -> Option<String>
where
    F: FnOnce(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    if !evaluator_guard(input, used_tools) {
        return None;
    }
    let user_msg = format!(
        "[USER PROMPT]\n{input}\n\n[ASSISTANT RESPONSE]\n{response}\n\n[TOOLS USED]\n{}",
        used_tools.join(", ")
    );
    let text = llm(EVALUATOR_SYSTEM.to_string(), user_msg).await.ok()?;
    let cleaned = text
        .replace("```json", "")
        .replace("```JSON", "")
        .replace("```", "")
        .trim()
        .to_string();
    let result: Value = serde_json::from_str(&cleaned).ok()?;
    apply_evaluator_result(root, &result, catalog_version)
}

// ── Evolver (audit jujur) ────────────────────────────────────────────────

pub const EVOLVER_MODULES: &[&str] = &[
    "core/chat.js",
    "core/tools.js",
    "core/sessionMemory.js",
    "tui/slashCommands.js",
    "tui/keys.js",
    "tui/screen.js",
    "setup.js",
];

/// Audit 7 file: ada/ukuran/cek substring. TANPA klaim patch fiktif
/// (JS mengklaim patch tanpa menulis apa pun).
pub fn run_evolver(root: &Path, catalog_version: &Arc<AtomicU64>) -> String {
    let mut log = vec!["🧬 [SELF-EVOLUTION ENGINE] Memulai audit mandiri...".to_string()];
    let mut audited = 0usize;
    for rel in EVOLVER_MODULES {
        let path = root.join(rel);
        match fs::read_to_string(&path) {
            Ok(content) => {
                audited += 1;
                let mut notes = Vec::new();
                if *rel == "core/chat.js" && !content.contains("cachedSkillCatalog") {
                    notes.push("cache katalog skill tidak ditemukan");
                }
                if *rel == "tui/slashCommands.js" && content.contains("\"/agentmode\",") {
                    notes.push("command redundan /agentmode masih di autocomplete");
                }
                log.push(format!(
                    "  ✓ {rel} ({} bytes){}",
                    content.len(),
                    if notes.is_empty() {
                        String::new()
                    } else {
                        format!(" — catatan: {}", notes.join("; "))
                    }
                ));
            }
            Err(_) => log.push(format!("  ✗ {rel} tidak ditemukan")),
        }
    }
    catalog_version.fetch_add(1, Ordering::SeqCst);
    log.push(format!(
        "✓ Audit selesai: {audited} modul diperiksa, 0 patch diterapkan (evolver Rust hanya audit — tidak mengklaim perbaikan fiktif)."
    ));
    log.push("✓ System prompt & tool cache berhasil direfresh (catalog_version dinaikkan).".into());
    log.join("\n")
}
