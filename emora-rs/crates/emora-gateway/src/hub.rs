//! Hub bersama antar-channel: registry sesi, konteks, pengirim teks/file,
//! handler grup, dan background task (pengganti `gateway/index.js` +
//! eventBus `execute_bg_task`). Tool `group_manager`/`scheduler` dan
//! bash `sendFile` berbicara ke hub ini.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use emora_engine::{BoxFuture, ChatEngine};

use crate::session::{SessionContexts, SessionMap};

/// Factory engine per sesi (dibangun CLI: provider+tools+hooks+sendFile).
pub type EngineFactory = Arc<dyn Fn(&str) -> Result<ChatEngine, String> + Send + Sync>;
/// Pembaca env efektif (config.yml di bawah, process env menang).
pub type EnvGet = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub type TextSender =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
pub type FileSender =
    Arc<dyn Fn(String, PathBuf, Option<String>) -> BoxFuture<'static, String> + Send + Sync>;
pub type GroupHandler = Arc<dyn Fn(String, String) -> BoxFuture<'static, String> + Send + Sync>;

pub struct GatewayDeps {
    pub root: PathBuf,
    pub memory_dir: PathBuf,
    pub env: EnvGet,
    pub engine_factory: EngineFactory,
    pub llm: Option<Arc<dyn emora_engine::ChatLlm>>,
}

impl GatewayDeps {
    pub fn env_get(&self, key: &str) -> Option<String> {
        (self.env)(key).filter(|s| !s.is_empty())
    }
}

/// Event background task (eventBus `execute_bg_task` JS) — di-relay
/// WebUI `/stream-pm` sebagai event `bg_task`.
#[derive(Debug, Clone)]
pub struct BgTaskEvent {
    pub job_id: String,
    pub session_id: String,
    pub prompt: String,
}

pub struct Hub {
    pub contexts: SessionContexts,
    session_maps: Mutex<HashMap<String, Arc<SessionMap>>>,
    text_senders: Mutex<HashMap<String, TextSender>>,
    file_senders: Mutex<HashMap<String, FileSender>>,
    group_handlers: Mutex<HashMap<String, GroupHandler>>,
    bg_running: Mutex<HashSet<String>>,
    bg_events: tokio::sync::broadcast::Sender<BgTaskEvent>,
}

