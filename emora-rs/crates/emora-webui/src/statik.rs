//! Static frontend, SPA fallback, stream project manager, dan auth
//! token opsional.
//!
//! Divergensi keamanan dari server.js: tanpa `webui/dist`, JS
//! menyajikan SELURUH folder webui (termasuk server.js, package.json,
//! memory/) — Rust hanya menyajikan index.html, `src/**`, dan
//! favicon.svg. GET /api/* tak dikenal → 404 JSON (JS: HTML index
//! 200). Auth: parity JS tanpa auth secara default; bila
//! `WEBUI_TOKEN` terisi, /api/**, /stream-pm, /uploads wajib
//! `Authorization: Bearer <token>` atau `?token=` (frontend lama
//! tidak mengirim token, jadi default mati).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{header, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tokio::sync::mpsc;

use crate::chat::sse_from_channel;
use crate::state::WebState;
use crate::util::{err, mime_for_path, now_ms, percent_decode, query_param, safe_join_existing};

fn serve_file(path: &Path) -> Option<Response> {
    let bytes = std::fs::read(path).ok()?;
    Some(([(header::CONTENT_TYPE, mime_for_path(path))], bytes).into_response())
}

fn index_html(state: &WebState) -> Response {
    let index = if state.dist_mode {
        state.root.join("webui/dist/index.html")
    } else {
        state.root.join("webui/index.html")
    };
    serve_file(&index).unwrap_or_else(|| err(StatusCode::NOT_FOUND, "index.html tidak ditemukan."))
}

/// Fallback semua route tak dikenal.
pub async fn fallback(State(state): State<Arc<WebState>>, uri: Uri, method: Method) -> Response {
    let raw_path = uri.path().to_string();
    let path = percent_decode(&raw_path, false);

    // API tak dikenal: 404 JSON (divergensi dari HTML 200 JS).
    if path == "/api" || path.starts_with("/api/") {
        return err(StatusCode::NOT_FOUND, "Not found");
    }
    if path.starts_with("/uploads/") || path == "/uploads" {
        return err(StatusCode::NOT_FOUND, "Not found");
    }
    if method != Method::GET && method != Method::HEAD {
        return err(StatusCode::NOT_FOUND, "Not found");
    }

    if state.dist_mode {
        let dist = state.root.join("webui/dist");
        if path != "/" {
            if let Some(full) = safe_join_existing(&dist, path.trim_start_matches('/')) {
                if full.is_file() {
                    if let Some(resp) = serve_file(&full) {
                        return resp;
                    }
                }
            }
        }
        return index_html(&state);
    }

    // Mode source terbatas: hanya index, src/**, favicon.
    if path == "/" || path == "/index.html" {
        return index_html(&state);
    }
    if path == "/favicon.svg" {
        let favicon = state.root.join("webui/public/favicon.svg");
        if let Some(resp) = serve_file(&favicon) {
            return resp;
        }
        return err(StatusCode::NOT_FOUND, "Not found");
    }
    if let Some(rest) = path.strip_prefix("/src/") {
        let src_dir = state.root.join("webui/src");
        if let Some(full) = safe_join_existing(&src_dir, rest) {
            if full.is_file() {
                if let Some(resp) = serve_file(&full) {
                    return resp;
                }
            }
        }
        return err(StatusCode::NOT_FOUND, "Not found");
    }
    // SPA fallback (termasuk /server.js, /package.json: TIDAK disajikan,
    // yang kembali index.html).
    index_html(&state)
}

/// GET /stream-pm: connected + heartbeat 5 detik + event bg_task
/// dari hub gateway (eventBus execute_bg_task JS).
pub async fn stream_pm(State(state): State<Arc<WebState>>) -> Response {
    let (tx, rx) = mpsc::unbounded_channel::<serde_json::Value>();
    let mut bg_rx = state.hub.subscribe_bg();
    tokio::spawn(async move {
        let send = |v: serde_json::Value| tx.send(v).is_ok();
        if !send(json!({
            "type": "connected",
            "message": "Terhubung ke stream project manager.",
            "timestamp": now_ms(),
        })) {
            return;
        }
        let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
        heartbeat.tick().await; // tick pertama langsung; lewati
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if !send(json!({"type": "heartbeat", "timestamp": now_ms()})) {
                        break;
                    }
                }
                event = bg_rx.recv() => {
                    match event {
                        Ok(ev) => {
                            if !send(json!({
                                "type": "bg_task",
                                "message": format!(
                                    "[bg-task] {} #{}: {}",
                                    ev.session_id, ev.job_id, ev.prompt
                                ),
                                "timestamp": now_ms(),
                            })) {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });
    sse_from_channel(rx).into_response()
}

/// Middleware auth token opsional. Tanpa token terkonfigurasi:
/// lewat semua (parity JS tanpa auth).
pub async fn auth_middleware(
    State(state): State<Arc<WebState>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(token) = &state.token else {
        return next.run(request).await;
    };
    let path = request.uri().path();
    let protected =
        path.starts_with("/api/") || path == "/stream-pm" || path.starts_with("/uploads/");
    if !protected {
        return next.run(request).await;
    }
    let header_ok = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v == token)
        .unwrap_or(false);
    let query_ok = query_param(request.uri(), "token")
        .map(|v| &v == token)
        .unwrap_or(false);
    if header_ok || query_ok {
        next.run(request).await
    } else {
        err(StatusCode::UNAUTHORIZED, "Unauthorized")
    }
}
