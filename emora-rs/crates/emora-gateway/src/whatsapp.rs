//! WhatsApp — logika handler Rust + sidecar Node Baileys
//! (`whatsapp_shim.mjs`, di-embed). Port jalur aktif JS
//! (main.js + handler.js), bukan whatsapp.js legacy yang orphan.
//!
//! Syarat runtime (divergensi terang-terangan): Node.js + paket
//! `@whiskeysockets/baileys` di node_modules EMORA. Tanpa itu channel
//! error jelas dan channel lain tetap jalan. Pairing code, auth
//! `<root>/session`, lock `<root>/wa.lock`, media `<root>/downloads/whatsapp`.
//!
//! Perbaikan bug JS: group command & sendFile benar-benar terhubung
//! (JS mengimpor modul orphan/fungsi tak ter-@export), allowlist membaca
//! config `allowedUsers` + env, sesi persisten, semua pesan batch
//! diproses, balasan di-chunk 4000.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

use emora_engine::BoxFuture;

use crate::config::PlatformConfig;
use crate::handler::{
    build_media_prompt, handle_core_command, read_text_for_prompt, ChatHandler, CommandOutcome,
    CoreOutcome, TurnUi,
};
use crate::session::{build_context_header, split_message, SessionContext};

pub const WA_LIMIT: usize = 4000;
const MAX_DOC_BYTES: u64 = 64 * 1024 * 1024;
const SHIM: &str = include_str!("whatsapp_shim.mjs");

const HELP: &str = "⎔ *Perintah EMORA (WhatsApp)*\n\n*Gateway:* `/status` `/stop` `/mode <safe|autonomous>` `/cron ...`\n*Sesi:* `/new` `/sesi [id]` `/clear` `/sesilist` `/sesiinfo <id>` `/sesidel <id>`\n*Plugin & Artifact:* `/plugin list|disable|enable|reload|install` `/artifact list|get|delete`\n*Skill:* `/learn <nama>` · `/<nama_skill_atau_command>`\n\nKetik pesan biasa untuk ngobrol dengan EMORA.";

/// `formatWhatsAppMessage` formatter.js persis.
pub fn format_whatsapp_message(text: &str) -> String {
    if text.is_empty() {
        return text.to_string();
    }
    let subs: &[(&str, &str)] = &[
        (r"(?im)^### (.+)$", "🔹 *$1*"),
        (r"(?im)^## (.+)$", "🔸 *$1*"),
        (r"(?im)^# (.+)$", "🎯 *$1*"),
        (r"\*\*(.+?)\*\*", "*$1*"),
        (r"(?m)^> ?(.+)$", "💬 _${1}_"),
        (r"(?m)^- (.+)$", "• $1"),
    ];
    let mut out = text.to_string();
    for (pat, rep) in subs {
        out = Regex::new(pat).unwrap().replace_all(&out, *rep).to_string();
    }
    out
}

fn wa_approval_content(tool_name: &str, args: &Value) -> String {
    let mut pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| "{}".into());
    if pretty.chars().count() > 800 {
        pretty = pretty.chars().take(800).collect::<String>() + "\n…";
    }
    format!("⚠️ *EMORA minta izin jalankan tool:* {tool_name}\n```\n{pretty}\n```\nBalas */yes* atau */no*.")
}

// ── Sidecar ─────────────────────────────────────────────────────────────────

pub struct Sidecar {
    stdin: tokio::sync::Mutex<tokio::process::ChildStdin>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    next_id: AtomicU64,
    child: Mutex<Option<Child>>,
    startup: Mutex<Option<oneshot::Sender<Result<(), String>>>>,
}

impl Sidecar {
    fn signal_startup(&self, result: Result<(), String>) {
        if let Some(tx) = self.startup.lock().unwrap().take() {
            let _ = tx.send(result);
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        {
            let mut stdin = self.stdin.lock().await;
            if stdin.write_all(line.as_bytes()).await.is_err()
                || stdin.write_all(b"\n").await.is_err()
                || stdin.flush().await.is_err()
            {
                self.pending.lock().unwrap().remove(&id);
                return Err("sidecar WhatsApp tidak merespons (stdin tertutup)".into());
            }
        }
        match tokio::time::timeout(Duration::from_secs(60), rx).await {
            Ok(Ok(result)) => result,
            _ => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("timeout menunggu sidecar WhatsApp ({method})"))
            }
        }
    }
}

