//! Session/turn state + presenter bersama — port `gateway/session.js`
//! (TurnStateManager), `gateway/sessionContext.js`, session-map per
//! channel (discord/matrix/slack), dan helper presenter yang identik
//! di ketiga adapter SDK (splitMessage/formatToolLine/approvalContent).
//!
//! Divergensi: session-map di `<root>/gateway/<platform>/session-map.json`
//! (JS relatif cwd); Telegram tetap `.emora/telegram-sessions.json` dan
//! WhatsApp kini ikut persisten (JS in-memory, hilang saat restart).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use emora_engine::{CancelToken, Mode};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct TurnState {
    mode: Mode,
    is_running: bool,
    cancel: Option<CancelToken>,
    last_active: u64,
    active_user_id: Option<String>,
}

/// `TurnStateManager` per platform.
pub struct TurnStateManager {
    #[allow(dead_code)]
    platform: String,
    chats: Mutex<HashMap<String, TurnState>>,
}

impl TurnStateManager {
    pub fn new(platform: &str) -> Self {
        TurnStateManager {
            platform: platform.to_string(),
            chats: Mutex::new(HashMap::new()),
        }
    }

    fn with<R>(&self, chat_id: &str, f: impl FnOnce(&mut TurnState) -> R) -> R {
        let mut map = self.chats.lock().unwrap();
        let st = map.entry(chat_id.to_string()).or_insert(TurnState {
            mode: Mode::Autonomous,
            is_running: false,
            cancel: None,
            last_active: now_ms(),
            active_user_id: None,
        });
        f(st)
    }

    pub fn get_mode(&self, chat_id: &str) -> Mode {
        self.with(chat_id, |st| st.mode)
    }

    pub fn set_mode(&self, chat_id: &str, mode: &str) -> Mode {
        self.with(chat_id, |st| {
            st.mode = if mode == "safe" {
                Mode::Safe
            } else {
                Mode::Autonomous
            };
            st.mode
        })
    }

    pub fn begin_turn(&self, chat_id: &str, user_id: Option<&str>) -> CancelToken {
        self.with(chat_id, |st| {
            st.is_running = true;
            st.active_user_id = user_id.map(str::to_string);
            let token = CancelToken::new();
            st.cancel = Some(token.clone());
            st.last_active = now_ms();
            token
        })
    }

    pub fn get_active_user_id(&self, chat_id: &str) -> Option<String> {
        self.chats
            .lock()
            .unwrap()
            .get(chat_id)
            .and_then(|st| st.active_user_id.clone())
    }

    pub fn end_turn(&self, chat_id: &str) {
        self.with(chat_id, |st| {
            st.is_running = false;
            st.cancel = None;
        });
    }

    pub fn is_running(&self, chat_id: &str) -> bool {
        self.with(chat_id, |st| st.is_running)
    }

    /// Abort turn aktif; true bila ada yang dihentikan.
    pub fn stop(&self, chat_id: &str) -> bool {
        self.with(chat_id, |st| match &st.cancel {
            Some(token) if st.is_running => {
                token.cancel();
                true
            }
            _ => false,
        })
    }

    pub fn touch(&self, chat_id: &str) {
        self.with(chat_id, |st| st.last_active = now_ms());
    }

    pub fn active_chat_count(&self) -> usize {
        self.chats.lock().unwrap().len()
    }

    pub fn cleanup_inactive(&self, max_idle_ms: u64) {
        let now = now_ms();
        self.chats
            .lock()
            .unwrap()
            .retain(|_, st| st.is_running || now.saturating_sub(st.last_active) <= max_idle_ms);
    }
}

pub fn mode_str(mode: Mode) -> &'static str {
    match mode {
        Mode::Safe => "safe",
        Mode::Plan => "plan",
        Mode::Autonomous => "autonomous",
    }
}

// ── Session map chatId → sessionId (persisten JSON) ─────────────────────────

pub struct SessionMap {
    path: PathBuf,
    map: Mutex<HashMap<String, String>>,
}

