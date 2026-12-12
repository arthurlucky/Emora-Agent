//! Port `core/memory.js` (riwayat mentah per sesi) + `core/sessionStore.js`
//! (metadata sesi) + bagian penyimpanan `core/titleGenerator.js`.
//!
//! Format file PERSIS JS (bukan SQLite — plan awal menyebut SQLite, tapi
//! JS ternyata file-based; mengikuti JS demi kompatibilitas data):
//! - `<memory_dir>/<sessionId>.json` — array `[{role, content, ...}]`
//! - `<memory_dir>/sessions.meta.json` — map id → `{name, createdAt,
//!   updatedAt, source?}` (timestamp ms epoch)
//!
//! Divergensi: direktori memory eksplisit dari konstruktor (JS:
//! `EMORA_MEMORY_DIR` atau `<root>/memory` untuk memory.js tapi `./memory`
//! cwd-relatif untuk sessionStore.js — dua default yang bisa berbeda;
//! Rust memakai satu direktori yang sama untuk keduanya).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const MAX_CACHE_SESSIONS: usize = 50;
pub const CACHE_TTL: Duration = Duration::from_secs(30 * 60);
pub const MAX_MESSAGES_PER_SESSION: usize = 500;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// UUID v4 acak (padanan `crypto.randomUUID()`), dari /dev/urandom
/// dengan fallback waktu+counter.
pub fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seed = now_ms()
            ^ (std::process::id() as u64) << 32
            ^ COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::SeqCst);
        let mut x = seed;
        for b in bytes.iter_mut() {
            // xorshift64*
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            *b = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8;
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Padanan `UUID_RE` sessionStore (anchored, case-insensitive).
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 5 {
        return false;
    }
    let lens = [8, 4, 4, 4, 12];
    parts
        .iter()
        .zip(lens)
        .all(|(p, len)| p.len() == len && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Satu pesan tersimpan. Field ekstra (mis. `timestamp`) dipertahankan
/// apa adanya lewat `extra` supaya file JS terbaca utuh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredMessage {
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl StoredMessage {
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        StoredMessage {
            role: role.into(),
            content: content.into(),
            extra: Map::new(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new("user", content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new("assistant", content)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub name: String,
    pub created_at: u64,
    pub updated_at: u64,
    /// Provenance judul: "derived" | "llm" | "user".
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub name: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub message_count: usize,
}

struct CacheEntry {
    data: Vec<StoredMessage>,
    at: Instant,
}

/// Store sesi: riwayat + metadata + cache in-memory (memory.js).
pub struct SessionStore {
    memory_dir: PathBuf,
    cache: Mutex<HashMap<String, CacheEntry>>,
    cache_order: Mutex<VecDeque<String>>,
    /// listSessions file cache: filename → (mtime_ms, message_count).
    file_cache: Mutex<HashMap<String, (u64, usize)>>,
}

impl SessionStore {
    pub fn new(memory_dir: impl Into<PathBuf>) -> Self {
        let memory_dir = memory_dir.into();
        let _ = std::fs::create_dir_all(&memory_dir);
        SessionStore {
            memory_dir,
            cache: Mutex::new(HashMap::new()),
            cache_order: Mutex::new(VecDeque::new()),
            file_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn memory_dir(&self) -> &Path {
        &self.memory_dir
    }

    fn session_file(&self, session_id: &str) -> PathBuf {
        self.memory_dir.join(format!("{session_id}.json"))
    }

    fn meta_file(&self) -> PathBuf {
        self.memory_dir.join("sessions.meta.json")
    }

    fn touch_cache(&self, session_id: &str, data: Vec<StoredMessage>) {
        let mut cache = self.cache.lock().unwrap();
        let mut order = self.cache_order.lock().unwrap();
        order.retain(|id| id != session_id);
        order.push_back(session_id.to_string());
        cache.insert(
            session_id.to_string(),
            CacheEntry {
                data,
                at: Instant::now(),
            },
        );
        while cache.len() > MAX_CACHE_SESSIONS {
            if let Some(oldest) = order.pop_front() {
                cache.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// `loadSession` — cache TTL 30 menit, gagal baca → `[]`.
    pub fn load_session(&self, session_id: &str) -> Vec<StoredMessage> {
        {
            let mut cache = self.cache.lock().unwrap();
            if let Some(entry) = cache.get(session_id) {
                if entry.at.elapsed() < CACHE_TTL {
                    return entry.data.clone();
                }
                cache.remove(session_id);
            }
        }
        let data: Vec<StoredMessage> = std::fs::read_to_string(self.session_file(session_id))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        self.touch_cache(session_id, data.clone());
        data
    }

    /// `saveSession` — trim ke 500 pesan terakhir, tulis atomik tmp+rename.
    pub fn save_session(
        &self,
        session_id: &str,
        messages: &[StoredMessage],
    ) -> std::io::Result<()> {
        let trimmed: Vec<StoredMessage> = if messages.len() > MAX_MESSAGES_PER_SESSION {
            messages[messages.len() - MAX_MESSAGES_PER_SESSION..].to_vec()
        } else {
            messages.to_vec()
        };
        self.touch_cache(session_id, trimmed.clone());
        std::fs::create_dir_all(&self.memory_dir)?;
        let file = self.session_file(session_id);
        let tmp = self.memory_dir.join(format!("{session_id}.json.tmp"));
        std::fs::write(&tmp, serde_json::to_string_pretty(&trimmed).unwrap())?;
        std::fs::rename(&tmp, &file)
    }

    /// `invalidateSessionCache`.
    pub fn invalidate_session_cache(&self, session_id: &str) {
        self.cache.lock().unwrap().remove(session_id);
        self.cache_order
            .lock()
            .unwrap()
            .retain(|id| id != session_id);
    }

    fn load_meta(&self) -> HashMap<String, SessionMeta> {
        std::fs::read_to_string(self.meta_file())
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_meta(&self, meta: &HashMap<String, SessionMeta>) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.memory_dir)?;
        // Urutan key stabil (JS mempertahankan urutan insert; JSON object
        // tak berurutan secara semantik, tapi file yang rapi lebih enak).
        let sorted: std::collections::BTreeMap<&String, &SessionMeta> = meta.iter().collect();
        let tmp = self.memory_dir.join("sessions.meta.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&sorted).unwrap())?;
        std::fs::rename(&tmp, self.meta_file())
    }

    fn default_name(session_id: &str) -> String {
        format!("Sesi {}", &session_id[..session_id.len().min(8)])
    }

    /// `listSessions` — sesi UUID dari file + sesi metadata-saja,
    /// urut updatedAt menurun.
    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        let _ = std::fs::create_dir_all(&self.memory_dir);
        let meta = self.load_meta();
        let mut sessions: Vec<SessionInfo> = Vec::new();

        let entries = std::fs::read_dir(&self.memory_dir)
            .map(|rd| rd.flatten().collect::<Vec<_>>())
            .unwrap_or_default();
        for entry in entries {
            let file = entry.file_name().to_string_lossy().to_string();
            let Some(id) = file.strip_suffix(".json") else {
                continue;
            };
            if !is_uuid(id) {
                continue;
            }
            let path = entry.path();
            let stat = std::fs::metadata(&path).ok();
            let mtime_ms = stat
                .as_ref()
                .and_then(|s| s.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
            let birth_ms = stat
                .as_ref()
                .and_then(|s| s.created().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);

            let mut message_count = 0usize;
            if let Some(mtime) = mtime_ms {
                let cached = self.file_cache.lock().unwrap().get(&file).copied();
                if let Some((cached_mtime, count)) = cached {
                    if cached_mtime == mtime {
                        message_count = count;
                    }
                }
                if message_count == 0 {
                    if let Ok(raw) = std::fs::read_to_string(&path) {
                        let parsed: Value =
                            serde_json::from_str(if raw.is_empty() { "[]" } else { &raw })
                                .unwrap_or(Value::Null);
                        message_count = parsed.as_array().map(|a| a.len()).unwrap_or(0);
                    }
                    self.file_cache
                        .lock()
                        .unwrap()
                        .insert(file.clone(), (mtime, message_count));
                }
            }

            let m = meta.get(id);
            sessions.push(SessionInfo {
                id: id.to_string(),
                name: m
                    .map(|m| m.name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| Self::default_name(id)),
                created_at: m
                    .map(|m| m.created_at)
                    .or(birth_ms)
                    .or(mtime_ms)
                    .unwrap_or_else(now_ms),
                updated_at: m.map(|m| m.updated_at).or(mtime_ms).unwrap_or_else(now_ms),
                message_count,
            });
        }

        for (id, m) in &meta {
            if sessions.iter().any(|s| &s.id == id) {
                continue;
            }
            sessions.push(SessionInfo {
                id: id.clone(),
                name: if m.name.is_empty() {
                    Self::default_name(id)
                } else {
                    m.name.clone()
                },
                created_at: m.created_at,
                updated_at: if m.updated_at != 0 {
                    m.updated_at
                } else {
                    m.created_at
                },
                message_count: 0,
            });
        }

        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        sessions
    }

    /// `createSession` — hanya metadata; file riwayat lahir saat pesan pertama.
    pub fn create_session(&self, name: Option<&str>) -> std::io::Result<SessionInfo> {
        let id = random_uuid();
        let now = now_ms();
        let mut meta = self.load_meta();
        let final_name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| Self::default_name(&id));
        meta.insert(
            id.clone(),
            SessionMeta {
                name: final_name.clone(),
                created_at: now,
                updated_at: now,
                source: None,
            },
        );
        self.save_meta(&meta)?;
        Ok(SessionInfo {
            id,
            name: final_name,
            created_at: now,
            updated_at: now,
            message_count: 0,
        })
    }

    /// `renameSession` — source "user" (tidak ditimpa LLM).
    pub fn rename_session(&self, id: &str, name: &str) -> Result<SessionMeta, String> {
        if !is_uuid(id) {
            return Err("Session ID tidak valid.".to_string());
        }
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Nama sesi tidak boleh kosong.".to_string());
        }
        let mut meta = self.load_meta();
        let now = now_ms();
        let entry = SessionMeta {
            name: trimmed.to_string(),
            created_at: meta.get(id).map(|m| m.created_at).unwrap_or(now),
            updated_at: now,
            source: Some("user".to_string()),
        };
        meta.insert(id.to_string(), entry.clone());
        self.save_meta(&meta).map_err(|e| e.to_string())?;
        Ok(entry)
    }

    /// `deleteSession` — file riwayat + sub-sesi `<id>_bg_*` + metadata.
    pub fn delete_session(&self, id: &str) -> Result<usize, String> {
        if !is_uuid(id) {
            return Err("Session ID tidak valid.".to_string());
        }
        let mut deleted = 0usize;
        if let Ok(rd) = std::fs::read_dir(&self.memory_dir) {
            for entry in rd.flatten() {
                let file = entry.file_name().to_string_lossy().to_string();
                if file == format!("{id}.json") || file.starts_with(&format!("{id}_bg_")) {
                    let _ = std::fs::remove_file(entry.path());
                    self.file_cache.lock().unwrap().remove(&file);
                    deleted += 1;
                }
            }
        }
        self.invalidate_session_cache(id);
        let mut meta = self.load_meta();
        if meta.remove(id).is_some() {
            self.save_meta(&meta).map_err(|e| e.to_string())?;
        }
        Ok(deleted)
    }

    /// `touchSession` — tandai aktif; judul otomatis dari prompt pertama
    /// bila nama masih default. ID non-UUID: diam (JS return).
    pub fn touch_session(&self, id: &str, first_prompt: Option<&str>) {
        if !is_uuid(id) {
            return;
        }
        let mut meta = self.load_meta();
        let now = now_ms();
        let cur = meta.get(id).cloned();
        let mut name = cur.as_ref().map(|m| m.name.clone());
        if name.is_none() || name.as_deref().is_some_and(|n| n.starts_with("Sesi ")) {
            if let Some(title) = first_prompt.and_then(generate_title_from_prompt) {
                name = Some(title);
            }
        }
        meta.insert(
            id.to_string(),
            SessionMeta {
                name: name.unwrap_or_else(|| Self::default_name(id)),
                created_at: cur.as_ref().map(|m| m.created_at).unwrap_or(now),
                updated_at: now,
                source: cur
                    .and_then(|m| m.source)
                    .or_else(|| Some("derived".to_string())),
            },
        );
        let _ = self.save_meta(&meta);
    }

    /// `getSession`.
    pub fn get_session(&self, id: &str) -> Option<SessionInfo> {
        if !is_uuid(id) {
            return None;
        }
        let meta = self.load_meta();
        let stat = std::fs::metadata(self.session_file(id)).ok();
        if stat.is_none() && !meta.contains_key(id) {
            return None;
        }
        let mtime_ms = stat
            .as_ref()
            .and_then(|s| s.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64);
        let birth_ms = stat
            .as_ref()
            .and_then(|s| s.created().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64);
        let m = meta.get(id);
        Some(SessionInfo {
            id: id.to_string(),
            name: m
                .map(|m| m.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| Self::default_name(id)),
            created_at: m.map(|m| m.created_at).or(birth_ms).unwrap_or_else(now_ms),
            updated_at: m.map(|m| m.updated_at).or(mtime_ms).unwrap_or_else(now_ms),
            message_count: 0,
        })
    }

    /// Metadata mentah satu sesi (untuk titleGenerator provenance guard).
    pub fn session_meta(&self, id: &str) -> Option<SessionMeta> {
        self.load_meta().get(id).cloned()
    }

    /// `setTitleLlm` (titleGenerator.js): tulis judul level "llm" kecuali
    /// sudah "user" atau sama. Return true bila menulis.
    pub fn set_title_llm(&self, session_id: &str, title: &str) -> bool {
        if title.chars().count() < 2 {
            return false;
        }
        let clean = clean_llm_title(title);
        if clean.is_empty() {
            return false;
        }
        let final_title = if clean.chars().count() > 80 {
            let cut: String = clean.chars().take(79).collect();
            format!("{cut}…")
        } else {
            clean
        };
        let mut meta = self.load_meta();
        let cur = meta.get(session_id).cloned();
        if cur.as_ref().and_then(|m| m.source.as_deref()) == Some("user") {
            return false;
        }
        if cur.as_ref().map(|m| m.name.as_str()) == Some(final_title.as_str()) {
            return false;
        }
        let now = now_ms();
        meta.insert(
            session_id.to_string(),
            SessionMeta {
                name: final_title,
                created_at: cur.as_ref().map(|m| m.created_at).unwrap_or(now),
                updated_at: now,
                source: Some("llm".to_string()),
            },
        );
        self.save_meta(&meta).is_ok()
    }
}

fn clean_llm_title(title: &str) -> String {
    let mut s = title.trim().to_string();
    if s.len() >= 6 && s[..6].eq_ignore_ascii_case("title:") {
        s = s[6..].to_string();
    }
    // JS: replace(/^["']|["']$/g, "") — satu quote pembuka dan/atau penutup.
    if s.starts_with('"') || s.starts_with('\'') {
        s.remove(0);
    }
    if s.ends_with('"') || s.ends_with('\'') {
        s.pop();
    }
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_end_matches(['.', ',', ';'])
        .trim()
        .to_string()
}

/// `generateTitleFromPrompt` — baris pertama bermakna, maks 48 char,
/// potong di word boundary.
pub fn generate_title_from_prompt(prompt: &str) -> Option<String> {
    let line = prompt
        .split('\n')
        .map(str::trim)
        .find(|l| l.chars().count() > 2)?;
    let stripped = line.trim_start_matches(['/', '#', '!', '.', ',', '?', ' ', '\t']);
    let clean = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() < 2 {
        return None;
    }
    if clean.chars().count() <= 48 {
        return Some(
            clean
                .trim_end_matches(['.', ',', ';', ':', '!', '?', '—', '-'])
                .to_string(),
        );
    }
    let cut: String = clean.chars().take(48).collect();
    let base = match cut.rfind(' ') {
        // JS: space > 24 (indeks UTF-16; di sini indeks byte, cukup dekat
        // untuk teks yang didominasi ASCII/Indonesia)
        Some(space) if space > 24 => &cut[..space],
        _ => &cut,
    };
    Some(format!(
        "{}…",
        base.trim_end_matches([' ', ',', '.', ';', ':', '!', '?', '—', '-'])
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-engine-test-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn uuid_shape_and_validation() {
        let id = random_uuid();
        assert!(is_uuid(&id), "{id}");
        assert_eq!(&id[14..15], "4");
        assert!(!is_uuid("bukan-uuid"));
        assert!(!is_uuid("sessions.meta"));
    }

    #[test]
    fn save_load_roundtrip_and_trim() {
        let dir = temp_dir("session");
        let store = SessionStore::new(dir.join("memory"));
        let id = random_uuid();
        let msgs: Vec<StoredMessage> = (0..600)
            .map(|i| StoredMessage::user(format!("pesan {i}")))
            .collect();
        store.save_session(&id, &msgs).unwrap();
        let loaded = store.load_session(&id);
        assert_eq!(loaded.len(), MAX_MESSAGES_PER_SESSION);
        assert_eq!(loaded[0].content, "pesan 100");
        // Format file sama dengan JS: array JSON {role, content}
        let raw = std::fs::read_to_string(dir.join(format!("memory/{id}.json"))).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v[0]["role"], "user");
        // Sesi tak dikenal → kosong, bukan error
        assert!(store.load_session("tidak-ada").is_empty());
    }

    #[test]
    fn extra_fields_preserved() {
        let dir = temp_dir("extra");
        let store = SessionStore::new(dir.join("memory"));
        let id = random_uuid();
        std::fs::write(
            dir.join(format!("memory/{id}.json")),
            r#"[{"role":"user","content":"halo","timestamp":123}]"#,
        )
        .unwrap();
        let loaded = store.load_session(&id);
        assert_eq!(loaded[0].extra["timestamp"], 123);
    }

    #[test]
    fn create_list_rename_delete_touch() {
        let dir = temp_dir("crud");
        let store = SessionStore::new(dir.join("memory"));
        let a = store.create_session(Some("Sesi A")).unwrap();
        let b = store.create_session(None).unwrap();
        assert!(b.name.starts_with("Sesi "));
        store
            .save_session(&a.id, &[StoredMessage::user("hai")])
            .unwrap();
        let list = store.list_sessions();
        assert_eq!(list.len(), 2);
        assert_eq!(list.iter().find(|s| s.id == a.id).unwrap().message_count, 1);

        let renamed = store.rename_session(&a.id, "Judul Baru").unwrap();
        assert_eq!(renamed.source.as_deref(), Some("user"));
        assert!(store.rename_session("bukan", "x").is_err());
        assert!(store.rename_session(&a.id, "  ").is_err());

        // touch tidak menimpa judul user, tapi memberi judul sesi default
        store.touch_session(&a.id, Some("prompt pertama yang panjang"));
        assert_eq!(store.get_session(&a.id).unwrap().name, "Judul Baru");
        store.touch_session(&b.id, Some("buatkan script backup database"));
        assert_eq!(
            store.get_session(&b.id).unwrap().name,
            "buatkan script backup database"
        );
        assert_eq!(
            store.session_meta(&b.id).unwrap().source.as_deref(),
            Some("derived")
        );

        // file background ikut terhapus
        std::fs::write(dir.join(format!("memory/{}_bg_1.json", a.id)), "[]").unwrap();
        let deleted = store.delete_session(&a.id).unwrap();
        assert_eq!(deleted, 2);
        assert!(store.get_session(&a.id).is_none());
        assert_eq!(store.list_sessions().len(), 1);
    }

    #[test]
    fn title_from_prompt_rules() {
        assert_eq!(generate_title_from_prompt(""), None);
        assert_eq!(generate_title_from_prompt("ab"), None);
        assert_eq!(
            generate_title_from_prompt("# Halo dunia ini judul."),
            Some("Halo dunia ini judul".to_string())
        );
        assert_eq!(
            generate_title_from_prompt("\n\n  baris kedua yang bermakna\nlainnya"),
            Some("baris kedua yang bermakna".to_string())
        );
        let long = "kata ".repeat(30);
        let title = generate_title_from_prompt(&long).unwrap();
        assert!(title.ends_with('…'));
        assert!(title.chars().count() <= 49);
    }

    #[test]
    fn set_title_llm_provenance_guard() {
        let dir = temp_dir("title");
        let store = SessionStore::new(dir.join("memory"));
        let s = store.create_session(None).unwrap();
        assert!(store.set_title_llm(&s.id, "\"Judul Dari LLM.\""));
        let meta = store.session_meta(&s.id).unwrap();
        assert_eq!(meta.name, "Judul Dari LLM");
        assert_eq!(meta.source.as_deref(), Some("llm"));
        // sama → tidak menulis ulang
        assert!(!store.set_title_llm(&s.id, "Judul Dari LLM"));
        // rename user → LLM tidak boleh menimpa
        store.rename_session(&s.id, "Punya User").unwrap();
        assert!(!store.set_title_llm(&s.id, "Judul Lain Sekali"));
        assert_eq!(store.session_meta(&s.id).unwrap().name, "Punya User");
    }
}