impl Default for Hub {
    fn default() -> Self {
        Hub {
            contexts: SessionContexts::default(),
            session_maps: Mutex::new(HashMap::new()),
            text_senders: Mutex::new(HashMap::new()),
            file_senders: Mutex::new(HashMap::new()),
            group_handlers: Mutex::new(HashMap::new()),
            bg_running: Mutex::new(HashSet::new()),
            bg_events: tokio::sync::broadcast::channel(64).0,
        }
    }
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Hub::default())
    }

    pub fn register_session_map(&self, platform: &str, map: Arc<SessionMap>) {
        self.session_maps
            .lock()
            .unwrap()
            .insert(platform.to_string(), map);
    }

    pub fn register_text_sender(&self, platform: &str, sender: TextSender) {
        self.text_senders
            .lock()
            .unwrap()
            .insert(platform.to_string(), sender);
    }

    pub fn register_file_sender(&self, platform: &str, sender: FileSender) {
        self.file_senders
            .lock()
            .unwrap()
            .insert(platform.to_string(), sender);
    }

    pub fn register_group_handler(&self, platform: &str, handler: GroupHandler) {
        self.group_handlers
            .lock()
            .unwrap()
            .insert(platform.to_string(), handler);
    }

    pub fn unregister(&self, platform: &str) {
        self.text_senders.lock().unwrap().remove(platform);
        self.file_senders.lock().unwrap().remove(platform);
        self.group_handlers.lock().unwrap().remove(platform);
    }

    /// (platform, chat_id) pemilik sesi ini, bila ada.
    pub fn locate_session(&self, session_id: &str) -> Option<(String, String)> {
        let maps = self.session_maps.lock().unwrap();
        for (platform, map) in maps.iter() {
            if let Some(chat) = map.chat_for_session(session_id) {
                return Some((platform.clone(), chat));
            }
        }
        None
    }

    pub async fn deliver_text(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let sender = self
            .text_senders
            .lock()
            .unwrap()
            .get(platform)
            .cloned()
            .ok_or_else(|| {
                format!("Gateway '{platform}' tidak sedang berjalan, tidak bisa kirim pesan.")
            })?;
        sender(chat_id.to_string(), text.to_string()).await
    }

    /// bash sendFile → channel pemilik sesi (telegram/whatsapp).
    pub async fn send_file_to_session(
        &self,
        session_id: &str,
        path: &Path,
        caption: Option<&str>,
    ) -> String {
        let Some((platform, chat_id)) = self.locate_session(session_id) else {
            return "❌ Tidak ada gateway aktif yang menemukan sesi ini.".into();
        };
        let sender = self.file_senders.lock().unwrap().get(&platform).cloned();
        match sender {
            Some(send) => {
                let result = send(chat_id, path.to_path_buf(), caption.map(str::to_string)).await;
                format!("[{}] {result}", platform.to_uppercase())
            }
            None => format!("❌ Gateway {} tidak mendukung kirim file.", platform),
        }
    }

    /// Callback sinkron untuk ToolContext.file_sender: blokir thread tool
    /// sambil pengiriman async jalan di runtime gateway.
    pub fn file_sender_callback(
        self: &Arc<Self>,
        handle: tokio::runtime::Handle,
    ) -> emora_tools::FileSender {
        let hub = self.clone();
        Arc::new(move |session_id, path, caption| {
            let hub = hub.clone();
            let session_id = session_id.to_string();
            let path = path.to_path_buf();
            let caption = caption.map(str::to_string);
            let (tx, rx) = std::sync::mpsc::channel();
            handle.spawn(async move {
                let out = hub
                    .send_file_to_session(&session_id, &path, caption.as_deref())
                    .await;
                let _ = tx.send(out);
            });
            rx.recv_timeout(std::time::Duration::from_secs(120))
                .unwrap_or_else(|_| "❌ Timeout mengirim file via gateway.".into())
        })
    }

    /// group_manager tool → handler grup channel pemilik sesi.
    pub async fn handle_group_command(&self, session_id: &str, command: &str) -> String {
        let Some((platform, _chat)) = self.locate_session(session_id) else {
            return "❌ Sesi ini tidak ditemukan di gateway manapun.".into();
        };
        let handler = self.group_handlers.lock().unwrap().get(&platform).cloned();
        match handler {
            Some(h) => h(session_id.to_string(), command.to_string()).await,
            None => format!("❌ Gateway {platform} tidak mendukung perintah grup."),
        }
    }

    /// Progress update ke chat pemilik sesi (sendProgressUpdate JS).
    pub async fn send_progress(&self, session_id: &str, message: &str) -> bool {
        let Some((platform, chat_id)) = self.locate_session(session_id) else {
            return false;
        };
        self.deliver_text(&platform, &chat_id, message)
            .await
            .is_ok()
    }

    /// Langganan event background task (relay `/stream-pm` WebUI).
    pub fn subscribe_bg(&self) -> tokio::sync::broadcast::Receiver<BgTaskEvent> {
        self.bg_events.subscribe()
    }

    /// Background task scheduler tool: ask di sesi turunan, hasil dikirim
    /// ke chat pemilik sesi (kecuali SILENT_ABORT). Dedup per job_id.
    pub fn execute_bg_task(
        self: &Arc<Self>,
        deps: &Arc<GatewayDeps>,
        job_id: &str,
        session_id: &str,
        prompt: &str,
    ) {
        {
            let mut running = self.bg_running.lock().unwrap();
            if !running.insert(job_id.to_string()) {
                return;
            }
        }
        // eventBus.emit('execute_bg_task') JS: listener relay (/stream-pm)
        // menerima event yang sama dengan yang dieksekusi di sini.
        let _ = self.bg_events.send(BgTaskEvent {
            job_id: job_id.to_string(),
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
        });
        let hub = self.clone();
        let deps = deps.clone();
        let job_id = job_id.to_string();
        let session_id = session_id.to_string();
        let prompt = prompt.to_string();
        tokio::spawn(async move {
            let bg_session = format!("{session_id}_bg_{job_id}");
            let result = crate::handler::run_ask_blocking(
                &deps,
                &bg_session,
                &format!("[BACKGROUND TASK] {prompt}"),
                emora_engine::Mode::Autonomous,
                None,
                None,
                None,
            )
            .await;
            match result {
                Ok(text) if !text.contains("SILENT_ABORT") => {
                    if let Some((platform, chat_id)) = hub.locate_session(&session_id) {
                        let formatted = match platform.as_str() {
                            "telegram" => format!(
                                "🔔 *LAPORAN TERJADWAL*\n━━━━━━━━━━━━━━━━━━━━\n{}",
                                crate::telegram::format_telegram_message(&text)
                            ),
                            "whatsapp" => crate::whatsapp::format_whatsapp_message(&text),
                            _ => text,
                        };
                        let _ = hub.deliver_text(&platform, &chat_id, &formatted).await;
                    }
                }
                Ok(_) => {}
                Err(e) => eprintln!("[BG TASK] Job {job_id}: {e}"),
            }
            hub.bg_running.lock().unwrap().remove(&job_id);
        });
    }
}
