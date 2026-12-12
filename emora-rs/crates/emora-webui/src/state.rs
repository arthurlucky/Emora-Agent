//! State server WebUI. Dibangun CLI (hindari sirkular AppContext):
//! hub + deps gateway + manager yang sama dengan `gateway run`, plus
//! callback rebuild untuk POST /api/provider (provider switch menulis
//! config.yml lalu CLI membangun ulang deps+env snapshot).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use emora_engine::ChatEngine;
use emora_extensions::Extensions;
use emora_gateway::{GatewayDeps, Hub, Manager};
use emora_provider::Env;

/// Callback CLI: bangun ulang (deps, env) setelah pasangan config
/// provider ditulis. Pasangan diteruskan supaya env snapshot baru
/// menang atas process env yang basi.
pub type RebuildFn =
    Arc<dyn Fn(&[(String, String)]) -> Result<(Arc<GatewayDeps>, Env), String> + Send + Sync>;

/// Hook test/embedding: factory engine swarm chat pengganti
/// pembangunan provider sungguhan dari config container.
/// Argumen: (container id, folder container, config mentah).
pub type SwarmEngineFactory = Arc<
    dyn Fn(&str, &std::path::Path, &serde_json::Value) -> Result<ChatEngine, String> + Send + Sync,
>;

pub struct WebState {
    /// Root instalasi EMORA (dicanonicalize bila ada).
    pub root: PathBuf,
    /// Workspace untuk `.emora_projects` (resolveWorkspacePath JS:
    /// `$EMORA_BOUNDED_WORKSPACE` atau home).
    pub workspace_dir: PathBuf,
    /// Snapshot env efektif; diganti saat provider switch.
    pub env: RwLock<Env>,
    pub ext: Extensions,
    /// Deps gateway aktif; diganti saat provider switch. Manager
    /// memegang deps awalnya sendiri — channel/cron yang sudah jalan
    /// memakai engine lama sampai restart (dicatat di RUST_MIGRATION).
    pub deps: RwLock<Arc<GatewayDeps>>,
    pub hub: Arc<Hub>,
    pub manager: Arc<Manager>,
    pub rebuild: RebuildFn,
    /// Port terpilih setelah bind (auto-increment); untuk /api/health.
    pub port: AtomicU16,
    /// Token opsional `WEBUI_TOKEN`; None = tanpa auth (parity JS).
    pub token: Option<String>,
    /// `webui/dist` ada saat start → sajikan dist; selain itu source
    /// terbatas (index.html + src/** + favicon).
    pub dist_mode: bool,
    pub swarm_engine_factory: Option<SwarmEngineFactory>,
    terminal_hits: Mutex<HashMap<String, (u32, Instant)>>,
}

impl WebState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        root: PathBuf,
        workspace_dir: PathBuf,
        env: Env,
        ext: Extensions,
        deps: Arc<GatewayDeps>,
        hub: Arc<Hub>,
        manager: Arc<Manager>,
        rebuild: RebuildFn,
        token: Option<String>,
    ) -> Arc<Self> {
        let root = root.canonicalize().unwrap_or(root);
        let dist_mode = root.join("webui/dist").is_dir();
        Arc::new(WebState {
            root,
            workspace_dir,
            env: RwLock::new(env),
            ext,
            deps: RwLock::new(deps),
            hub,
            manager,
            rebuild,
            port: AtomicU16::new(0),
            token: token.filter(|t| !t.is_empty()),
            dist_mode,
            swarm_engine_factory: None,
            terminal_hits: Mutex::new(HashMap::new()),
        })
    }

    pub fn with_swarm_engine_factory(
        mut self: Arc<Self>,
        factory: SwarmEngineFactory,
    ) -> Arc<Self> {
        if let Some(state) = Arc::get_mut(&mut self) {
            state.swarm_engine_factory = Some(factory);
        }
        self
    }

    pub fn deps(&self) -> Arc<GatewayDeps> {
        self.deps.read().unwrap().clone()
    }

    pub fn env(&self) -> Env {
        self.env.read().unwrap().clone()
    }

    pub fn port(&self) -> u16 {
        self.port.load(Ordering::SeqCst)
    }

    pub fn set_port(&self, port: u16) {
        self.port.store(port, Ordering::SeqCst);
    }

    pub fn session_store(&self) -> emora_engine::SessionStore {
        emora_engine::SessionStore::new(self.deps().memory_dir.clone())
    }

    /// Rate limit terminal: 20 perintah/menit per IP (server.js).
    /// Return true bila permintaan ini melebihi limit.
    pub fn terminal_rate_limited(&self, ip: &str) -> bool {
        let now = Instant::now();
        let mut hits = self.terminal_hits.lock().unwrap();
        let entry = hits.entry(ip.to_string()).or_insert((0, now));
        if now.duration_since(entry.1) >= Duration::from_secs(60) {
            *entry = (0, now);
        }
        entry.0 += 1;
        entry.0 > 20
    }
}
