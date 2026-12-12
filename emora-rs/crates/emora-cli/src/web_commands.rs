//! `emora --web` / `emora webui` — server WebUI axum (Fase 8),
//! padanan `startWebUI()` webui/server.js.
//!
//! Bind default parity JS: `WEBUI_HOST` 0.0.0.0, `WEBUI_PORT` 3000
//! (parseInt||3000), port auto-increment bila dipakai, tanpa auth
//! kecuali `WEBUI_TOKEN` terisi. Server tetap start walau provider
//! belum valid (getLLM JS lazy): chat mengembalikan error sampai
//! provider diperbaiki lewat POST /api/provider (rebuild deps).

use std::process::ExitCode;
use std::sync::Arc;

use emora_gateway::{GatewayDeps, Hub, Manager};
use emora_webui::WebState;

use crate::args::get_arg_value;
use crate::runtime::AppContext;
use crate::select::{error_line, warn_line};

/// `parseInt(value) || 3000` JS: ambil awalan integer, 0/NaN → 3000.
pub fn parse_js_port(raw: Option<&str>) -> u16 {
    let Some(raw) = raw else { return 3000 };
    let trimmed = raw.trim_start();
    let mut end = 0;
    for (i, c) in trimmed.char_indices() {
        if c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+')) {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    match trimmed[..end].parse::<i64>() {
        Ok(n) if n > 0 && n <= u16::MAX as i64 => n as u16,
        _ => 3000,
    }
}

async fn wait_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                match &mut term {
                    Some(s) => { s.recv().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    println!("\n[WEBUI] Menghentikan server...");
}

pub async fn cmd_web(ctx: &AppContext, args: &[String]) -> ExitCode {
    let env = ctx.env_snapshot(&[]);
    let host = get_arg_value(args, "--host")
        .filter(|h| !h.is_empty())
        .or_else(|| env.get("WEBUI_HOST").map(str::to_string))
        .unwrap_or_else(|| "0.0.0.0".to_string());
    let port_raw =
        get_arg_value(args, "--port").or_else(|| env.get("WEBUI_PORT").map(str::to_string));
    let port = parse_js_port(port_raw.as_deref());
    let token = env.get("WEBUI_TOKEN").map(str::to_string);

    let hub = Hub::new();
    // Deps awal; bila provider belum valid server tetap jalan dengan
    // factory yang mengembalikan error provider (parity getLLM lazy).
    let deps = match ctx.gateway_deps(hub.clone()) {
        Ok(deps) => deps,
        Err(e) => {
            warn_line(&format!(
                "Provider AI belum siap ({e}); WebUI tetap jalan, chat akan error sampai provider diatur (POST /api/provider atau `emora setup`)."
            ));
            let env_snapshot = env.clone();
            let message = e.clone();
            Arc::new(GatewayDeps {
                root: ctx.root.clone(),
                memory_dir: ctx.memory_dir(&env),
                env: Arc::new(move |key: &str| {
                    env_snapshot
                        .get(key)
                        .map(str::to_string)
                        .or_else(|| std::env::var(key).ok())
                }),
                engine_factory: Arc::new(move |_session_id: &str| Err(message.clone())),
                llm: None,
            })
        }
    };
    let manager = Manager::new(deps.clone(), hub.clone());

    // Rebuild setelah provider switch: deps+env baru dari config.yml
    // yang baru ditulis, pasangan baru menang atas process env basi.
    let rebuild_ctx = ctx.clone();
    let rebuild_hub = hub.clone();
    let rebuild: emora_webui::RebuildFn = Arc::new(move |pairs| {
        let deps = rebuild_ctx.gateway_deps_extra(rebuild_hub.clone(), pairs)?;
        let env = rebuild_ctx.env_snapshot(pairs);
        Ok((deps, env))
    });

    let workspace_dir = emora_tools::ToolContext::new(ctx.root.clone()).workspace_dir;
    let state = WebState::new(
        ctx.root.clone(),
        workspace_dir,
        env.clone(),
        ctx.extensions(&env),
        deps,
        hub,
        manager,
        rebuild,
        token.clone(),
    );

    let (listener, actual_port) = match emora_webui::bind(&host, port).await {
        Ok(pair) => pair,
        Err(e) => {
            error_line(&format!("[WEBUI FATAL ERROR] {e}"));
            return ExitCode::FAILURE;
        }
    };
    state.set_port(actual_port);
    println!("[WEBUI] ✅ Server running on http://{host}:{actual_port}");
    println!("[WEBUI] Root directory: {}", state.root.display());
    if emora_webui::exposed_without_token(&host, token.as_deref()) {
        warn_line(
            "WebUI bind ke jaringan tanpa auth (parity JS): siapa pun yang bisa menjangkau port ini dapat memakai chat autonomous + terminal console. Set WEBUI_TOKEN atau WEBUI_HOST=127.0.0.1 untuk membatasi.",
        );
    }
    println!("[WEBUI] Tekan Ctrl+C untuk menghentikan server.");

    match emora_webui::serve(state, listener, wait_shutdown()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error_line(&format!("[WEBUI SERVER ERROR] {e}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_port_parsing() {
        assert_eq!(parse_js_port(None), 3000);
        assert_eq!(parse_js_port(Some("8080")), 8080);
        assert_eq!(parse_js_port(Some("0")), 3000);
        assert_eq!(parse_js_port(Some("abc")), 3000);
        assert_eq!(parse_js_port(Some("  5090x")), 5090);
        assert_eq!(parse_js_port(Some("-5")), 3000);
        assert_eq!(parse_js_port(Some("99999")), 3000);
    }
}
