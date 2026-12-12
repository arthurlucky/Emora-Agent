//! Manager — port `gateway/manager.js` + `gateway/cron/scheduler.js`:
//! start/stop/status channel, startAllEnabled (+cron selalu jalan),
//! deliverMessage, dan scheduler cron (tick 1 detik, evaluator sendiri
//! pengganti node-cron, waktu lokal, tanpa catch-up).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crate::config::{self, GatewayConfig, PlatformConfig};
use crate::cron::{parse_expr, CronHooks, CronJob, CronStore};
use crate::discord::DiscordChannel;
use crate::handler::{run_ask_blocking, ApprovalGate, ChatHandler};
use crate::hub::{GatewayDeps, Hub};
use crate::matrix::MatrixChannel;
use crate::session::{SessionMap, TurnStateManager};
use crate::slack::SlackChannel;
use crate::telegram::TelegramChannel;
use crate::whatsapp::WhatsAppChannel;

pub enum Channel {
    Telegram(Arc<TelegramChannel>),
    WhatsApp(Arc<WhatsAppChannel>),
    Discord(Arc<DiscordChannel>),
    Slack(Arc<SlackChannel>),
    Matrix(Arc<MatrixChannel>),
}

impl Channel {
    async fn start(&self) -> Result<(), String> {
        match self {
            Channel::Telegram(c) => c.start().await,
            Channel::WhatsApp(c) => c.start().await,
            Channel::Discord(c) => c.start().await,
            Channel::Slack(c) => c.start().await,
            Channel::Matrix(c) => c.start().await,
        }
    }

    async fn stop(&self) {
        match self {
            Channel::Telegram(c) => c.stop().await,
            Channel::WhatsApp(c) => c.stop().await,
            Channel::Discord(c) => c.stop().await,
            Channel::Slack(c) => c.stop().await,
            Channel::Matrix(c) => c.stop().await,
        }
    }

    fn status(&self) -> (bool, String) {
        match self {
            Channel::Telegram(c) => c.status(),
            Channel::WhatsApp(c) => c.status(),
            Channel::Discord(c) => c.status(),
            Channel::Slack(c) => c.status(),
            Channel::Matrix(c) => c.status(),
        }
    }

    async fn send_text(&self, chat_id: &str, text: &str) -> Result<(), String> {
        match self {
            Channel::Telegram(c) => c.send_text(chat_id, text).await,
            Channel::WhatsApp(c) => c.send_text(chat_id, text).await,
            Channel::Discord(c) => c.send_text(chat_id, text).await,
            Channel::Slack(c) => c.send_text(chat_id, text).await,
            Channel::Matrix(c) => c.send_text(chat_id, text).await,
        }
    }
}

pub struct Manager {
    pub deps: Arc<GatewayDeps>,
    pub hub: Arc<Hub>,
    pub cron_store: Arc<CronStore>,
    channels: Mutex<HashMap<String, Arc<Channel>>>,
    cron_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    self_weak: Mutex<Option<Weak<Manager>>>,
}

impl Manager {
    pub fn new(deps: Arc<GatewayDeps>, hub: Arc<Hub>) -> Arc<Self> {
        let cron_store = Arc::new(CronStore::new(&deps.root));
        let manager = Arc::new(Manager {
            deps,
            hub,
            cron_store,
            channels: Mutex::new(HashMap::new()),
            cron_task: Mutex::new(None),
            self_weak: Mutex::new(None),
        });
        *manager.self_weak.lock().unwrap() = Some(Arc::downgrade(&manager));
        manager
    }

    pub fn load_config(&self) -> GatewayConfig {
        config::load(&self.deps.root, &|k| (self.deps.env)(k))
    }

    fn make_handler(&self, platform: &str, label: &str) -> Arc<ChatHandler> {
        let root = &self.deps.root;
        let session_path = if platform == "telegram" {
            root.join(".emora/telegram-sessions.json")
        } else {
            root.join(format!("gateway/{platform}/session-map.json"))
        };
        let weak = self.self_weak.lock().unwrap().clone();
        let cron_hooks = CronHooks {
            run_now: Some(Arc::new(move |job: CronJob| {
                if let Some(manager) = weak.as_ref().and_then(|w| w.upgrade()) {
                    tokio::spawn(async move {
                        manager.run_cron_job(job).await;
                    });
                }
            })),
            // Scheduler membaca store tiap tick; reload tidak perlu aksi.
            reload: Some(Arc::new(|| {})),
        };
        Arc::new(ChatHandler {
            deps: self.deps.clone(),
            hub: self.hub.clone(),
            platform: platform.to_string(),
            label: label.to_string(),
            turns: Arc::new(TurnStateManager::new(platform)),
            sessions: Arc::new(SessionMap::load(session_path)),
            approvals: Arc::new(ApprovalGate::new()),
            cron_store: self.cron_store.clone(),
            cron_hooks,
        })
    }

    fn build_channel(&self, name: &str, cfg: PlatformConfig) -> Result<Arc<Channel>, String> {
        let channel = match cfg.kind.as_str() {
            "telegram" => Channel::Telegram(TelegramChannel::new(
                cfg,
                self.make_handler(name, "Telegram"),
            )),
            "whatsapp" => Channel::WhatsApp(WhatsAppChannel::new(
                cfg,
                self.make_handler(name, "WhatsApp"),
            )),
            "discord" => {
                Channel::Discord(DiscordChannel::new(cfg, self.make_handler(name, "Discord")))
            }
            "slack" => Channel::Slack(SlackChannel::new(cfg, self.make_handler(name, "Slack"))),
            "matrix" => Channel::Matrix(MatrixChannel::new(cfg, self.make_handler(name, "Matrix"))),
            other => {
                return Err(format!(
                    "Tipe gateway '{other}' belum punya adapter terdaftar."
                ))
            }
        };
        Ok(Arc::new(channel))
    }

