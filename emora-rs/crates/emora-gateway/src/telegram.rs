//! Telegram — port `gateway/telegram/*` tanpa Telegraf: Bot API langsung
//! via reqwest, long polling getUpdates (timeout 30, drop pending),
//! formatter Markdown legacy, approval inline keyboard, file masuk/keluar,
//! group manager/command.
//!
//! Perbaikan bug JS: balasan di-chunk 4096 (JS gagal total >4096),
//! allowlist teks mengecek chat **atau** user (grup tidak selalu tertolak),
//! `/cmd@botname` dikenali, status running akurat setelah stop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Value};

use emora_engine::BoxFuture;

use crate::config::PlatformConfig;
use crate::handler::{
    build_media_prompt, handle_core_command, read_text_for_prompt, ChatHandler, CommandOutcome,
    CoreOutcome, TurnUi,
};
use crate::session::{split_message, SessionContext};

pub const TELEGRAM_LIMIT: usize = 4096;
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

// ── Formatter (formatter.js, urutan regex persis) ───────────────────────────

pub fn format_telegram_message(text: &str) -> String {
    if text.is_empty() {
        return text.to_string();
    }
    let mut out = text.to_string();
    let subs: &[(&str, &str)] = &[
        (r"(?im)^### (.+)$", "🔹 *$1*"),
        (r"(?im)^## (.+)$", "🔸 *$1*"),
        (r"(?im)^# (.+)$", "🎯 *$1*"),
        (r"\*\*(.+?)\*\*", "*$1*"),
        (r"\[([^\]]+)\]\(([^)]+)\)", "$1 ($2)"),
        (r"~~(.+?)~~", "~$1~"),
        (r"(?m)^> ?(.+)$", "💬 _${1}_"),
        (r"(?m)^\s*[-*+] (.+)$", "• $1"),
        (r"(?m)^[-*_]{3,}$", "━━━━━━━━━━━━━━━━━━━━"),
    ];
    for (pat, rep) in subs {
        out = Regex::new(pat).unwrap().replace_all(&out, *rep).to_string();
    }
    out
}