impl SessionMap {
    pub fn load(path: PathBuf) -> Self {
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashMap<String, String>>(&raw).ok())
            .unwrap_or_default();
        SessionMap {
            path,
            map: Mutex::new(map),
        }
    }

    fn persist(&self, map: &HashMap<String, String>) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(raw) = serde_json::to_string_pretty(map) {
            let _ = std::fs::write(&self.path, raw);
        }
    }

    /// Sesi chat ini; buat UUID baru + persist bila belum ada.
    pub fn session_for(&self, chat_id: &str) -> String {
        let mut map = self.map.lock().unwrap();
        if let Some(id) = map.get(chat_id) {
            return id.clone();
        }
        let id = emora_engine::random_uuid();
        map.insert(chat_id.to_string(), id.clone());
        self.persist(&map);
        id
    }

    pub fn get(&self, chat_id: &str) -> Option<String> {
        self.map.lock().unwrap().get(chat_id).cloned()
    }

    pub fn set(&self, chat_id: &str, session_id: &str) {
        let mut map = self.map.lock().unwrap();
        map.insert(chat_id.to_string(), session_id.to_string());
        self.persist(&map);
    }

    /// /reset: UUID baru (sesi lama tidak dihapus, seperti JS).
    pub fn reset(&self, chat_id: &str) -> String {
        let id = emora_engine::random_uuid();
        self.set(chat_id, &id);
        id
    }

    pub fn contains_chat(&self, chat_id: &str) -> bool {
        self.map.lock().unwrap().contains_key(chat_id)
    }

    /// Reverse lookup sessionId → chatId (sendFile/progress/bg task).
    pub fn chat_for_session(&self, session_id: &str) -> Option<String> {
        self.map
            .lock()
            .unwrap()
            .iter()
            .find(|(_, v)| v.as_str() == session_id)
            .map(|(k, _)| k.clone())
    }

    pub fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ── Session context (sessionContext.js) ─────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct SessionContext {
    pub platform: String,
    pub chat_id: String,
    pub chat_type: String, // "private" | "group"
    pub chat_title: Option<String>,
    pub sender_id: String,
    pub sender_name: String,
    pub sender_is_admin: Option<bool>,
    pub bot_is_admin: Option<bool>,
    /// (message_id, participant) pesan yang di-reply (WhatsApp).
    pub reply_to: Option<(String, Option<String>)>,
}

#[derive(Default)]
pub struct SessionContexts {
    map: Mutex<HashMap<String, SessionContext>>,
}

impl SessionContexts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, session_id: &str, ctx: SessionContext) {
        if session_id.is_empty() {
            return;
        }
        self.map.lock().unwrap().insert(session_id.to_string(), ctx);
    }

    pub fn get(&self, session_id: &str) -> Option<SessionContext> {
        self.map.lock().unwrap().get(session_id).cloned()
    }
}

/// `buildContextHeader(ctx)` persis JS.
pub fn build_context_header(ctx: &SessionContext) -> String {
    let platform = if ctx.platform == "whatsapp" {
        "WhatsApp"
    } else {
        "Telegram"
    };
    let sender = if ctx.sender_name.is_empty() {
        "user"
    } else {
        &ctx.sender_name
    };
    if ctx.chat_type != "group" {
        return format!("[EMORA-CTX] platform={platform} | chat=private | dari={sender}\n");
    }
    let title = match &ctx.chat_title {
        Some(t) if !t.is_empty() => format!("\"{t}\""),
        _ => "(tanpa nama)".to_string(),
    };
    let admin = |v: Option<bool>| match v {
        Some(true) => "admin",
        Some(false) => "member",
        None => "?",
    };
    format!(
        "[EMORA-CTX] platform={platform} | chat=group {title} | dari={sender}({}) | bot={}\n",
        admin(ctx.sender_is_admin),
        admin(ctx.bot_is_admin)
    )
}

// ── Presenter bersama ───────────────────────────────────────────────────────

/// `splitMessage(text, limit)` JS: potong di newline terakhir sebelum
/// limit bila tidak terlalu awal, else potong paksa; buang satu newline
/// awal sisa. Panjang dihitung per char (JS UTF-16 — divergensi kecil:
/// emoji tidak terbelah).
pub fn split_message(text: &str, limit: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut rest: &[char] = &chars;
    while rest.len() > limit {
        let window = &rest[..limit];
        let mut cut = window.iter().rposition(|c| *c == '\n').unwrap_or(limit);
        if (cut as f64) < limit as f64 * 0.5 {
            cut = limit;
        }
        out.push(rest[..cut].iter().collect());
        rest = &rest[cut..];
        if rest.first() == Some(&'\n') {
            rest = &rest[1..];
        }
    }
    if !rest.is_empty() {
        out.push(rest.iter().collect());
    }
    out
}

