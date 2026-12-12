//! Handler chat bersama semua channel: gateway slash-command, core
//! command (`core/cmd.js`), approval bridge, dan menjalankan turn
//! `ask()` di thread blocking (callback approval engine sinkron).
//!
//! Divergensi perbaikan bug JS: approval pending per chat yang baru
//! menolak yang lama secara eksplisit (JS membocorkannya), `/yes`/`/no`
//! memverifikasi pengirim turn aktif bila diketahui.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use emora_engine::{Approval, AskOptions, BoxFuture, ChatEvent, Mode};

use crate::cron::{handle_cron_command, CronHooks, CronStore};
use crate::hub::GatewayDeps;
use crate::session::{format_tool_line, mode_str, SessionMap, TurnStateManager};

pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

// ── Approval gate ───────────────────────────────────────────────────────────

struct PendingApproval {
    nonce: String,
    content: String,
    respond: std::sync::mpsc::Sender<bool>,
}

#[derive(Default)]
pub struct ApprovalGate {
    pending: Mutex<HashMap<String, PendingApproval>>,
}

impl ApprovalGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Dipanggil dari thread blocking turn: daftarkan pending, tampilkan
    /// UI lewat callback async, tunggu jawaban/timeout (tolak).
    pub fn request(
        &self,
        chat_id: &str,
        content: String,
        show_ui: impl FnOnce(String, String),
    ) -> bool {
        let nonce = emora_engine::random_uuid();
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut map = self.pending.lock().unwrap();
            if let Some(old) = map.insert(
                chat_id.to_string(),
                PendingApproval {
                    nonce: nonce.clone(),
                    content: content.clone(),
                    respond: tx,
                },
            ) {
                // Approval lama ditolak eksplisit (JS: bocor tanpa resolve).
                let _ = old.respond.send(false);
            }
        }
        show_ui(content, nonce.clone());
        let approved = rx.recv_timeout(APPROVAL_TIMEOUT).unwrap_or(false);
        let mut map = self.pending.lock().unwrap();
        if map.get(chat_id).map(|p| p.nonce == nonce).unwrap_or(false) {
            map.remove(chat_id);
        }
        approved
    }

    /// Selesaikan pending chat ini. `nonce` bila Some harus cocok.
    /// Return konten approval asli untuk diedit/diecho.
    pub fn resolve(&self, chat_id: &str, nonce: Option<&str>, approved: bool) -> Option<String> {
        let mut map = self.pending.lock().unwrap();
        let pending = map.get(chat_id)?;
        if let Some(n) = nonce {
            if pending.nonce != n {
                return None;
            }
        }
        let pending = map.remove(chat_id).unwrap();
        let _ = pending.respond.send(approved);
        Some(pending.content)
    }

    pub fn has_pending(&self, chat_id: &str) -> bool {
        self.pending.lock().unwrap().contains_key(chat_id)
    }
}

// ── UI per turn (diimplementasikan channel) ─────────────────────────────────