pub struct WhatsAppChannel {
    cfg: PlatformConfig,
    handler: Arc<ChatHandler>,
    running: AtomicBool,
    connected: AtomicBool,
    sidecar: Mutex<Option<Arc<Sidecar>>>,
    owners: Mutex<Vec<String>>,
    lid_owners: Mutex<Vec<String>>,
    bot_jid: Mutex<String>,
    group_cache: Mutex<HashMap<String, (u64, Value)>>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl WhatsAppChannel {
    pub fn new(cfg: PlatformConfig, handler: Arc<ChatHandler>) -> Arc<Self> {
        Arc::new(WhatsAppChannel {
            cfg,
            handler,
            running: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            sidecar: Mutex::new(None),
            owners: Mutex::new(Vec::new()),
            lid_owners: Mutex::new(Vec::new()),
            bot_jid: Mutex::new(String::new()),
            group_cache: Mutex::new(HashMap::new()),
            reader_task: Mutex::new(None),
        })
    }

    fn phone_number(&self) -> String {
        let raw = self
            .cfg
            .extra_str("phoneNumber")
            .map(str::to_string)
            .or_else(|| self.handler.deps.env_get("WA_PHONE_NUMBER"))
            .unwrap_or_default();
        raw.chars().filter(|c| c.is_ascii_digit()).collect()
    }

    fn allowed_numbers(&self) -> Vec<String> {
        let mut numbers: Vec<String> = self
            .cfg
            .allowed_users()
            .iter()
            .map(|n| n.chars().filter(|c| c.is_ascii_digit()).collect())
            .filter(|n: &String| !n.is_empty())
            .collect();
        if numbers.is_empty() {
            if let Some(raw) = self.handler.deps.env_get("WA_ALLOWED_NUMBERS") {
                numbers = raw
                    .split(',')
                    .map(|n| n.chars().filter(|c| c.is_ascii_digit()).collect())
                    .filter(|n: &String| !n.is_empty())
                    .collect();
            }
        }
        numbers
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.phone_number().is_empty() {
            return Err("[WA] WA_PHONE_NUMBER tidak ditemukan. Gateway dibatalkan.".into());
        }
        if !node_available() {
            return Err(
                "WhatsApp butuh Node.js (sidecar Baileys) tapi 'node' tidak ditemukan di PATH."
                    .into(),
            );
        }
        *self.owners.lock().unwrap() = self.allowed_numbers();
        let sidecar = self.spawn_sidecar(false).await?;
        *self.sidecar.lock().unwrap() = Some(sidecar);
        self.register_hub();
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn spawn_sidecar(self: &Arc<Self>, oneshot_mode: bool) -> Result<Arc<Sidecar>, String> {
        let root = &self.handler.deps.root;
        // Override eksplisit untuk embedding/test (fake sidecar); default
        // shim Baileys yang di-embed ditulis ke <root>/.emora.
        let shim_path = match self.handler.deps.env_get("EMORA_WA_SIDECAR_PATH") {
            Some(path) => {
                let path = Path::new(&path);
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    root.join(path)
                }
            }
            None => {
                let shim_dir = root.join(".emora");
                std::fs::create_dir_all(&shim_dir).map_err(|e| e.to_string())?;
                let shim_path = shim_dir.join("whatsapp_shim.mjs");
                std::fs::write(&shim_path, SHIM).map_err(|e| e.to_string())?;
                shim_path
            }
        };
        let mut cmd = Command::new("node");
        cmd.arg(&shim_path)
            .arg(root)
            .env("WA_PHONE_NUMBER", self.phone_number())
            .env("EMORA_WA_AUTH_DIR", root.join("session"))
            .env("EMORA_WA_DOWNLOAD_DIR", root.join("downloads/whatsapp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if oneshot_mode {
            cmd.env("EMORA_WA_ONESHOT", "1");
        }
        if let Some(code) = self.handler.deps.env_get("PAIRING_CODE") {
            cmd.env("PAIRING_CODE", code);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("gagal spawn sidecar WhatsApp: {e}"))?;
        let stdin = child.stdin.take().ok_or("stdin sidecar tidak ada")?;
        let stdout = child.stdout.take().ok_or("stdout sidecar tidak ada")?;
        let (startup_tx, startup_rx) = oneshot::channel();
        let sidecar = Arc::new(Sidecar {
            stdin: tokio::sync::Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            child: Mutex::new(Some(child)),
            startup: Mutex::new(Some(startup_tx)),
        });
        let ch = self.clone();
        let sc = sidecar.clone();
        let task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    println!("[WA] {line}");
                    continue;
                };
                ch.handle_sidecar_event(&sc, event).await;
            }
            ch.connected.store(false, Ordering::SeqCst);
            sc.signal_startup(Err(
                "sidecar WhatsApp berhenti sebelum siap (cek Node.js + @whiskeysockets/baileys)."
                    .into(),
            ));
            // Semua request pending gagal.
            let pending: Vec<_> = sc.pending.lock().unwrap().drain().collect();
            for (_, tx) in pending {
                let _ = tx.send(Err("sidecar WhatsApp berhenti".into()));
            }
        });
        *self.reader_task.lock().unwrap() = Some(task);
        // Fatal awal (mis. Baileys tidak terinstall) harus jadi error
        // start yang jelas, bukan cuma log async. Bila sidecar belum
        // memberi sinyal dalam jendela ini, start tetap Ok dan status
        // channel menunjukkan belum konek (pairing bisa lebih lama).
        let wait_ms = self
            .handler
            .deps
            .env_get("EMORA_WA_STARTUP_WAIT_MS")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(2000)
            .min(10_000);
        match tokio::time::timeout(Duration::from_millis(wait_ms), startup_rx).await {
            Ok(Ok(Err(e))) => {
                let child = sidecar.child.lock().unwrap().take();
                if let Some(mut child) = child {
                    let _ = child.kill().await;
                }
                if let Some(task) = self.reader_task.lock().unwrap().take() {
                    task.abort();
                }
                self.connected.store(false, Ordering::SeqCst);
                Err(e)
            }
            _ => Ok(sidecar),
        }
    }

    async fn handle_sidecar_event(self: &Arc<Self>, sidecar: &Arc<Sidecar>, event: Value) {
        match event.get("type").and_then(|v| v.as_str()) {
            Some("log") => {
                sidecar.signal_startup(Ok(()));
                if let Some(m) = event.get("message").and_then(|v| v.as_str()) {
                    println!("{m}");
                }
            }
            Some("pairing_code") => {
                sidecar.signal_startup(Ok(()));
                if let Some(code) = event.get("code").and_then(|v| v.as_str()) {
                    println!("[ KODE PAIRING ] {code}");
                    println!("Buka WhatsApp → Perangkat tertaut → Tautkan dengan nomor telepon, masukkan kode di atas.");
                }
            }
            Some("connection") => {
                sidecar.signal_startup(Ok(()));
                let state = event.get("state").and_then(|v| v.as_str()).unwrap_or("");
                if state == "open" {
                    self.connected.store(true, Ordering::SeqCst);
                    if let Some(me) = event.get("me").and_then(|v| v.as_str()) {
                        *self.bot_jid.lock().unwrap() = me.to_string();
                    }
                    // initLidOwners setelah 3 detik (main.js).
                    let ch = self.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        ch.init_lid_owners().await;
                    });
                } else {
                    self.connected.store(false, Ordering::SeqCst);
                }
            }
            Some("fatal") => {
                let message = event
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("sidecar WhatsApp fatal")
                    .to_string();
                eprintln!("{message}");
                sidecar.signal_startup(Err(message));
                self.connected.store(false, Ordering::SeqCst);
            }
            Some("response") => {
                if let Some(id) = event.get("id").and_then(|v| v.as_u64()) {
                    if let Some(tx) = sidecar.pending.lock().unwrap().remove(&id) {
                        let result = if event.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                            Ok(event.get("result").cloned().unwrap_or(Value::Null))
                        } else {
                            Err(event
                                .get("error")
                                .and_then(|v| v.as_str())
                                .unwrap_or("sidecar error")
                                .to_string())
                        };
                        let _ = tx.send(result);
                    }
                }
            }
            Some("message") => {
                if let Some(message) = event.get("message") {
                    let message = message.clone();
                    let ch = self.clone();
                    tokio::spawn(async move {
                        ch.handle_message(message).await;
                    });
                }
            }
            _ => {}
        }
    }

    async fn init_lid_owners(&self) {
        let owners = self.owners.lock().unwrap().clone();
        let mut lids = Vec::new();
        for number in &owners {
            if let Ok(result) = self.request("lid_for_pn", json!({"number": number})).await {
                if let Some(lid) = result.get("lid").and_then(|v| v.as_str()) {
                    lids.push(lid.to_string());
                }
            }
        }
        *self.lid_owners.lock().unwrap() = lids;
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let sidecar = self
            .sidecar
            .lock()
            .unwrap()
            .clone()
            .ok_or("WhatsApp client belum aktif.")?;
        sidecar.request(method, params).await
    }

    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        let sidecar = self.sidecar.lock().unwrap().take();
        if let Some(sidecar) = sidecar {
            let _ =
                tokio::time::timeout(Duration::from_secs(2), sidecar.request("stop", json!({})))
                    .await;
            let child = sidecar.child.lock().unwrap().take();
            if let Some(mut child) = child {
                let _ = child.kill().await;
            }
        }
        if let Some(task) = self.reader_task.lock().unwrap().take() {
            task.abort();
        }
        self.connected.store(false, Ordering::SeqCst);
        self.handler.hub.unregister("whatsapp");
    }

    pub fn status(&self) -> (bool, String) {
        let connected = self.connected.load(Ordering::SeqCst);
        (
            connected,
            if connected {
                format!("{} sesi tercatat", self.handler.sessions.len())
            } else {
                "belum konek (cek pairing code di log)".into()
            },
        )
    }

    pub async fn send_text(&self, chat_id: &str, text: &str) -> Result<(), String> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err("WhatsApp client belum aktif.".into());
        }
        for chunk in split_message(text, WA_LIMIT) {
            self.request("send_text", json!({"jid": chat_id, "text": chunk}))
                .await?;
        }
        Ok(())
    }

    /// sendFile sender.js: selalu dokumen, maks 64MB.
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
        if meta.len() > MAX_DOC_BYTES {
            return format!(
                "❌ Ukuran file {:.2} MB melebihi batas 64 MB WhatsApp.",
                meta.len() as f64 / 1024.0 / 1024.0
            );
        }
        let caption = if caption.is_empty() {
            format!("📎 *File:* `{file_name}`")
        } else {
            caption.to_string()
        };
        match self
            .request(
                "send_document",
                json!({"jid": chat_id, "path": path.to_string_lossy(), "caption": caption}),
            )
            .await
        {
            Ok(_) => format!("✅ File '{file_name}' berhasil dikirim via WhatsApp."),
            Err(e) => format!("❌ Gagal mengirim file via WhatsApp: {e}"),
        }
    }

    fn register_hub(self: &Arc<Self>) {
        let hub = &self.handler.hub;
        hub.register_session_map("whatsapp", self.handler.sessions.clone());
        let ch = self.clone();
        hub.register_text_sender(
            "whatsapp",
            Arc::new(move |chat_id, text| {
                let ch = ch.clone();
                Box::pin(async move { ch.send_text(&chat_id, &text).await })
            }),
        );
        let ch = self.clone();
        hub.register_file_sender(
            "whatsapp",
            Arc::new(move |chat_id, path, caption| {
                let ch = ch.clone();
                Box::pin(async move {
                    ch.send_file(&chat_id, &path, caption.as_deref().unwrap_or(""))
                        .await
                })
            }),
        );
        let ch = self.clone();
        hub.register_group_handler(
            "whatsapp",
            Arc::new(move |session_id, command| {
                let ch = ch.clone();
                Box::pin(async move { ch.group_command(&session_id, &command).await })
            }),
        );
    }

    fn is_owner(&self, number: &str) -> bool {
        self.owners.lock().unwrap().iter().any(|n| n == number)
            || self.lid_owners.lock().unwrap().iter().any(|n| n == number)
    }

    async fn handle_message(self: Arc<Self>, m: Value) {
        let key = m.get("key").cloned().unwrap_or(Value::Null);
        if key.get("fromMe").and_then(|v| v.as_bool()) == Some(true) {
            return;
        }
        let jid = key
            .get("remoteJid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if jid.is_empty() || jid == "status@broadcast" {
            return;
        }
        let is_group = jid.ends_with("@g.us");
        let sender = if is_group {
            key.get("participant")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        } else {
            jid.clone()
        };
        let number = sender
            .split('@')
            .next()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        if !self.is_owner(&number) {
            return;
        }
        let handler = &self.handler;
        let mut session_id = handler.session_for(&sender);
        let body = m
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let push_name = m
            .get("pushName")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown")
            .to_string();
        let ui = Arc::new(self.ui_for(&jid, &m));

        if body.starts_with('/') {
            match handler.gateway_command(&sender, Some(&number), &body, true) {
                CommandOutcome::Reply(reply) => {
                    if !reply.is_empty() {
                        let _ = (ui.send)(format_whatsapp_message(&reply)).await;
                    }
                    return;
                }
                CommandOutcome::NotCommand => {}
            }
            match handle_core_command(&handler.deps, &mut session_id, &body).await {
                CoreOutcome::Exit => {
                    let _ = (ui.send)("❌ Command /exit tidak tersedia di WhatsApp.".into()).await;
                    return;
                }
                CoreOutcome::Help => {
                    let _ = (ui.send)(HELP.into()).await;
                    return;
                }
                CoreOutcome::Reply(reply) => {
                    handler.sessions.set(&sender, &session_id);
                    let _ = (ui.send)(format!("⚙️ *SISTEM*\n━━━━━━━━━━━━━━━━\n_{reply}_")).await;
                    return;
                }
                CoreOutcome::NotCommand => {}
            }
        }

        let header = self
            .build_context(
                &m,
                &jid,
                &sender,
                &number,
                &push_name,
                is_group,
                &session_id,
            )
            .await;
        let _ = self
            .request("presence", json!({"jid": jid, "state": "composing"}))
            .await;

        if let Some(media) = m.get("media").filter(|v| !v.is_null()) {
            self.handle_media(&m, media.clone(), &jid, &number, &session_id, &header, ui)
                .await;
            return;
        }
        if body.trim().is_empty() {
            return;
        }
        handler
            .run_prompt(
                &sender,
                Some(&number),
                &session_id,
                &format!("{header}{body}"),
                ui,
                wa_approval_content,
                format_whatsapp_message,
                None,
                "⚠️ _Agent tidak menghasilkan balasan untuk pesan ini. Coba tanya ulang ya._",
            )
            .await;
        let _ = self
            .request("presence", json!({"jid": jid, "state": "paused"}))
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_media(
        self: &Arc<Self>,
        m: &Value,
        media: Value,
        jid: &str,
        number: &str,
        session_id: &str,
        header: &str,
        ui: Arc<TurnUi>,
    ) {
        let handler = &self.handler;
        let kind = media
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("document");
        let mime = media
            .get("mime")
            .and_then(|v| v.as_str())
            .unwrap_or("application/octet-stream")
            .to_string();
        let caption = media
            .get("caption")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let downloaded = self
            .request("download_media", json!({"raw": m.get("raw"), "mime": mime}))
            .await;
        let downloaded = match downloaded {
            Ok(v) => v,
            Err(e) => {
                let _ = (ui.send)(format!(
                    "❌ *Gagal Download File*\n━━━━━━━━━━━━━━━━\nError: {e}"
                ))
                .await;
                return;
            }
        };
        let path = downloaded
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let filename = downloaded
            .get("filename")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let size_kb = downloaded.get("size").and_then(|v| v.as_u64()).unwrap_or(0) as f64 / 1024.0;
        let confirm = format!(
            "✅ *File Diterima*\n━━━━━━━━━━━━━━━━\n📁 Nama: {filename}\n📊 Ukuran: {size_kb:.2}KB\n📂 Tipe: {mime}\n💾 Lokasi: {path}\n\n{}\n\nSedang menganalisis...",
            if caption.is_empty() {
                String::new()
            } else {
                format!("📝 Caption: {caption}")
            }
        );
        let _ = (ui.send)(confirm).await;
        let category = match kind {
            "image" => "image",
            "video" => "video",
            "audio" => "audio",
            _ if mime == "application/pdf" => "pdf",
            _ => "document",
        };
        let text_content = read_text_for_prompt(Path::new(&path), &mime);
        let prompt = build_media_prompt(
            category,
            &filename,
            size_kb,
            &caption,
            text_content.as_deref(),
        );
        handler
            .run_prompt(
                &handler
                    .sessions
                    .chat_for_session(session_id)
                    .unwrap_or_default(),
                Some(number),
                session_id,
                &format!("{header}{prompt}"),
                ui,
                wa_approval_content,
                format_whatsapp_message,
                None,
                "⚠️ _Agent tidak menghasilkan balasan untuk pesan ini. Coba tanya ulang ya._",
            )
            .await;
        let _ = self
            .request("presence", json!({"jid": jid, "state": "paused"}))
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_context(
        &self,
        m: &Value,
        jid: &str,
        sender: &str,
        number: &str,
        push_name: &str,
        is_group: bool,
        session_id: &str,
    ) -> String {
        let (mut title, mut sender_admin, mut bot_admin) = (None, None, None);
        if is_group {
            if let Ok(meta) = self.group_metadata(jid, false).await {
                title = meta
                    .get("subject")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let participants = meta
                    .get("participants")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let bot_jid = self.bot_jid.lock().unwrap().clone();
                sender_admin = Some(is_admin(&participants, sender));
                bot_admin = Some(is_admin(&participants, &bot_jid));
            }
        }
        let ctx = SessionContext {
            platform: "whatsapp".into(),
            chat_id: jid.to_string(),
            chat_type: if is_group { "group" } else { "private" }.into(),
            chat_title: title,
            sender_id: sender.to_string(),
            sender_name: if push_name == "Unknown" {
                number.to_string()
            } else {
                push_name.to_string()
            },
            sender_is_admin: sender_admin,
            bot_is_admin: bot_admin,
            reply_to: m.get("quoted").filter(|q| !q.is_null()).and_then(|q| {
                q.get("id").and_then(|v| v.as_str()).map(|id| {
                    (
                        id.to_string(),
                        q.get("participant")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                    )
                })
            }),
        };
        self.handler.hub.contexts.set(session_id, ctx.clone());
        build_context_header(&ctx)
    }

    async fn group_metadata(&self, jid: &str, force: bool) -> Result<Value, String> {
        if !force {
            let cache = self.group_cache.lock().unwrap();
            if let Some((at, meta)) = cache.get(jid) {
                if crate::session::now_ms().saturating_sub(*at) < 60_000 {
                    return Ok(meta.clone());
                }
            }
        }
        let meta = self.request("group_metadata", json!({"jid": jid})).await?;
        self.group_cache
            .lock()
            .unwrap()
            .insert(jid.to_string(), (crate::session::now_ms(), meta.clone()));
        Ok(meta)
    }

    fn ui_for(self: &Arc<Self>, jid: &str, raw_message: &Value) -> TurnUi {
        let ch = self.clone();
        let chat = jid.to_string();
        let quoted = raw_message.get("raw").cloned();
        let send = Arc::new(move |text: String| {
            let ch = ch.clone();
            let chat = chat.clone();
            let quoted = quoted.clone();
            Box::pin(async move {
                for chunk in split_message(&text, WA_LIMIT) {
                    ch.request(
                        "send_text",
                        json!({"jid": chat, "text": chunk, "quoted": quoted}),
                    )
                    .await?;
                }
                Ok(())
            }) as BoxFuture<'static, Result<(), String>>
        });
        let ch2 = self.clone();
        let chat2 = jid.to_string();
        TurnUi {
            send,
            approval: Arc::new(move |content, _nonce| {
                let ch = ch2.clone();
                let chat = chat2.clone();
                Box::pin(async move {
                    let _ = ch.send_text(&chat, &content).await;
                })
            }),
            progress: Arc::new(|_| Box::pin(async {})),
        }
    }

    /// groupCommand.js WhatsApp (kini benar-benar terhubung).
    pub async fn group_command(&self, session_id: &str, command: &str) -> String {
        if !self.connected.load(Ordering::SeqCst) {
            return "❌ WhatsApp gateway tidak aktif.".into();
        }
        let Some(ctx) = self.handler.hub.contexts.get(session_id) else {
            return "❌ Sesi WhatsApp tidak ditemukan. User belum memulai chat.".into();
        };
        if ctx.chat_type != "group" {
            return "❌ Perintah ini cuma berlaku di grup, bukan chat personal.".into();
        }
        let group_id = ctx.chat_id.clone();
        let arg = |name: &str| -> Option<String> {
            Regex::new(&format!(r#"--{name}=["']?([^"'\s]+)["']?"#))
                .unwrap()
                .captures(command)
                .map(|c| c[1].to_string())
        };
        let action = command.split_whitespace().next().unwrap_or("");
        let meta = match self.group_metadata(&group_id, true).await {
            Ok(m) => m,
            Err(e) => return format!("❌ Error perintah grup WhatsApp: {e}"),
        };
        let participants = meta
            .get("participants")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let bot_jid = self.bot_jid.lock().unwrap().clone();
        let bot_admin = is_admin(&participants, &bot_jid);
        match action {
            "groupStatus" => format!(
                "📋 *Status Grup*\nNama: {}\nStatus EMORA: {}\nPengirim ({}): {}",
                meta.get("subject").and_then(|v| v.as_str()).unwrap_or("(tanpa nama)"),
                if bot_admin { "✅ Admin" } else { "👤 Member biasa" },
                ctx.sender_name,
                if ctx.sender_is_admin == Some(true) {
                    "✅ Admin"
                } else {
                    "👤 Member biasa"
                }
            ),
            "groupListAdmins" => {
                let admins: Vec<String> = participants
                    .iter()
                    .filter(|p| p.get("admin").and_then(|v| v.as_str()).is_some())
                    .map(|p| {
                        format!(
                            "- {}{}",
                            participant_label(p),
                            if p.get("admin").and_then(|v| v.as_str()) == Some("superadmin") {
                                " (owner)"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect();
                if admins.is_empty() {
                    "Tidak ada admin terdeteksi.".into()
                } else {
                    format!("👑 *Daftar Admin*\n{}", admins.join("\n"))
                }
            }
            "groupListMembers" => format!(
                "👥 *Daftar Member* ({})\n{}",
                participants.len(),
                participants
                    .iter()
                    .map(|p| format!(
                        "- {} [{}]",
                        participant_label(p),
                        p.get("admin").and_then(|v| v.as_str()).unwrap_or("member")
                    ))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            "groupKick" | "groupAdd" | "groupPromote" | "groupDemote" => {
                let Some(user_id) = arg("userId") else {
                    return format!(
                        "❌ Format salah. Gunakan: {action} --userId=\"628xxxxxxxxxx\""
                    );
                };
                if !bot_admin {
                    return format!(
                        "❌ EMORA bukan admin di grup ini, gak bisa {}.",
                        match action {
                            "groupKick" => "mengeluarkan member",
                            "groupAdd" => "menambahkan member",
                            "groupPromote" => "mengangkat admin",
                            _ => "menurunkan admin",
                        }
                    );
                }
                let user_jid = to_jid(&user_id);
                let wa_action = match action {
                    "groupKick" => "remove",
                    "groupAdd" => "add",
                    "groupPromote" => "promote",
                    _ => "demote",
                };
                match self
                    .request(
                        "group_participants",
                        json!({"jid": group_id, "participants": [user_jid], "action": wa_action}),
                    )
                    .await
                {
                    Ok(result) => {
                        self.group_cache.lock().unwrap().remove(&group_id);
                        let status = result
                            .pointer("/results/0/status")
                            .and_then(|v| v.as_str())
                            .unwrap_or("200");
                        if action == "groupAdd" && status != "200" {
                            return format!("⚠️ Gagal menambahkan {user_id} (status: {status}). Kemungkinan nomor itu membatasi siapa yang bisa menambahkannya ke grup — coba minta dia join lewat link undangan.");
                        }
                        match action {
                            "groupKick" => {
                                format!("✅ {user_id} berhasil dikeluarkan dari grup.")
                            }
                            "groupAdd" => {
                                format!("✅ {user_id} berhasil ditambahkan ke grup.")
                            }
                            "groupPromote" => {
                                format!("✅ {user_id} sekarang jadi admin.")
                            }
                            _ => format!("✅ Status admin {user_id} sudah dicabut."),
                        }
                    }
                    Err(e) => format!("❌ Error perintah grup WhatsApp: {e}"),
                }
            }
            "groupDeleteMessage" => {
                let Some((msg_id, participant)) = ctx.reply_to.clone() else {
                    return "❌ Gak ada pesan yang sedang di-reply. Reply pesan yang mau dihapus, lalu minta EMORA menghapusnya.".into();
                };
                let is_own = participant.is_none();
                if !bot_admin && !is_own {
                    return "❌ EMORA bukan admin di grup ini, cuma bisa hapus pesannya sendiri."
                        .into();
                }
                let key = json!({
                    "remoteJid": group_id,
                    "id": msg_id,
                    "participant": participant,
                    "fromMe": is_own
                });
                match self
                    .request("delete_message", json!({"jid": group_id, "key": key}))
                    .await
                {
                    Ok(_) => "✅ Pesan berhasil dihapus.".into(),
                    Err(e) => format!("❌ Error perintah grup WhatsApp: {e}"),
                }
            }
            _ => "❌ Perintah grup tidak dikenal. Gunakan salah satu: groupStatus, groupListAdmins, groupListMembers, groupKick, groupAdd, groupPromote, groupDemote, groupDeleteMessage.".into(),
        }
    }
}

fn normalize_jid(jid: &str) -> String {
    let (user, server) = jid.split_once('@').unwrap_or((jid, ""));
    let user = user.split(':').next().unwrap_or(user);
    format!("{user}@{server}")
}

fn is_admin(participants: &[Value], jid: &str) -> bool {
    let target = normalize_jid(jid);
    participants.iter().any(|p| {
        let ids = ["jid", "id", "lid"]
            .iter()
            .filter_map(|k| p.get(k).and_then(|v| v.as_str()));
        ids.into_iter().any(|id| normalize_jid(id) == target)
            && matches!(
                p.get("admin").and_then(|v| v.as_str()),
                Some("admin") | Some("superadmin")
            )
    })
}

fn participant_label(p: &Value) -> String {
    let id = p
        .get("jid")
        .or_else(|| p.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let number = id
        .split('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    match p.get("name").and_then(|v| v.as_str()) {
        Some(name) if !name.is_empty() => format!("{name} ({number})"),
        _ => number.to_string(),
    }
}

fn to_jid(user_id: &str) -> String {
    if user_id.contains('@') {
        user_id.to_string()
    } else {
        format!(
            "{}@s.whatsapp.net",
            user_id
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect::<String>()
        )
    }
}

pub fn node_available() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `emora send --to=whatsapp`: sidecar one-shot, auth dir yang sama
/// dengan gateway, TANPA logout (JS menginvalidasi sesi — diperbaiki).
pub async fn send_oneshot(
    root: &Path,
    env: &crate::hub::EnvGet,
    number: &str,
    text: &str,
) -> Result<(), String> {
    let auth_dir = root.join("session");
    if !auth_dir.exists() {
        return Err(
            "Session WhatsApp belum ada. Jalankan `emora gateway start whatsapp` minimal sekali untuk pairing, baru bisa pakai `emora send --to=whatsapp`."
                .into(),
        );
    }
    if !node_available() {
        return Err(
            "WhatsApp butuh Node.js (sidecar Baileys) tapi 'node' tidak ditemukan di PATH.".into(),
        );
    }
    // Handler minimal hanya untuk memakai spawn_sidecar.
    let deps = Arc::new(crate::hub::GatewayDeps {
        root: root.to_path_buf(),
        memory_dir: root.join("memory"),
        env: env.clone(),
        engine_factory: Arc::new(|_| Err("oneshot".into())),
        llm: None,
    });
    let handler = Arc::new(ChatHandler {
        deps,
        hub: crate::hub::Hub::new(),
        platform: "whatsapp".into(),
        label: "WhatsApp".into(),
        turns: Arc::new(crate::session::TurnStateManager::new("whatsapp")),
        sessions: Arc::new(crate::session::SessionMap::load(
            root.join("gateway/whatsapp/session-map.json"),
        )),
        approvals: Arc::new(crate::handler::ApprovalGate::new()),
        cron_store: Arc::new(crate::cron::CronStore::new(root)),
        cron_hooks: crate::cron::CronHooks::none(),
    });
    let mut cfg = PlatformConfig::new("whatsapp");
    cfg.extra.insert(
        "phoneNumber".into(),
        json!(env("WA_PHONE_NUMBER").unwrap_or_default()),
    );
    let channel = WhatsAppChannel::new(cfg, handler);
    let sidecar = channel.spawn_sidecar(true).await?;
    *channel.sidecar.lock().unwrap() = Some(sidecar);
    // Tunggu koneksi open maks 15 detik (cmd-send JS).
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !channel.connected.load(Ordering::SeqCst) {
        if std::time::Instant::now() > deadline {
            channel.stop().await;
            return Err("WhatsApp connection timeout (15s). Session mungkin expired.".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let jid = to_jid(number);
    let result = channel
        .request("send_text", json!({"jid": jid, "text": text}))
        .await;
    channel.stop().await;
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatter_and_jid() {
        let out = format_whatsapp_message("# Judul\n**tebal**\n- item\n> kutip");
        assert!(out.contains("🎯 *Judul*"), "{out}");
        assert!(out.contains("*tebal*"));
        assert!(out.contains("• item"));
        assert!(out.contains("💬 _kutip_"));
        assert_eq!(to_jid("62812"), "62812@s.whatsapp.net");
        assert_eq!(to_jid("62812@s.whatsapp.net"), "62812@s.whatsapp.net");
        assert_eq!(
            normalize_jid("62812:3@s.whatsapp.net"),
            "62812@s.whatsapp.net"
        );
    }
}