/// `formatToolLine(name, args, autoApproved)`.
pub fn format_tool_line(name: &str, args: &Value, auto_approved: bool) -> String {
    let mut line = format!("▸ `{name}`");
    if auto_approved {
        line += " _(auto-approved)_";
    }
    let args_json = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
    line += &format!(" {args_json}");
    if line.chars().count() > 120 {
        line = line.chars().take(117).collect::<String>() + "...";
    }
    line
}

/// `approvalContent(toolName, args)` discord presenter (args maks 1200).
pub fn approval_content(tool_name: &str, args: &Value) -> String {
    let mut pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| "{}".into());
    if pretty.chars().count() > 1200 {
        pretty = pretty.chars().take(1200).collect::<String>() + "\n…";
    }
    format!(
        "⚠️ **EMORA minta izin jalankan tool:** `{tool_name}`\n```json\n{pretty}\n```\nApprove?"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn turns_mode_stop_cleanup() {
        let t = TurnStateManager::new("telegram");
        assert_eq!(t.get_mode("1"), Mode::Autonomous);
        assert_eq!(t.set_mode("1", "safe"), Mode::Safe);
        assert_eq!(t.set_mode("1", "ngawur"), Mode::Autonomous);
        let token = t.begin_turn("1", Some("u1"));
        assert!(t.is_running("1"));
        assert_eq!(t.get_active_user_id("1").as_deref(), Some("u1"));
        assert!(t.stop("1"));
        assert!(token.is_cancelled());
        t.end_turn("1");
        assert!(!t.is_running("1"));
        assert!(!t.stop("1"));
        t.cleanup_inactive(0);
        // last_active baru saja → belum idle > 0ms? now-last bisa 0.
        assert!(t.active_chat_count() <= 1);
    }

    #[test]
    fn session_map_persists_and_reverse() {
        let dir = std::env::temp_dir().join(format!("emora-gw-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("gateway/discord/session-map.json");
        let map = SessionMap::load(path.clone());
        let id = map.session_for("chan1");
        assert_eq!(map.session_for("chan1"), id);
        assert_eq!(map.chat_for_session(&id).as_deref(), Some("chan1"));
        let map2 = SessionMap::load(path);
        assert_eq!(map2.get("chan1"), Some(id.clone()));
        let id2 = map2.reset("chan1");
        assert_ne!(id, id2);
    }

    #[test]
    fn context_header_formats() {
        let private = SessionContext {
            platform: "telegram".into(),
            chat_type: "private".into(),
            sender_name: "@budi".into(),
            ..Default::default()
        };
        assert_eq!(
            build_context_header(&private),
            "[EMORA-CTX] platform=Telegram | chat=private | dari=@budi\n"
        );
        let group = SessionContext {
            platform: "whatsapp".into(),
            chat_type: "group".into(),
            chat_title: Some("Keluarga".into()),
            sender_name: "Budi".into(),
            sender_is_admin: Some(true),
            bot_is_admin: Some(false),
            ..Default::default()
        };
        assert_eq!(
            build_context_header(&group),
            "[EMORA-CTX] platform=WhatsApp | chat=group \"Keluarga\" | dari=Budi(admin) | bot=member\n"
        );
    }

    #[test]
    fn split_and_presenter() {
        assert_eq!(split_message("halo", 1900), vec!["halo"]);
        let text = format!("{}\n{}", "a".repeat(100), "b".repeat(100));
        let parts = split_message(&text, 120);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].len(), 100);
        assert_eq!(parts[1].len(), 100);
        let long = "x".repeat(250);
        let parts = split_message(&long, 100);
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![100, 100, 50]
        );
        let line = format_tool_line("bash", &json!({"command": "ls"}), false);
        assert_eq!(line, "▸ `bash` {\"command\":\"ls\"}");
        assert!(approval_content("bash", &json!({"a": 1})).contains("Approve?"));
    }
}
