//! EMORA Web UI server — Rust port (Fase 8) of `webui/server.js`
//! (Express) di atas axum + SSE. Kontrak endpoint/bentuk JSON persis
//! JS supaya frontend lama (`webui/index.html` → `src/main.js`, tanpa
//! build, atau `webui/dist` bila ada) jalan apa adanya.
//!
//! Parity: tanpa auth + bind 0.0.0.0:3000 + CORS permissive secara
//! default, port auto-increment bila dipakai, body JSON/urlencoded
//! 50MB, upload multipart 100MB, sukses 200 JSON, error dominan
//! 500 `{error}`, SSE chat dengan token palsu 8 char/12ms.
//!
//! Divergensi keamanan (juga di RUST_MIGRATION.md): secret gateway &
//! swarm di-GET ter-redact dan tidak tertimpa nilai ter-redact saat
//! simpan; static source terbatas (index + src/** + favicon, bukan
//! server.js/package.json/memory); GET /api/* tak dikenal 404 JSON;
//! sanitasi nama skill/project/container + guard path
//! component-wise/canonicalize; provider switch menulis config.yml
//! bukan .env; swarm chat tanpa mutasi env global; token chunk SSE
//! per char Unicode. Auth opsional lewat `WEBUI_TOKEN` (Bearer atau
//! `?token=`) — default mati karena frontend lama tidak mengirim
//! token. **Risiko**: bind non-loopback tanpa token membuka terminal
//! console + chat autonomous ke jaringan; CLI mencetak peringatan.

pub mod api;
pub mod chat;
pub mod content;
pub mod files;
pub mod state;
pub mod statik;
pub mod swarm;
pub mod util;

use std::future::Future;
use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, post, put};
use axum::Router;
use tower_http::cors::CorsLayer;

pub use state::{RebuildFn, SwarmEngineFactory, WebState};

/// Limit body JSON/urlencoded (express `limit: '50mb'`).
pub const JSON_BODY_LIMIT: usize = 50 * 1024 * 1024;
/// Limit route multipart: file 100MB + overhead boundary/field.
pub const MULTIPART_BODY_LIMIT: usize = 100 * 1024 * 1024 + 1024 * 1024;

/// Router lengkap WebUI dengan state bersama.
pub fn router(state: Arc<WebState>) -> Router {
    let upload_routes = Router::new()
        .route("/api/upload", post(files::upload))
        .route("/api/analyze-file", post(files::analyze_file))
        .route_layer(DefaultBodyLimit::max(MULTIPART_BODY_LIMIT));

    let main_routes = Router::new()
        .route("/api/health", get(api::health))
        .route(
            "/api/sessions",
            get(api::list_sessions).post(api::create_session),
        )
        .route(
            "/api/sessions/{id}",
            put(api::rename_session).delete(api::delete_session),
        )
        .route("/api/session", post(api::session_touch_or_create))
        .route("/api/history/{session_id}", get(api::history))
        .route("/api/memory", get(api::list_memory).post(api::post_memory))
        .route(
            "/api/memory/{id}",
            get(api::get_memory).delete(api::delete_memory),
        )
        .route("/api/chat", post(chat::chat))
        .route("/api/chat/stream", post(chat::chat_stream))
        .route(
            "/api/gateways",
            get(api::list_gateways).post(api::post_gateways),
        )
        .route("/api/cron", get(api::list_cron).post(api::post_cron))
        .route("/api/cron/{name}", delete(api::delete_cron))
        .route("/api/config", get(api::get_config).post(api::post_config))
        .route("/api/skills", get(content::list_skills))
        .route("/api/skills/toggle", post(content::toggle_skill))
        .route("/api/skills/{name}", get(content::get_skill))
        .route("/api/library", get(content::list_library))
        .route("/api/library/file", get(content::library_file))
        .route(
            "/api/projects",
            get(content::list_projects).post(content::create_project),
        )
        .route("/api/projects/{name}", get(content::get_project))
        .route("/api/system/metrics", get(content::system_metrics))
        .route("/api/terminal/exec", post(content::terminal_exec))
        .route(
            "/api/provider",
            get(api::get_provider).post(api::post_provider),
        )
        .route("/api/swarm/list", get(swarm::swarm_list))
        .route("/api/swarm/create", post(swarm::swarm_create))
        .route("/api/swarm/start", post(swarm::swarm_start))
        .route("/api/swarm/stop", post(swarm::swarm_stop))
        .route("/api/swarm/delete", post(swarm::swarm_delete))
        .route(
            "/api/swarm/config/{id}",
            get(swarm::swarm_get_config).post(swarm::swarm_post_config),
        )
        .route("/api/swarm/chat", post(swarm::swarm_chat))
        .route("/api/bg-tasks", get(api::bg_tasks))
        .route("/stream-pm", get(statik::stream_pm))
        .route("/uploads/{*path}", get(files::serve_upload))
        .fallback(statik::fallback)
        .route_layer(DefaultBodyLimit::max(JSON_BODY_LIMIT));

    upload_routes
        .merge(main_routes)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            statik::auth_middleware,
        ))
        // CORS permissive persis `app.use(cors())`; outermost supaya
        // preflight tidak kena auth.
        .layer(CorsLayer::permissive())
        .with_state(state)
}

/// Bind host:port, auto-increment port bila EADDRINUSE
/// (findAvailablePort JS; dibatasi 100 percobaan).
pub async fn bind(host: &str, port: u16) -> std::io::Result<(tokio::net::TcpListener, u16)> {
    let mut candidate = port;
    for _ in 0..100 {
        match tokio::net::TcpListener::bind((host, candidate)).await {
            Ok(listener) => {
                let actual = listener.local_addr()?.port();
                return Ok((listener, actual));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                candidate = candidate.checked_add(1).ok_or(e)?;
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        format!("tidak ada port bebas mulai {port} (100 percobaan)"),
    ))
}

/// Jalankan server sampai future shutdown selesai (Ctrl+C/SIGTERM
/// di CLI). Cron scheduler manager ikut jalan (idempoten) supaya job
/// dari /api/cron benar-benar terjadwal.
pub async fn serve(
    state: Arc<WebState>,
    listener: tokio::net::TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    if let Ok(addr) = listener.local_addr() {
        state.set_port(addr.port());
    }
    state.manager.start_cron();
    let app = router(state);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Peringatan bind non-loopback tanpa token (risiko parity JS).
pub fn exposed_without_token(host: &str, token: Option<&str>) -> bool {
    let loopback = matches!(host, "127.0.0.1" | "::1" | "localhost");
    !loopback && token.map(|t| t.is_empty()).unwrap_or(true)
}