pub struct TurnUi {
    /// Kirim teks final/progress (channel memformat + chunk sendiri).
    pub send: Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>,
    /// Tampilkan permintaan approval (konten, nonce).
    pub approval: Arc<dyn Fn(String, String) -> BoxFuture<'static, ()> + Send + Sync>,
    /// Progress tool live (discord edit / telegram abaikan / dll).
    pub progress: Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl TurnUi {
    pub fn simple(
        send: Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>,
    ) -> Self {
        let approval_send = send.clone();
        TurnUi {
            send,
            approval: Arc::new(move |content, _nonce| {
                let send = approval_send.clone();
                Box::pin(async move {
                    let _ = send(format!("{content}\n\nBalas /yes atau /no.")).await;
                })
            }),
            progress: Arc::new(|_| Box::pin(async {})),
        }
    }
}

// ── Menjalankan ask() ───────────────────────────────────────────────────────

/// Jalankan satu turn ask di thread blocking; callback approval/event
/// menjembatani ke UI async channel. Return teks hasil atau pesan error.
#[allow(clippy::too_many_arguments)]
pub async fn run_ask_blocking(
    deps: &Arc<GatewayDeps>,
    session_id: &str,
    input: &str,
    mode: Mode,
    cancel: Option<emora_engine::CancelToken>,
    approval: Option<ApprovalBridge>,
    progress: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> Result<String, String> {
    let deps = deps.clone();
    let session_id = session_id.to_string();
    let input = input.to_string();
    let handle = tokio::runtime::Handle::current();
    let join = tokio::task::spawn_blocking(move || {
        let engine = (deps.engine_factory)(&session_id)?;
        let mut on_event = |event: ChatEvent| {
            if let Some(progress) = &progress {
                match event {
                    ChatEvent::ToolUse { name, args } => {
                        progress(format_tool_line(&name, &args, false))
                    }
                    ChatEvent::SkillRead { name } => progress(format!("▸ membaca skill: {name}")),
                    ChatEvent::ToolResult { .. } => {}
                }
            }
        };
        let mut on_approval = |name: &str, args: &Value, _mode: Mode| -> Approval {
            match &approval {
                Some(bridge) => {
                    if bridge.request(name, args) {
                        Approval::Approved
                    } else {
                        Approval::Denied
                    }
                }
                None => Approval::Approved,
            }
        };
        let opts = AskOptions {
            on_event: Some(&mut on_event),
            on_approval: if approval.is_some() {
                Some(&mut on_approval)
            } else {
                None
            },
            mode,
            cancel,
            env_override: HashMap::new(),
        };
        let result = handle.block_on(engine.ask(&session_id, &input, opts));
        match result {
            Ok(text) => Ok(text),
            Err(e) if e.aborted => Err("__ABORTED__".to_string()),
            Err(e) => Err(e.message),
        }
    });
    match join.await {
        Ok(r) => r,
        Err(e) => Err(format!("turn task gagal: {e}")),
    }
}

/// Jembatan approval: gate + UI channel + format konten per platform.
pub struct ApprovalBridge {
    pub gate: Arc<ApprovalGate>,
    pub chat_id: String,
    pub ui: Arc<TurnUi>,
    pub handle: tokio::runtime::Handle,
    pub format: fn(&str, &Value) -> String,
}

impl ApprovalBridge {
    pub fn request(&self, tool_name: &str, args: &Value) -> bool {
        let content = (self.format)(tool_name, args);
        let ui = self.ui.clone();
        let handle = self.handle.clone();
        self.gate
            .request(&self.chat_id, content, move |content, nonce| {
                let ui = ui.clone();
                handle.spawn(async move {
                    (ui.approval)(content, nonce).await;
                });
            })
    }
}

// ── Handler per channel ─────────────────────────────────────────────────────

pub struct ChatHandler {
    pub deps: Arc<GatewayDeps>,
    pub hub: Arc<crate::hub::Hub>,
    pub platform: String,
    pub label: String,
    pub turns: Arc<TurnStateManager>,
    pub sessions: Arc<SessionMap>,
    pub approvals: Arc<ApprovalGate>,
    pub cron_store: Arc<CronStore>,
    pub cron_hooks: CronHooks,
}

pub enum CommandOutcome {
    /// Bukan perintah; lanjutkan sebagai prompt.
    NotCommand,
    /// Sudah ditangani; kirim teks ini (kosong = diam).
    Reply(String),
}

impl ChatHandler {
    pub fn session_for(&self, chat_id: &str) -> String {
        self.sessions.session_for(chat_id)
    }

    /// Gateway slash-command bersama (status/yes/no/stop/continue/mode/cron).
    /// `allow_stop_continue_cron` false untuk matrix/slack (JS).
    pub fn gateway_command(
        &self,
        chat_id: &str,
        user_id: Option<&str>,
        text: &str,
        allow_stop_continue_cron: bool,
    ) -> CommandOutcome {
        let Some(rest) = text.strip_prefix('/') else {
            return CommandOutcome::NotCommand;
        };
        let mut parts = rest.split_whitespace();
        let cmd = parts.next().unwrap_or("").to_lowercase();
        let args: Vec<String> = parts.map(str::to_string).collect();
        match cmd.as_str() {
            "status" => CommandOutcome::Reply(format!(
                "⎔ *EMORA Gateway ({})*\nMode: {}\nSedang jalan: {}\nTotal {} aktif: {}",
                self.label,
                mode_str(self.turns.get_mode(chat_id)),
                if self.turns.is_running(chat_id) {
                    "ya"
                } else {
                    "tidak"
                },
                if self.platform == "whatsapp" {
                    "sesi"
                } else {
                    "chat"
                },
                self.turns.active_chat_count()
            )),
            "yes" | "no" => {
                // Verifikasi pengirim turn aktif bila diketahui.
                if let (Some(active), Some(user)) =
                    (self.turns.get_active_user_id(chat_id), user_id)
                {
                    if active != user {
                        return CommandOutcome::Reply(
                            "ℹ Hanya pengirim pesan asli yang bisa approve.".into(),
                        );
                    }
                }
                match self.approvals.resolve(chat_id, None, cmd == "yes") {
                    Some(_) => CommandOutcome::Reply(
                        if cmd == "yes" {
                            "✔ Disetujui."
                        } else {
                            "✘ Ditolak."
                        }
                        .into(),
                    ),
                    None => CommandOutcome::Reply("ℹ Gak ada approval yang lagi nunggu.".into()),
                }
            }
            "stop" if allow_stop_continue_cron => CommandOutcome::Reply(
                if self.turns.stop(chat_id) {
                    "⏹ Proses dihentikan."
                } else {
                    "ℹ Gak ada proses yang lagi jalan."
                }
                .into(),
            ),
            "continue" if allow_stop_continue_cron => CommandOutcome::Reply(
                "ℹ EMORA jalan otomatis sampai selesai tiap giliran — gak ada proses yang perlu di-/continue.".into(),
            ),
            "mode" => {
                let val = args.first().map(|s| s.to_lowercase());
                match val.as_deref() {
                    Some("safe") | Some("autonomous") => {
                        let mode = self.turns.set_mode(chat_id, val.as_deref().unwrap());
                        CommandOutcome::Reply(format!("✔ Mode diganti ke *{}*.", mode_str(mode)))
                    }
                    _ => CommandOutcome::Reply(format!(
                        "Mode saat ini: *{}*. Pakai `/mode safe` atau `/mode autonomous`.",
                        mode_str(self.turns.get_mode(chat_id))
                    )),
                }
            }
            "cron" if allow_stop_continue_cron => CommandOutcome::Reply(handle_cron_command(
                &self.cron_store,
                &self.platform,
                chat_id,
                "",
                &args,
                &self.cron_hooks,
            )),
            "reset" => {
                self.sessions.reset(chat_id);
                CommandOutcome::Reply("✔ Sesi direset — mulai obrolan baru dari nol.".into())
            }
            _ => CommandOutcome::NotCommand,
        }
    }

    /// Jalankan prompt ke engine + kirim hasil via UI. `format_reply`
    /// memformat teks hasil (formatter platform); progress diakumulasi
    /// dan ditempel di depan bila `prepend_progress`.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_prompt(
        &self,
        chat_id: &str,
        user_id: Option<&str>,
        session_id: &str,
        input: &str,
        ui: Arc<TurnUi>,
        approval_format: fn(&str, &Value) -> String,
        format_reply: fn(&str) -> String,
        prepend_progress: Option<&'static str>,
        empty_fallback: &str,
    ) {
        let cancel = self.turns.begin_turn(chat_id, user_id);
        let mode = self.turns.get_mode(chat_id);
        let progress_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let progress_ui = ui.clone();
        let handle = tokio::runtime::Handle::current();
        let lines = progress_lines.clone();
        let progress: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |line: String| {
            lines.lock().unwrap().push(line.clone());
            let ui = progress_ui.clone();
            handle.spawn(async move {
                (ui.progress)(line).await;
            });
        });
        let bridge = ApprovalBridge {
            gate: self.approvals.clone(),
            chat_id: chat_id.to_string(),
            ui: ui.clone(),
            handle: tokio::runtime::Handle::current(),
            format: approval_format,
        };
        let result = run_ask_blocking(
            &self.deps,
            session_id,
            input,
            mode,
            Some(cancel),
            Some(bridge),
            Some(progress),
        )
        .await;
        self.turns.end_turn(chat_id);
        self.turns.touch(chat_id);
        match result {
            Ok(text) => {
                emora_engine::SessionStore::new(self.deps.memory_dir.clone())
                    .touch_session(session_id, None);
                let mut out = if text.trim().is_empty() {
                    empty_fallback.to_string()
                } else {
                    format_reply(&text)
                };
                if let Some(prefix) = prepend_progress {
                    let lines = progress_lines.lock().unwrap();
                    if !lines.is_empty() {
                        out = format!("{prefix}\n{}\n\n{out}", lines.join("\n"));
                    }
                }
                let _ = (ui.send)(out).await;
            }
            Err(e) if e == "__ABORTED__" => {
                let _ = (ui.send)("⏹ Dihentikan.".into()).await;
            }
            Err(e) => {
                let _ = (ui.send)(format!("✘ Error: {e}")).await;
            }
        }
    }
}