// ── Bot API client ──────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct BotApi {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl BotApi {
    pub fn new(token: &str) -> Self {
        let base = std::env::var("EMORA_TELEGRAM_API_BASE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://api.telegram.org".into());
        BotApi {
            http: reqwest::Client::new(),
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
        }
    }

    pub fn with_base(token: &str, base: &str) -> Self {
        BotApi {
            http: reqwest::Client::new(),
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
        }
    }

    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{}", self.base, self.token, method)
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let resp = self
            .http
            .post(self.url(method))
            .json(&params)
            .send()
            .await
            .map_err(|e| redact(&e.to_string()))?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("Telegram API {method}: respons tidak valid ({e})"))?;
        if body.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(body.get("result").cloned().unwrap_or(Value::Null))
        } else {
            Err(body
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("Telegram API error")
                .to_string())
        }
    }

    pub async fn get_me(&self) -> Result<Value, String> {
        self.call("getMe", json!({})).await
    }

    pub async fn get_updates(&self, offset: i64, timeout_secs: u64) -> Result<Vec<Value>, String> {
        let result = self
            .call(
                "getUpdates",
                json!({"offset": offset, "timeout": timeout_secs, "limit": 100}),
            )
            .await?;
        Ok(result.as_array().cloned().unwrap_or_default())
    }

    pub async fn send_message(
        &self,
        chat_id: &str,
        text: &str,
        parse_mode: Option<&str>,
        reply_markup: Option<Value>,
    ) -> Result<Value, String> {
        let mut params = json!({"chat_id": chat_id_value(chat_id), "text": text});
        if let Some(pm) = parse_mode {
            params["parse_mode"] = json!(pm);
        }
        if let Some(rm) = reply_markup {
            params["reply_markup"] = rm;
        }
        self.call("sendMessage", params).await
    }

    /// sendSafeMessage: Markdown legacy, fallback plain, chunk 4096.
    pub async fn send_safe(&self, chat_id: &str, text: &str) -> Result<(), String> {
        let text = if text.trim().is_empty() {
            "⚠️ _Agent tidak menghasilkan balasan untuk pesan ini. Coba tanya ulang ya._"
        } else {
            text
        };
        for chunk in split_message(text, TELEGRAM_LIMIT) {
            match self
                .send_message(chat_id, &chunk, Some("Markdown"), None)
                .await
            {
                Ok(_) => {}
                Err(_) => {
                    eprintln!("\n[TELEGRAM] Format Markdown tidak valid, beralih ke teks mentah.");
                    self.send_message(chat_id, &chunk, None, None).await?;
                }
            }
        }
        Ok(())
    }

    pub async fn edit_message_text(
        &self,
        chat_id: &str,
        message_id: i64,
        text: &str,
    ) -> Result<Value, String> {
        self.call(
            "editMessageText",
            json!({"chat_id": chat_id_value(chat_id), "message_id": message_id, "text": text}),
        )
        .await
    }

    pub async fn send_chat_action(&self, chat_id: &str, action: &str) {
        let _ = self
            .call(
                "sendChatAction",
                json!({"chat_id": chat_id_value(chat_id), "action": action}),
            )
            .await;
    }

    pub async fn get_file_path(&self, file_id: &str) -> Result<String, String> {
        let result = self.call("getFile", json!({"file_id": file_id})).await?;
        result
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| "file_path tidak ada di respons getFile".into())
    }

    pub async fn download_file(&self, file_path: &str) -> Result<Vec<u8>, String> {
        let url = format!("{}/file/bot{}/{}", self.base, self.token, file_path);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| redact(&e.to_string()))?;
        if !resp.status().is_success() {
            return Err(format!(
                "HTTP {}: {}",
                resp.status().as_u16(),
                resp.status()
            ));
        }
        if let Some(len) = resp.content_length() {
            if len > MAX_FILE_BYTES {
                return Err(format!(
                    "File terlalu besar: {:.2}MB (max: 50MB)",
                    len as f64 / 1024.0 / 1024.0
                ));
            }
        }
        let bytes = resp.bytes().await.map_err(|e| redact(&e.to_string()))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!(
                "File terlalu besar: {:.2}MB (max: 50MB)",
                bytes.len() as f64 / 1024.0 / 1024.0
            ));
        }
        Ok(bytes.to_vec())
    }

    /// sendFile sender.js: foto untuk ekstensi gambar, selain itu dokumen.
    pub async fn send_file(&self, chat_id: &str, path: &Path, caption: &str) -> String {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let Ok(meta) = std::fs::metadata(path) else {
            return format!("❌ File tidak ditemukan: {}", path.display());
        };
        if meta.len() == 0 {
            return format!("❌ File kosong (0 byte): {file_name}");
        }
        if meta.len() > MAX_FILE_BYTES {
            return format!(
                "❌ Ukuran file {:.2} MB melebihi batas 50 MB Telegram.",
                meta.len() as f64 / 1024.0 / 1024.0
            );
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let is_photo = matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp");
        let caption = if caption.is_empty() {
            format!("📎 *File:* `{file_name}`")
        } else {
            caption.to_string()
        };
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => return format!("❌ Gagal mengirim file: {e}"),
        };
        let part = reqwest::multipart::Part::bytes(bytes).file_name(file_name.clone());
        let form = reqwest::multipart::Form::new()
            .text("chat_id", chat_id.to_string())
            .text("caption", caption)
            .text("parse_mode", "Markdown")
            .part(if is_photo { "photo" } else { "document" }, part);
        let method = if is_photo {
            "sendPhoto"
        } else {
            "sendDocument"
        };
        match self
            .http
            .post(self.url(method))
            .multipart(form)
            .send()
            .await
        {
            Ok(resp) => {
                let body: Value = resp.json().await.unwrap_or(Value::Null);
                if body.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                    format!("✅ File '{file_name}' berhasil dikirim ke pengguna.")
                } else {
                    format!(
                        "❌ Gagal mengirim file: {}",
                        body.get("description")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Telegram API error")
                    )
                }
            }
            Err(e) => format!("❌ Gagal mengirim file: {}", redact(&e.to_string())),
        }
    }
}

fn chat_id_value(chat_id: &str) -> Value {
    chat_id
        .parse::<i64>()
        .map(Value::from)
        .unwrap_or_else(|_| json!(chat_id))
}

fn redact(s: &str) -> String {
    Regex::new(r"bot\d+:[^/\s]+")
        .unwrap()
        .replace_all(s, "bot:***")
        .to_string()
}

// ── Channel ─────────────────────────────────────────────────────────────────

pub struct TelegramChannel {
    cfg: PlatformConfig,
    handler: Arc<ChatHandler>,
    api: BotApi,
    running: AtomicBool,
    bot_id: Mutex<Option<i64>>,
    member_cache: Mutex<HashMap<String, (u64, Option<Value>)>>,
    approval_msgs: Mutex<HashMap<String, (String, i64, String)>>, // nonce -> (chat,msg,content)
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

const HELP: &str = "⎔ *Perintah EMORA (Telegram)*\n\n*Gateway:* `/status` `/stop` `/mode <safe|autonomous>` `/cron ...`\n*Sesi:* `/new` `/sesi [id]` `/clear` `/sesilist` `/sesiinfo <id>` `/sesidel <id>`\n*Plugin & Artifact:* `/plugin list|disable|enable|reload|install` `/artifact list|get|delete`\n*Skill:* `/learn <nama>` (susun skill baru dari sesi ini) · `/<nama_skill_atau_command>` (jalankan skill/command apa pun — bawaan atau dari plugin — langsung)\n\nKetik pesan biasa untuk ngobrol dengan EMORA.";

impl TelegramChannel {
    pub fn new(cfg: PlatformConfig, handler: Arc<ChatHandler>) -> Arc<Self> {
        let token = if cfg.token.is_empty() {
            handler
                .deps
                .env_get("TELEGRAM_TOKEN_BOT")
                .unwrap_or_default()
        } else {
            cfg.token.clone()
        };
        Arc::new(TelegramChannel {
            api: BotApi::new(&token),
            cfg,
            handler,
            running: AtomicBool::new(false),
            bot_id: Mutex::new(None),
            member_cache: Mutex::new(HashMap::new()),
            approval_msgs: Mutex::new(HashMap::new()),
            task: Mutex::new(None),
        })
    }