    pub async fn start(&self, platform: &str) -> Result<(), String> {
        if self.channels.lock().unwrap().contains_key(platform) {
            return Err(format!("Gateway '{platform}' sudah berjalan."));
        }
        let cfg = self.load_config();
        let Some(platform_cfg) = cfg.get(platform).cloned() else {
            return Err(format!(
                "Gateway '{platform}' belum dikonfigurasi. Jalankan 'emora gateway setup' dulu."
            ));
        };
        if !platform_cfg.enabled {
            return Err(format!("Gateway '{platform}' nonaktif di konfigurasi."));
        }
        let channel = self.build_channel(platform, platform_cfg)?;
        self.channels
            .lock()
            .unwrap()
            .insert(platform.to_string(), channel.clone());
        if let Err(e) = channel.start().await {
            self.channels.lock().unwrap().remove(platform);
            return Err(e);
        }
        Ok(())
    }

    /// Start semua platform enabled + cron (selalu, seperti JS).
    pub async fn start_all_enabled(self: &Arc<Self>) -> Vec<(String, Result<(), String>)> {
        let cfg = self.load_config();
        let mut results = Vec::new();
        for (name, platform_cfg) in &cfg.platforms {
            if !platform_cfg.enabled {
                continue;
            }
            let result = self.start(name).await;
            results.push((name.clone(), result));
        }
        self.start_cron();
        results
    }

    pub async fn stop(&self, platform: &str) -> Result<(), String> {
        let channel = self
            .channels
            .lock()
            .unwrap()
            .remove(platform)
            .ok_or_else(|| format!("Gateway '{platform}' tidak sedang berjalan."))?;
        channel.stop().await;
        Ok(())
    }

    pub async fn stop_all(&self) {
        let channels: Vec<_> = self
            .channels
            .lock()
            .unwrap()
            .drain()
            .map(|(_, c)| c)
            .collect();
        for channel in channels {
            channel.stop().await;
        }
        self.stop_cron();
    }

    pub fn is_running(&self, platform: &str) -> bool {
        self.channels.lock().unwrap().contains_key(platform)
    }

    pub fn running_platforms(&self) -> Vec<String> {
        self.channels.lock().unwrap().keys().cloned().collect()
    }

    /// (platform, running, info) untuk semua platform terkonfigurasi.
    pub fn status(&self) -> Vec<(String, bool, String)> {
        let cfg = self.load_config();
        cfg.platforms
            .iter()
            .map(|(name, platform_cfg)| {
                let channel = self.channels.lock().unwrap().get(name).cloned();
                match channel {
                    Some(channel) => {
                        let (running, info) = channel.status();
                        (name.clone(), running, info)
                    }
                    None => (
                        name.clone(),
                        false,
                        if platform_cfg.enabled {
                            "belum dijalankan".into()
                        } else {
                            "nonaktif".into()
                        },
                    ),
                }
            })
            .collect()
    }

    pub async fn deliver_message(
        &self,
        platform: &str,
        chat_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let channel = self
            .channels
            .lock()
            .unwrap()
            .get(platform)
            .cloned()
            .ok_or_else(|| {
                format!("Gateway '{platform}' tidak sedang berjalan, tidak bisa kirim pesan.")
            })?;
        channel.send_text(chat_id, text).await
    }

    // ── Cron scheduler ──────────────────────────────────────────────────────

    pub fn start_cron(self: &Arc<Self>) {
        if self.cron_task.lock().unwrap().is_some() {
            return;
        }
        let manager = self.clone();
        let task = tokio::spawn(async move {
            let mut last_fired: HashMap<String, i64> = HashMap::new();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let now = chrono::Local::now();
                let now_sec = now.timestamp();
                for job in manager.cron_store.list_jobs() {
                    if !job.enabled {
                        continue;
                    }
                    let Ok(expr) = parse_expr(&job.schedule) else {
                        continue;
                    };
                    if expr.matches(&now) && last_fired.get(&job.name).copied() != Some(now_sec) {
                        last_fired.insert(job.name.clone(), now_sec);
                        let manager = manager.clone();
                        tokio::spawn(async move {
                            manager.run_cron_job(job).await;
                        });
                    }
                }
            }
        });
        *self.cron_task.lock().unwrap() = Some(task);
    }

    pub fn stop_cron(&self) {
        if let Some(task) = self.cron_task.lock().unwrap().take() {
            task.abort();
        }
    }

    pub fn cron_active_count(&self) -> usize {
        self.cron_store
            .list_jobs()
            .iter()
            .filter(|j| j.enabled && parse_expr(&j.schedule).is_ok())
            .count()
    }

    pub async fn run_cron_job(&self, job: CronJob) {
        let session_id = format!("cron-{}", job.name);
        let result = run_ask_blocking(
            &self.deps,
            &session_id,
            &job.prompt,
            emora_engine::Mode::Autonomous,
            None,
            None,
            None,
        )
        .await;
        match result {
            Ok(text) => {
                self.cron_store.record_run(&job.name);
                if !text.trim().is_empty() {
                    let message = format!("⏰ *Hasil cron: {}*\n\n{text}", job.name);
                    if let Err(e) = self
                        .deliver_message(&job.platform, &job.chat_id, &message)
                        .await
                    {
                        eprintln!(
                            "[cron] Gagal kirim hasil job '{}' ke {}: {e}",
                            job.name, job.platform
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!("[cron] Job '{}' gagal jalan: {e}", job.name);
                let _ = self
                    .deliver_message(
                        &job.platform,
                        &job.chat_id,
                        &format!("✘ Cron *{}* gagal jalan: {e}", job.name),
                    )
                    .await;
            }
        }
    }
}