// ── Core command (core/cmd.js) ──────────────────────────────────────────────

pub enum CoreOutcome {
    NotCommand,
    Exit,
    Help,
    Reply(String),
}

/// `handleCommand(input, state)` — state sesi dioper & dikembalikan
/// lewat `current_session` yang dimutasi.
pub async fn handle_core_command(
    deps: &Arc<GatewayDeps>,
    current_session: &mut String,
    input: &str,
) -> CoreOutcome {
    let mut parts = input.splitn(2, ' ');
    let command = parts.next().unwrap_or("");
    let arg_str = parts.next().unwrap_or("").trim();
    let args: Vec<&str> = arg_str.split_whitespace().collect();
    let store = emora_engine::SessionStore::new(deps.memory_dir.clone());
    match command {
        "/exit" | "/quit" => CoreOutcome::Exit,
        "/new" => {
            let id = emora_engine::random_uuid();
            *current_session = id.clone();
            CoreOutcome::Reply(format!("✅ Session baru dibuat:\n{id}"))
        }
        "/sesi" => {
            if arg_str.is_empty() {
                CoreOutcome::Reply(format!("ℹ️ Session Aktif saat ini:\n{current_session}"))
            } else {
                *current_session = arg_str.to_string();
                CoreOutcome::Reply(format!("🔄 Berpindah Session ke:\n{arg_str}"))
            }
        }
        "/clear" => {
            let deleted = store.delete_session(current_session).unwrap_or(0);
            let id = emora_engine::random_uuid();
            *current_session = id.clone();
            CoreOutcome::Reply(format!(
                "🗑️ Riwayat sesi ini berhasil dihapus ({deleted} file).\n✅ Session baru otomatis dibuat:\n{id}"
            ))
        }
        "/help" => CoreOutcome::Help,
        "/sesilist" => {
            let sessions = store.list_sessions();
            if sessions.is_empty() {
                return CoreOutcome::Reply("📭 Tidak ada sesi.".into());
            }
            let text = sessions
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let active = if s.id == *current_session {
                        " ⭐ AKTIF"
                    } else {
                        ""
                    };
                    format!(
                        "{}. {}{active}\n   Pesan: {}\n   Update: {}",
                        i + 1,
                        s.id,
                        s.message_count,
                        fmt_ts(s.updated_at as i64)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            CoreOutcome::Reply(format!("📚 DAFTAR SESI\n\n{text}"))
        }
        "/sesiinfo" => {
            let Some(id) = args.first() else {
                return CoreOutcome::Reply("❌ Gunakan: /sesiinfo <uuid>".into());
            };
            match store.get_session(id) {
                Some(s) => CoreOutcome::Reply(format!(
                    "📄 INFO SESI\n\nUUID:\n{}\n\nNama:\n{}\n\nPesan:\n{}\n\nDibuat:\n{}\n\nTerakhir Aktif:\n{}",
                    s.id,
                    s.name,
                    s.message_count,
                    fmt_ts(s.created_at as i64),
                    fmt_ts(s.updated_at as i64)
                )),
                None => CoreOutcome::Reply("❌ Session tidak ditemukan.".into()),
            }
        }
        "/sesidel" => {
            let Some(id) = args.first() else {
                return CoreOutcome::Reply("❌ Gunakan: /sesidel <uuid>".into());
            };
            let _ = store.delete_session(id);
            if current_session == id {
                *current_session = emora_engine::random_uuid();
            }
            CoreOutcome::Reply(format!("🗑️ Session berhasil dihapus:\n{id}"))
        }
        "/plugin" => CoreOutcome::Reply(plugin_command(deps, &args)),
        "/artifact" => CoreOutcome::Reply(artifact_command(deps, current_session, &args)),
        "/learn" => CoreOutcome::Reply(learn_command(deps, current_session, arg_str).await),
        _ => CoreOutcome::NotCommand,
    }
}

fn fmt_ts(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%d/%m/%Y %H.%M.%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn plugin_command(deps: &Arc<GatewayDeps>, args: &[&str]) -> String {
    let sub = args
        .first()
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "list".into());
    let name = args.get(1).copied();
    match sub.as_str() {
        "list" => {
            let plugins = emora_extensions::plugin::list_plugins(&deps.root);
            if plugins.is_empty() {
                return "📭 Belum ada tool/plugin terdaftar.".into();
            }
            let text = plugins
                .iter()
                .map(|p| match p {
                    Ok(info) => format!(
                        "{} `{}` (plugin)",
                        if emora_extensions::plugin::is_plugin_disabled(&deps.root, &info.id) {
                            "🚫"
                        } else {
                            "✅"
                        },
                        info.id
                    ),
                    Err(e) => format!("🚫 {e}"),
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("🔌 DAFTAR TOOL & PLUGIN\n\n{text}")
        }
        "disable" | "enable" => {
            let Some(name) = name else {
                return format!("❌ Gunakan: /plugin {sub} <nama_tool>");
            };
            let enabled = sub == "enable";
            match emora_extensions::plugin::set_enabled(&deps.root, name, enabled) {
                Ok(()) => format!(
                    "{} Tool \"{name}\" {} (berlaku instan, tanpa restart).",
                    if enabled { "✅" } else { "🚫" },
                    if enabled {
                        "diaktifkan kembali"
                    } else {
                        "dinonaktifkan"
                    }
                ),
                Err(e) => format!("❌ {e}"),
            }
        }
        "reload" => {
            let Some(name) = name else {
                return "❌ Gunakan: /plugin reload <plugin_id>".into();
            };
            match emora_extensions::plugin::reload(&deps.root, name) {
                Ok(info) => format!(
                    "🔄 Plugin \"{name}\" berhasil di-reload ({} tool).",
                    info.skill_count + info.command_count
                ),
                Err(e) => format!("❌ Gagal reload: {e}"),
            }
        }
        "install" => {
            let Some(name) = name else {
                return "❌ Gunakan: /plugin install <git_url_atau_path_lokal>".into();
            };
            let result = if emora_extensions::plugin::looks_like_git_url(name) {
                emora_extensions::plugin::install_from_git(&deps.root, name)
            } else {
                emora_extensions::plugin::install_from_path(&deps.root, std::path::Path::new(name))
            };
            match result {
                Ok(info) => format!(
                    "✅ Plugin \"{}\" berhasil diinstall ({} tool).\n⚠️ Tool baru dari plugin ini baru muncul di skema AI setelah gateway di-restart. Status enable/disable tool yang sudah termuat tetap live tanpa restart.",
                    info.id,
                    info.skill_count + info.command_count
                ),
                Err(e) => format!("❌ Gagal install: {e}"),
            }
        }
        _ => {
            "Sub-command tidak dikenal. Gunakan: /plugin list|disable|enable|reload|install <nama>"
                .into()
        }
    }
}

fn artifact_command(deps: &Arc<GatewayDeps>, session_id: &str, args: &[&str]) -> String {
    let sub = args
        .first()
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "list".into());
    let store = emora_extensions::artifact::ArtifactStore::new(&deps.root);
    match sub.as_str() {
        "list" => match store.list(session_id) {
            Ok(list) if list.is_empty() => "📭 Belum ada artifact di sesi ini.".into(),
            Ok(list) => {
                let text = list
                    .iter()
                    .map(|a| {
                        format!(
                            "• [{}] {} ({}, v{})",
                            a["id"].as_str().unwrap_or(""),
                            a["name"].as_str().unwrap_or(""),
                            a["type"].as_str().unwrap_or(""),
                            a["version"].as_u64().unwrap_or(1)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("📦 DAFTAR ARTIFACT\n\n{text}")
            }
            Err(e) => format!("❌ {e}"),
        },
        "get" => {
            let Some(id) = args.get(1) else {
                return "❌ Gunakan: /artifact get <id>".into();
            };
            match store.get(session_id, id) {
                Ok(a) => format!(
                    "📄 {} ({}, v{})\n\n{}",
                    a["name"].as_str().unwrap_or(""),
                    a["type"].as_str().unwrap_or(""),
                    a["version"].as_u64().unwrap_or(1),
                    a["content"].as_str().unwrap_or("")
                ),
                Err(e) => format!("❌ {e}"),
            }
        }
        "delete" => {
            let Some(id) = args.get(1) else {
                return "❌ Gunakan: /artifact delete <id>".into();
            };
            match store.delete(session_id, id) {
                Ok(_) => format!("✅ Artifact {id} dihapus dari sesi ini."),
                Err(e) => format!("❌ {e}"),
            }
        }
        _ => "Sub-command tidak dikenal. Gunakan: /artifact list|get|delete <id>".into(),
    }
}

async fn learn_command(deps: &Arc<GatewayDeps>, session_id: &str, name_raw: &str) -> String {
    if name_raw.is_empty() {
        return "❌ Gunakan: /learn <nama_skill>\nContoh: /learn deploy_ke_vps".into();
    }
    let store = emora_engine::SessionStore::new(deps.memory_dir.clone());
    let memory = store.load_session(session_id);
    if memory.is_empty() {
        return "❌ Sesi ini belum punya riwayat percakapan untuk dipelajari.".into();
    }
    let safe_name: String = name_raw
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    if safe_name.is_empty() {
        return "❌ Nama skill tidak valid setelah dibersihkan (pakai huruf/angka).".into();
    }
    let skill_dir = deps.root.join("skill").join(&safe_name);
    if skill_dir.exists() {
        return format!(
            "❌ Skill \"{safe_name}\" sudah ada. Pilih nama lain atau hapus dulu foldernya."
        );
    }
    let Some(llm) = &deps.llm else {
        return "❌ Gagal membuat skill: LLM tidak tersedia.".into();
    };
    let transcript = memory
        .iter()
        .map(|m| {
            format!(
                "{}: {}",
                if m.role == "user" { "User" } else { "EMORA" },
                m.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let system = "Kamu adalah penyusun dokumentasi Skill untuk agent AI bernama EMORA. Tugasmu: baca transkrip percakapan yang diberikan, lalu susun ulang menjadi dokumen SKILL dalam format Markdown yang mengajarkan agent CARA MENYELESAIKAN masalah serupa di masa depan — bukan sekadar merangkum obrolan. Ikuti struktur ini persis:\n\n---\nname: <Judul Skill>\ndescription: <Satu kalimat ringkas tujuan skill ini>\n---\n\n# <Judul Skill>\n\n<1 paragraf ringkas tujuan skill ini>\n\n## Workflow / Cara Kerja\n<langkah-langkah konkret bernomor, sebutkan nama tool spesifik yang dipakai kalau ada, berdasarkan pola yang benar-benar terlihat di transkrip>\n\n## Aturan Penting\n<bullet point batasan/hal yang harus dihindari, kalau ada yang relevan dari transkrip (mis. kesalahan yang terjadi dan cara menghindarinya)>\n\nBalas HANYA dengan isi markdown-nya, tanpa pembuka/penutup, tanpa code fence pembungkus.";
    let messages = vec![
        emora_provider::Message::System(emora_provider::SystemContent::Text(system.into())),
        emora_provider::Message::Human(format!(
            "Nama skill yang diinginkan: \"{name_raw}\"\n\nTranskrip percakapan:\n\n{transcript}"
        )),
    ];
    let content = match llm.invoke(&messages, &[]).await {
        Ok(ai) if !ai.content.trim().is_empty() => ai.content,
        Ok(_) => return "❌ Gagal menyusun skill (respons AI kosong). Coba lagi.".into(),
        Err(e) => return format!("❌ Gagal membuat skill: {}", e.message),
    };
    for sub in ["references", "scripts", "assets", "templates", "evals"] {
        let _ = std::fs::create_dir_all(skill_dir.join(sub));
    }
    let now = chrono::Utc::now();
    let meta = serde_json::json!({
        "name": safe_name,
        "description": format!("Skill hasil belajar otomatis dari sesi chat (/learn) pada {}.", now.to_rfc3339()),
        "version": "1.0.0",
        "author": "EMORA /learn",
        "created_at": now.format("%Y-%m-%d").to_string(),
        "source_session": session_id,
    });
    if let Err(e) = std::fs::write(skill_dir.join("SKILL.md"), format!("{}\n", content.trim()))
        .and_then(|_| {
            std::fs::write(
                skill_dir.join("meta.json"),
                serde_json::to_string_pretty(&meta).unwrap(),
            )
        })
    {
        return format!("❌ Gagal membuat skill: {e}");
    }
    format!(
        "✅ Skill baru *\"{safe_name}\"* berhasil disusun dari riwayat sesi ini!\n📁 skill/{safe_name}/SKILL.md\n\nCek isinya dengan `emora skills`, atau langsung dipakai di percakapan berikutnya."
    )
}

/// Prompt analisis media masuk (telegram/whatsapp processFileWithAI).
pub fn build_media_prompt(
    kind: &str,
    filename: &str,
    size_kb: f64,
    caption: &str,
    text_content: Option<&str>,
) -> String {
    let caption = if caption.is_empty() {
        "Tidak ada caption."
    } else {
        caption
    };
    let instruksi = match kind {
        "image" => "Analisis gambar ini: jelaskan isi, teks yang terlihat (OCR), dan jawab permintaan user di caption bila ada.",
        "video" => "Analisis video ini berdasarkan metadata dan caption; jelaskan kemungkinan isinya dan jawab permintaan user bila ada.",
        "audio" | "voice" => "User mengirim audio/pesan suara. Transkripsi belum tersedia; tanggapi caption-nya dan beri tahu user keterbatasan ini bila relevan.",
        "pdf" => "Analisis dokumen PDF ini dan jawab permintaan user di caption bila ada.",
        _ => "Analisis file ini dan jawab permintaan user di caption bila ada.",
    };
    let mut prompt = format!(
        "[User mengirim file {kind}: {filename} ({size_kb:.2} KB)]\nCaption: {caption}\n\n{instruksi}"
    );
    if let Some(content) = text_content {
        prompt += &format!("\n\nIsi file:\n{content}");
    }
    prompt
}

/// Baca isi file teks untuk prompt media (maks 10000 char).
pub fn read_text_for_prompt(path: &std::path::Path, mime: &str) -> Option<String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let is_text = mime.starts_with("text/")
        || matches!(
            ext.as_str(),
            "txt" | "md" | "json" | "csv" | "js" | "html" | "css"
        );
    if !is_text {
        return None;
    }
    let content = std::fs::read_to_string(path).ok()?;
    if content.chars().count() > 10_000 {
        Some(content.chars().take(10_000).collect::<String>() + "\n... [truncated, file too large]")
    } else {
        Some(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_gate_resolve_and_replace() {
        let gate = Arc::new(ApprovalGate::new());
        let g = gate.clone();
        let t = std::thread::spawn(move || g.request("c1", "konten".into(), |_, _| {}));
        // Tunggu pending terdaftar.
        for _ in 0..100 {
            if gate.has_pending("c1") {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(gate.resolve("c1", Some("salah"), true), None);
        assert_eq!(gate.resolve("c1", None, true).as_deref(), Some("konten"));
        assert!(t.join().unwrap());
    }
}