    fn allowed_ids(&self) -> Vec<String> {
        let mut ids = self.cfg.allowed_users();
        if ids.is_empty() {
            if let Some(raw) = self.handler.deps.env_get("TELEGRAM_ALLOWED_IDS") {
                ids = raw
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        }
        ids
    }

    fn is_allowed(&self, chat_id: &str, user_id: Option<&str>) -> bool {
        let allowed = self.allowed_ids();
        if allowed.is_empty() {
            let owner = self
                .handler
                .deps
                .env_get("TELEGRAM_OWNER_ID")
                .unwrap_or_default();
            return !owner.is_empty() && (user_id == Some(owner.as_str()) || chat_id == owner);
        }
        allowed.iter().any(|id| id == chat_id)
            || user_id
                .map(|u| allowed.iter().any(|id| id == u))
                .unwrap_or(false)
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.api.token.is_empty() {
            return Err("Gagal start Telegram bot — cek TELEGRAM_TOKEN_BOT.".into());
        }
        let me = self.api.get_me().await?;
        *self.bot_id.lock().unwrap() = me.get("id").and_then(|v| v.as_i64());
        let _ = self
            .api
            .call("deleteWebhook", json!({"drop_pending_updates": true}))
            .await;
        self.register_hub();
        self.running.store(true, Ordering::SeqCst);
        let channel = self.clone();
        let task = tokio::spawn(async move {
            channel.poll_loop().await;
        });
        *self.task.lock().unwrap() = Some(task);
        println!("📡 [TELEGRAM] Gateway aktif.");
        Ok(())
    }

    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
        self.handler.hub.unregister("telegram");
    }

    pub fn status(&self) -> (bool, String) {
        let running = self.running.load(Ordering::SeqCst);
        (
            running,
            if running {
                format!("{} sesi tercatat", self.handler.sessions.len())
            } else {
                "belum dijalankan".into()
            },
        )
    }

    pub async fn send_text(&self, chat_id: &str, text: &str) -> Result<(), String> {
        for chunk in split_message(text, TELEGRAM_LIMIT) {
            self.api.send_message(chat_id, &chunk, None, None).await?;
        }
        Ok(())
    }

    fn register_hub(self: &Arc<Self>) {
        let hub = &self.handler.hub;
        hub.register_session_map("telegram", self.handler.sessions.clone());
        let ch = self.clone();
        hub.register_text_sender(
            "telegram",
            Arc::new(move |chat_id, text| {
                let ch = ch.clone();
                Box::pin(async move { ch.send_text(&chat_id, &text).await })
            }),
        );
        let ch = self.clone();
        hub.register_file_sender(
            "telegram",
            Arc::new(move |chat_id, path, caption| {
                let ch = ch.clone();
                Box::pin(async move {
                    ch.api
                        .send_file(&chat_id, &path, caption.as_deref().unwrap_or(""))
                        .await
                })
            }),
        );
        let ch = self.clone();
        hub.register_group_handler(
            "telegram",
            Arc::new(move |session_id, command| {
                let ch = ch.clone();
                Box::pin(async move { ch.group_command(&session_id, &command).await })
            }),
        );
    }

    async fn poll_loop(self: Arc<Self>) {
        let mut offset: i64 = 0;
        let mut failures = 0u32;
        while self.running.load(Ordering::SeqCst) {
            match self.api.get_updates(offset, 30).await {
                Ok(updates) => {
                    failures = 0;
                    for update in updates {
                        if let Some(id) = update.get("update_id").and_then(|v| v.as_i64()) {
                            offset = offset.max(id + 1);
                        }
                        let ch = self.clone();
                        tokio::spawn(async move {
                            ch.handle_update(update).await;
                        });
                    }
                }
                Err(e) => {
                    if !self.running.load(Ordering::SeqCst) {
                        break;
                    }
                    failures += 1;
                    eprintln!("[TELEGRAM LAUNCH ERROR] {e}");
                    let delay = (5 * failures.min(6)) as u64;
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                }
            }
        }
    }

    async fn handle_update(self: Arc<Self>, update: Value) {
        if let Some(cb) = update.get("callback_query") {
            self.handle_callback(cb.clone()).await;
            return;
        }
        let Some(msg) = update.get("message") else {
            return;
        };
        let chat = msg.get("chat").cloned().unwrap_or(Value::Null);
        let chat_id = chat
            .get("id")
            .map(|v| v.to_string().trim_matches('"').to_string())
            .unwrap_or_default();
        let user_id = msg
            .get("from")
            .and_then(|f| f.get("id"))
            .map(|v| v.to_string());
        if let Some(text) = msg.get("text").and_then(|v| v.as_str()) {
            if !self.is_allowed(&chat_id, user_id.as_deref()) {
                println!("[TG BLOCKED] {chat_id}");
                return;
            }
            self.handle_text(msg.clone(), &chat_id, user_id.as_deref(), text.to_string())
                .await;
            return;
        }
        for kind in ["document", "photo", "video", "audio", "voice"] {
            if msg.get(kind).is_some() {
                if !self.is_allowed(&chat_id, user_id.as_deref()) {
                    return;
                }
                self.handle_file(msg.clone(), &chat_id, user_id.as_deref(), kind)
                    .await;
                return;
            }
        }
    }

    fn ui_for(self: &Arc<Self>, chat_id: &str) -> TurnUi {
        let ch = self.clone();
        let chat = chat_id.to_string();
        let send = Arc::new(move |text: String| {
            let ch = ch.clone();
            let chat = chat.clone();
            Box::pin(async move { ch.api.send_safe(&chat, &text).await })
                as BoxFuture<'static, Result<(), String>>
        });
        let ch2 = self.clone();
        let chat2 = chat_id.to_string();
        TurnUi {
            send,
            approval: Arc::new(move |content, nonce| {
                let ch = ch2.clone();
                let chat = chat2.clone();
                Box::pin(async move {
                    let keyboard = json!({"inline_keyboard": [[
                        {"text": "✔ Approve", "callback_data": format!("emora_approve:{nonce}")},
                        {"text": "✘ Deny", "callback_data": format!("emora_deny:{nonce}")}
                    ]]});
                    match ch
                        .api
                        .send_message(&chat, &content, Some("Markdown"), Some(keyboard))
                        .await
                    {
                        Ok(sent) => {
                            if let Some(mid) = sent.get("message_id").and_then(|v| v.as_i64()) {
                                ch.approval_msgs
                                    .lock()
                                    .unwrap()
                                    .insert(nonce, (chat, mid, content));
                            }
                        }
                        Err(_) => {
                            let _ = ch
                                .api
                                .send_message(
                                    &chat,
                                    &format!("{content}\n\n(Balas /yes atau /no)"),
                                    None,
                                    None,
                                )
                                .await;
                        }
                    }
                })
            }),
            progress: Arc::new(|_| Box::pin(async {})),
        }
    }

    async fn handle_callback(&self, cb: Value) {
        let data = cb.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let (action, nonce) = match data.split_once(':') {
            Some((a, n)) => (a, Some(n.to_string())),
            None => (data, None),
        };
        let chat_id = cb
            .pointer("/message/chat/id")
            .map(|v| v.to_string())
            .unwrap_or_default();
        let user_id = cb.pointer("/from/id").map(|v| v.to_string());
        let approved = action == "emora_approve";
        if action != "emora_approve" && action != "emora_deny" {
            return;
        }
        // Hanya pengirim turn aktif yang boleh (bila diketahui).
        if let (Some(active), Some(user)) = (
            self.handler.turns.get_active_user_id(&chat_id),
            user_id.as_deref(),
        ) {
            if active != user {
                let _ = self
                    .api
                    .call(
                        "answerCallbackQuery",
                        json!({"callback_query_id": cb.get("id"), "text": if approved {
                            "Hanya pengirim pesan asli yang bisa approve."
                        } else {
                            "Hanya pengirim pesan asli yang bisa deny."
                        }}),
                    )
                    .await;
                return;
            }
        }
        match self
            .handler
            .approvals
            .resolve(&chat_id, nonce.as_deref(), approved)
        {
            Some(content) => {
                if let Some(n) = &nonce {
                    let stored = self.approval_msgs.lock().unwrap().remove(n);
                    if let Some((chat, mid, _)) = stored {
                        let _ = self
                            .api
                            .edit_message_text(
                                &chat,
                                mid,
                                &format!(
                                    "{content}\n\n{}",
                                    if approved {
                                        "✔ Disetujui"
                                    } else {
                                        "✘ Ditolak"
                                    }
                                ),
                            )
                            .await;
                    }
                }
                let _ = self
                    .api
                    .call(
                        "answerCallbackQuery",
                        json!({"callback_query_id": cb.get("id"), "text": if approved { "Disetujui." } else { "Ditolak." }}),
                    )
                    .await;
            }
            None => {
                let _ = self
                    .api
                    .call(
                        "answerCallbackQuery",
                        json!({"callback_query_id": cb.get("id"), "text": "Sudah kadaluarsa."}),
                    )
                    .await;
            }
        }
    }

    async fn build_context(&self, msg: &Value, chat_id: &str, session_id: &str) -> String {
        let chat = msg.get("chat").cloned().unwrap_or(Value::Null);
        let chat_type = chat
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("private");
        let from = msg.get("from").cloned().unwrap_or(Value::Null);
        let sender_id = from.get("id").map(|v| v.to_string()).unwrap_or_default();
        let sender_name = from
            .get("username")
            .and_then(|v| v.as_str())
            .map(|u| format!("@{u}"))
            .unwrap_or_else(|| {
                let first = from
                    .get("first_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let last = from.get("last_name").and_then(|v| v.as_str()).unwrap_or("");
                let name = format!("{first} {last}").trim().to_string();
                if name.is_empty() {
                    format!("id:{sender_id}")
                } else {
                    name
                }
            });
        let is_group = chat_type != "private";
        let (mut sender_admin, mut bot_admin) = (None, None);
        if is_group {
            sender_admin = self.member_is_admin(chat_id, &sender_id).await;
            let bot_id = *self.bot_id.lock().unwrap();
            if let Some(bot_id) = bot_id {
                bot_admin = self.member_is_admin(chat_id, &bot_id.to_string()).await;
            }
        }
        let ctx = SessionContext {
            platform: "telegram".into(),
            chat_id: chat_id.to_string(),
            chat_type: if is_group { "group" } else { "private" }.into(),
            chat_title: chat
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            sender_id,
            sender_name,
            sender_is_admin: sender_admin,
            bot_is_admin: bot_admin,
            reply_to: None,
        };
        self.handler.hub.contexts.set(session_id, ctx.clone());
        crate::session::build_context_header(&ctx)
    }

    async fn member_is_admin(&self, chat_id: &str, user_id: &str) -> Option<bool> {
        let key = format!("{chat_id}:{user_id}");
        {
            let cache = self.member_cache.lock().unwrap();
            if let Some((at, member)) = cache.get(&key) {
                if crate::session::now_ms().saturating_sub(*at) < 5 * 60 * 1000 {
                    return member.as_ref().map(is_admin_status);
                }
            }
        }
        let member = self
            .api
            .call(
                "getChatMember",
                json!({"chat_id": chat_id_value(chat_id), "user_id": user_id.parse::<i64>().unwrap_or(0)}),
            )
            .await
            .ok();
        let result = member.as_ref().map(is_admin_status);
        self.member_cache
            .lock()
            .unwrap()
            .insert(key, (crate::session::now_ms(), member));
        result
    }

    async fn handle_text(
        self: Arc<Self>,
        msg: Value,
        chat_id: &str,
        user_id: Option<&str>,
        text: String,
    ) {
        let handler = &self.handler;
        let mut session_id = handler.session_for(chat_id);
        // /cmd@botname → /cmd
        let text = normalize_bot_command(&text);
        match handler.gateway_command(chat_id, user_id, &text, true) {
            CommandOutcome::Reply(reply) => {
                if !reply.is_empty() {
                    let _ = self.api.send_safe(chat_id, &reply).await;
                }
                return;
            }
            CommandOutcome::NotCommand => {}
        }
        match handle_core_command(&handler.deps, &mut session_id, &text).await {
            CoreOutcome::Exit => {
                let _ = self
                    .api
                    .send_safe(
                        chat_id,
                        "❌ Command /exit tidak dapat digunakan di Telegram.",
                    )
                    .await;
                return;
            }
            CoreOutcome::Help => {
                let _ = self.api.send_safe(chat_id, HELP).await;
                return;
            }
            CoreOutcome::Reply(reply) => {
                handler.sessions.set(chat_id, &session_id);
                let _ = self
                    .api
                    .send_safe(
                        chat_id,
                        &format!("⚙️ *SISTEM*\n━━━━━━━━━━━━━━━━━━━━\n_{reply}_"),
                    )
                    .await;
                return;
            }
            CoreOutcome::NotCommand => {}
        }
        let header = self.build_context(&msg, chat_id, &session_id).await;
        let typing = self.spawn_typing(chat_id);
        handler
            .run_prompt(
                chat_id,
                user_id,
                &session_id,
                &format!("{header}{text}"),
                Arc::new(self.ui_for(chat_id)),
                telegram_approval_content,
                format_telegram_message,
                None,
                "⚠️ _Agent tidak menghasilkan balasan untuk pesan ini. Coba tanya ulang ya._",
            )
            .await;
        typing.abort();
    }

    fn spawn_typing(&self, chat_id: &str) -> tokio::task::JoinHandle<()> {
        let api = self.api.clone();
        let chat = chat_id.to_string();
        tokio::spawn(async move {
            loop {
                api.send_chat_action(&chat, "typing").await;
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
        })
    }

    async fn handle_file(
        self: Arc<Self>,
        msg: Value,
        chat_id: &str,
        user_id: Option<&str>,
        kind: &str,
    ) {
        let handler = &self.handler;
        let session_id = handler.session_for(chat_id);
        let (file_id, mime, orig_name) = extract_file(&msg, kind);
        let Some(file_id) = file_id else {
            let _ = self
                .api
                .send_safe(chat_id, "❌ File tidak terdeteksi.")
                .await;
            return;
        };
        let caption = msg
            .get("caption")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let typing = self.spawn_typing(chat_id);
        let downloaded = async {
            let file_path = self.api.get_file_path(&file_id).await?;
            let bytes = self.api.download_file(&file_path).await?;
            Ok::<_, String>((file_path, bytes))
        }
        .await;
        let (file_path, bytes) = match downloaded {
            Ok(v) => v,
            Err(e) => {
                typing.abort();
                let _ = self
                    .api
                    .send_safe(chat_id, &format!("❌ *Gagal Download {kind}*\n{e}"))
                    .await;
                return;
            }
        };
        let dir = handler.deps.root.join("downloads/telegram");
        let _ = std::fs::create_dir_all(&dir);
        let ext = file_path
            .rsplit('.')
            .next()
            .filter(|e| !e.contains('/'))
            .unwrap_or("bin")
            .to_string();
        let local_name = format!(
            "tg_{kind}_{}_{}.{ext}",
            crate::session::now_ms(),
            &emora_engine::random_uuid()[..8]
        );
        let local_path = dir.join(&local_name);
        if let Err(e) = std::fs::write(&local_path, &bytes) {
            typing.abort();
            let _ = self
                .api
                .send_safe(chat_id, &format!("❌ *Gagal Download {kind}*\n{e}"))
                .await;
            return;
        }
        let size_kb = bytes.len() as f64 / 1024.0;
        let display_name = orig_name.unwrap_or_else(|| {
            file_path
                .rsplit('/')
                .next()
                .unwrap_or(&local_name)
                .to_string()
        });
        let confirm = format!(
            "✅ *File Diterima*\n━━━━━━━━━━━━━━━━━━━━\n📁 Nama: {display_name}\n📊 Ukuran: {size_kb:.2}KB\n📂 Tipe: {mime}\n💾 Lokasi: {}\n\n{}\n\nSedang menganalisis...",
            local_path.display(),
            if caption.is_empty() {
                String::new()
            } else {
                format!("📝 Caption: {caption}")
            }
        );
        let _ = self.api.send_safe(chat_id, &confirm).await;
        let category = media_category(kind, &mime, &ext);
        let text_content = read_text_for_prompt(&local_path, &mime);
        let prompt = build_media_prompt(
            category,
            &display_name,
            size_kb,
            &caption,
            text_content.as_deref(),
        );
        let header = self.build_context(&msg, chat_id, &session_id).await;
        handler
            .run_prompt(
                chat_id,
                user_id,
                &session_id,
                &format!("{header}{prompt}"),
                Arc::new(self.ui_for(chat_id)),
                telegram_approval_content,
                format_telegram_message,
                None,
                "⚠️ _Agent tidak menghasilkan balasan untuk pesan ini. Coba tanya ulang ya._",
            )
            .await;
        typing.abort();
    }

    /// groupCommand.js Telegram.
    pub async fn group_command(&self, session_id: &str, command: &str) -> String {
        let Some(chat_id) = self.handler.sessions.chat_for_session(session_id) else {
            return "❌ Sesi Telegram tidak ditemukan. User belum memulai chat.".into();
        };
        if !self.running.load(Ordering::SeqCst) {
            return "❌ Telegram gateway tidak aktif.".into();
        }
        let ctx = self.handler.hub.contexts.get(session_id);
        if ctx.as_ref().map(|c| c.chat_type.as_str()) != Some("group") {
            return "❌ Perintah ini cuma berlaku di grup, bukan chat personal.".into();
        }
        let ctx = ctx.unwrap();
        let arg = |name: &str| -> Option<String> {
            Regex::new(&format!(r#"--{name}=["']?([^"'\s]+)["']?"#))
                .unwrap()
                .captures(command)
                .map(|c| c[1].to_string())
        };
        let action = command.split_whitespace().next().unwrap_or("");
        let bot_id = *self.bot_id.lock().unwrap();
        let bot_admin = async {
            match bot_id {
                Some(id) => self
                    .member_is_admin(&chat_id, &id.to_string())
                    .await
                    .unwrap_or(false),
                None => false,
            }
        };
        match action {
            "groupStatus" => format!(
                "📋 *Status Grup*\nNama: {}\nStatus bot: {}\nPengirim ({}): {}",
                ctx.chat_title.as_deref().unwrap_or("(tanpa nama)"),
                if ctx.bot_is_admin == Some(true) {
                    "✅ Admin"
                } else {
                    "👤 Member biasa"
                },
                ctx.sender_name,
                if ctx.sender_is_admin == Some(true) {
                    "✅ Admin"
                } else {
                    "👤 Member biasa"
                }
            ),
            "groupListAdmins" => match self.list_admins(&chat_id).await {
                Ok(admins) if !admins.is_empty() => format!(
                    "👑 *Daftar Admin*\n{}",
                    admins
                        .iter()
                        .map(|(label, owner)| format!(
                            "- {label}{}",
                            if *owner { " (owner)" } else { "" }
                        ))
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
                Ok(_) => "Tidak ada admin terdeteksi.".into(),
                Err(e) => format!("❌ Error perintah grup Telegram: {e}"),
            },
            "groupListMembers" => {
                let total = self
                    .api
                    .call(
                        "getChatMemberCount",
                        json!({"chat_id": chat_id_value(&chat_id)}),
                    )
                    .await
                    .ok()
                    .and_then(|v| v.as_i64());
                let admins = self.list_admins(&chat_id).await.unwrap_or_default();
                format!(
                    "👥 *Info Member*\nTotal member: {}\n\nAdmin:\n{}\n\n_Telegram Bot API tidak mengizinkan bot mengambil daftar lengkap semua member (hanya admin yang bisa di-list). Untuk cek member non-admin tertentu, butuh user ID atau username-nya secara eksplisit._",
                    total.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                    admins
                        .iter()
                        .map(|(label, owner)| format!(
                            "- {label}{}",
                            if *owner { " (owner)" } else { "" }
                        ))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            }
            "groupKick" | "groupPromote" | "groupDemote" => {
                let Some(user_id) = arg("userId") else {
                    return format!(
                        "❌ Format salah. Gunakan: {action} --userId=\"123456789\""
                    );
                };
                if !bot_admin.await {
                    return format!(
                        "❌ Bot bukan admin di grup ini, gak bisa {}.",
                        match action {
                            "groupKick" => "kick member",
                            "groupPromote" => "mengangkat admin",
                            _ => "menurunkan admin",
                        }
                    );
                }
                let uid: i64 = user_id.parse().unwrap_or(0);
                let result = match action {
                    "groupKick" => {
                        let r = self
                            .api
                            .call(
                                "banChatMember",
                                json!({"chat_id": chat_id_value(&chat_id), "user_id": uid}),
                            )
                            .await;
                        if r.is_ok() {
                            let _ = self
                                .api
                                .call(
                                    "unbanChatMember",
                                    json!({"chat_id": chat_id_value(&chat_id), "user_id": uid, "only_if_banned": true}),
                                )
                                .await;
                        }
                        r
                    }
                    "groupPromote" => {
                        self.api
                            .call(
                                "promoteChatMember",
                                json!({"chat_id": chat_id_value(&chat_id), "user_id": uid,
                                    "can_change_info": false, "can_delete_messages": true,
                                    "can_invite_users": true, "can_restrict_members": true,
                                    "can_pin_messages": true, "can_promote_members": false,
                                    "can_manage_chat": true, "can_manage_video_chats": false}),
                            )
                            .await
                    }
                    _ => {
                        self.api
                            .call(
                                "promoteChatMember",
                                json!({"chat_id": chat_id_value(&chat_id), "user_id": uid,
                                    "can_change_info": false, "can_delete_messages": false,
                                    "can_invite_users": false, "can_restrict_members": false,
                                    "can_pin_messages": false, "can_promote_members": false,
                                    "can_manage_chat": false, "can_manage_video_chats": false}),
                            )
                            .await
                    }
                };
                self.member_cache
                    .lock()
                    .unwrap()
                    .remove(&format!("{chat_id}:{user_id}"));
                match result {
                    Ok(_) => match action {
                        "groupKick" => {
                            format!("✅ User id:{user_id} berhasil dikeluarkan dari grup.")
                        }
                        "groupPromote" => {
                            format!("✅ User id:{user_id} sekarang jadi admin.")
                        }
                        _ => format!("✅ Status admin user id:{user_id} sudah dicabut."),
                    },
                    Err(e) => format!("❌ Error perintah grup Telegram: {e}"),
                }
            }
            "groupDeleteMessage" => {
                let Some(message_id) = arg("messageId") else {
                    return "❌ Format salah. Gunakan: groupDeleteMessage --messageId=\"456\""
                        .into();
                };
                if !bot_admin.await {
                    return "❌ Bot bukan admin di grup ini, gak bisa hapus pesan.".into();
                }
                match self
                    .api
                    .call(
                        "deleteMessage",
                        json!({"chat_id": chat_id_value(&chat_id), "message_id": message_id.parse::<i64>().unwrap_or(0)}),
                    )
                    .await
                {
                    Ok(_) => format!("✅ Pesan id:{message_id} berhasil dihapus."),
                    Err(e) => format!("❌ Error perintah grup Telegram: {e}"),
                }
            }
            "groupInviteLink" => {
                if !bot_admin.await {
                    return "❌ Bot bukan admin di grup ini, gak bisa generate invite link.".into();
                }
                match self
                    .api
                    .call(
                        "exportChatInviteLink",
                        json!({"chat_id": chat_id_value(&chat_id)}),
                    )
                    .await
                {
                    Ok(link) => format!(
                        "🔗 Invite link grup: {}\n\n_(Bot Telegram gak bisa nambah member langsung — share link ini ke orang yang mau diundang.)_",
                        link.as_str().unwrap_or("")
                    ),
                    Err(e) => format!("❌ Error perintah grup Telegram: {e}"),
                }
            }
            _ => "❌ Perintah grup tidak dikenal. Gunakan salah satu: groupStatus, groupListAdmins, groupListMembers, groupKick, groupPromote, groupDemote, groupDeleteMessage, groupInviteLink.".into(),
        }
    }

    async fn list_admins(&self, chat_id: &str) -> Result<Vec<(String, bool)>, String> {
        let result = self
            .api
            .call(
                "getChatAdministrators",
                json!({"chat_id": chat_id_value(chat_id)}),
            )
            .await?;
        Ok(result
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|m| {
                (
                    format_member_label(m),
                    m.get("status").and_then(|v| v.as_str()) == Some("creator"),
                )
            })
            .collect())
    }
}

fn is_admin_status(member: &Value) -> bool {
    matches!(
        member.get("status").and_then(|v| v.as_str()),
        Some("administrator") | Some("creator")
    )
}

fn format_member_label(member: &Value) -> String {
    let Some(user) = member.get("user") else {
        return "Tidak diketahui".into();
    };
    let first = user
        .get("first_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let last = user.get("last_name").and_then(|v| v.as_str()).unwrap_or("");
    let name = format!("{first} {last}").trim().to_string();
    let name = if name.is_empty() {
        "(tanpa nama)".to_string()
    } else {
        name
    };
    let username = user
        .get("username")
        .and_then(|v| v.as_str())
        .map(|u| format!(" (@{u})"))
        .unwrap_or_default();
    format!(
        "{name}{username} — id:{}",
        user.get("id").map(|v| v.to_string()).unwrap_or_default()
    )
}

fn normalize_bot_command(text: &str) -> String {
    let re = Regex::new(r"^(/[\w]+)@\w+").unwrap();
    re.replace(text, "$1").to_string()
}

fn telegram_approval_content(tool_name: &str, args: &Value) -> String {
    let mut pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| "{}".into());
    if pretty.chars().count() > 800 {
        pretty = pretty.chars().take(800).collect::<String>() + "\n…";
    }
    format!("⚠️ *EMORA minta izin jalankan tool:* `{tool_name}`\n```\n{pretty}\n```\nApprove?")
}

fn extract_file(msg: &Value, kind: &str) -> (Option<String>, String, Option<String>) {
    if kind == "photo" {
        let photos = msg.get("photo").and_then(|v| v.as_array());
        let last = photos.and_then(|a| a.last());
        return (
            last.and_then(|p| p.get("file_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string),
            "image/jpeg".into(),
            None,
        );
    }
    let obj = msg.get(kind).cloned().unwrap_or(Value::Null);
    (
        obj.get("file_id")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        obj.get("mime_type")
            .and_then(|v| v.as_str())
            .unwrap_or("application/octet-stream")
            .to_string(),
        obj.get("file_name")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    )
}

fn media_category(kind: &str, mime: &str, ext: &str) -> &'static str {
    match kind {
        "photo" => "image",
        "video" => "video",
        "audio" => "audio",
        "voice" => "voice",
        _ => {
            if mime == "application/pdf" || ext == "pdf" {
                "pdf"
            } else if mime.starts_with("image/") {
                "image"
            } else if mime.starts_with("video/") {
                "video"
            } else if mime.starts_with("audio/") {
                "audio"
            } else {
                "document"
            }
        }
    }
}

pub fn downloads_dir(root: &Path) -> PathBuf {
    root.join("downloads/telegram")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatter_rules() {
        let out =
            format_telegram_message("# Judul\n**tebal** dan [link](https://x.y)\n- item\n> kutip");
        assert!(out.contains("🎯 *Judul*"), "{out}");
        assert!(out.contains("*tebal*"));
        assert!(out.contains("link (https://x.y)"));
        assert!(out.contains("• item"));
        assert!(out.contains("💬 _kutip_"));
        assert_eq!(
            normalize_bot_command("/status@EmoraBot halo"),
            "/status halo"
        );
    }
}
