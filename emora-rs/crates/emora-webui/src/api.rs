//! Endpoint JSON inti: health, sesi/memory, gateways, cron, config
//! (AGENT.md/SOUL.md), provider switch, bg-tasks.
//!
//! Divergensi keamanan dari server.js: config gateway di-GET dengan
//! secret ter-redact (`redact_key`), dan nilai ter-redact yang dikirim
//! balik saat POST simpan tidak menimpa secret asli. Provider switch
//! menulis config.yml (sumber config Rust), bukan .env mentah.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Map, Value};

use emora_gateway::config as gw_config;
use emora_gateway::cron::CronJob;

use crate::state::WebState;
use crate::util::{
    err, err400, err404, err500, is_redacted_value, is_secret_key, iso_now, memory_json, ok,
    parse_body, redact_value, session_json, truthy_str,
};

// ── GET /api/health ─────────────────────────────────────────────────────────

pub async fn health(State(state): State<Arc<WebState>>) -> Response {
    let env = state.env();
    ok(json!({
        "status": "ok",
        "timestamp": iso_now(),
        "port": state.port(),
        "rootDir": state.root.display().to_string(),
        "provider": emora_provider::detect_provider(&env),
        "model": env.get("MODEL_NAME").unwrap_or("default"),
    }))
}

// ── Sesi & memory ───────────────────────────────────────────────────────────

pub async fn list_sessions(State(state): State<Arc<WebState>>) -> Response {
    let sessions: Vec<Value> = state
        .session_store()
        .list_sessions()
        .iter()
        .map(session_json)
        .collect();
    ok(json!({"success": true, "sessions": sessions}))
}

pub async fn create_session(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    match state
        .session_store()
        .create_session(body.get("name").and_then(|v| v.as_str()))
    {
        Ok(info) => ok(json!({"success": true, "session": session_json(&info)})),
        Err(e) => err500(e.to_string()),
    }
}

fn renamed_session_json(state: &Arc<WebState>, id: &str) -> Result<Value, String> {
    let store = state.session_store();
    match store.get_session(id) {
        Some(info) => Ok(session_json(&info)),
        None => Err("Session tidak ditemukan.".to_string()),
    }
}

pub async fn rename_session(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if let Err(e) = state.session_store().rename_session(&id, name) {
        return err500(e);
    }
    match renamed_session_json(&state, &id) {
        Ok(session) => ok(json!({"success": true, "session": session})),
        Err(e) => err500(e),
    }
}

pub async fn delete_session(
    State(state): State<Arc<WebState>>,
    Path(id): Path<String>,
) -> Response {
    match state.session_store().delete_session(&id) {
        Ok(_) => ok(json!({"success": true, "message": format!("Session {id} deleted")})),
        Err(e) => err500(e),
    }
}

/// POST /api/session: ada id → touch + history; tanpa id → sesi baru.
pub async fn session_touch_or_create(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let store = state.session_store();
    if let Some(session_id) = truthy_str(&body, "sessionId") {
        store.touch_session(session_id, None);
        let history = store.load_session(session_id);
        ok(json!({
            "sessionId": session_id,
            "history": serde_json::to_value(&history).unwrap_or(json!([])),
            "exists": true,
        }))
    } else {
        match store.create_session(None) {
            Ok(info) => ok(json!({
                "sessionId": info.id,
                "history": [],
                "exists": false,
            })),
            Err(e) => err500(e.to_string()),
        }
    }
}

pub async fn history(
    State(state): State<Arc<WebState>>,
    Path(session_id): Path<String>,
) -> Response {
    let history = state.session_store().load_session(&session_id);
    ok(serde_json::to_value(&history).unwrap_or(json!([])))
}

pub async fn list_memory(State(state): State<Arc<WebState>>) -> Response {
    let memories: Vec<Value> = state
        .session_store()
        .list_sessions()
        .iter()
        .map(memory_json)
        .collect();
    // Frontend Chat membaca `sessions || memories`; kirim keduanya.
    ok(json!({
        "success": true,
        "memories": memories.clone(),
        "sessions": memories,
    }))
}

pub async fn get_memory(State(state): State<Arc<WebState>>, Path(id): Path<String>) -> Response {
    let history = state.session_store().load_session(&id);
    ok(json!({
        "success": true,
        "id": id,
        "history": serde_json::to_value(&history).unwrap_or(json!([])),
    }))
}

pub async fn post_memory(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let action = body.get("action").and_then(|v| v.as_str());
    let name = body.get("name").and_then(|v| v.as_str());
    let store = state.session_store();
    if action == Some("create") || (action.is_none() && name.is_some()) {
        return match store.create_session(name) {
            Ok(info) => {
                let session = session_json(&info);
                ok(json!({"success": true, "memory": session.clone(), "session": session}))
            }
            Err(e) => err500(e.to_string()),
        };
    }
    if action == Some("rename") {
        if let Some(id) = truthy_str(&body, "id") {
            if let Err(e) = store.rename_session(id, name.unwrap_or("")) {
                return err500(e);
            }
            return match renamed_session_json(&state, id) {
                Ok(session) => {
                    ok(json!({"success": true, "memory": session.clone(), "session": session}))
                }
                Err(e) => err500(e),
            };
        }
    }
    err400("Invalid memory action")
}

pub async fn delete_memory(State(state): State<Arc<WebState>>, Path(id): Path<String>) -> Response {
    match state.session_store().delete_session(&id) {
        Ok(_) => ok(json!({"success": true, "message": format!("Memory {id} deleted")})),
        Err(e) => err500(e),
    }
}

// ── Gateways ────────────────────────────────────────────────────────────────

/// Objek `config` per platform untuk frontend: extra + fields +
/// token ter-redact + allowlist dalam bentuk yang dibaca halaman
/// gateway (allowedIds/allowedNumbers string CSV, phoneNumber).
fn gateway_config_json(p: &emora_gateway::PlatformConfig) -> Value {
    let mut config = Map::new();
    for (k, v) in &p.extra {
        config.insert(k.clone(), v.clone());
    }
    for (k, v) in &p.fields {
        config.insert(k.clone(), v.clone());
    }
    if !p.token.is_empty() {
        config.insert("token".into(), json!(emora_core::redact_key(&p.token)));
    }
    let allowed = p.allowed_users();
    config.insert("allowedUsers".into(), json!(allowed));
    config.insert("allowedIds".into(), json!(allowed.join(", ")));
    config.insert("allowedNumbers".into(), json!(allowed.join(", ")));
    // Redaksi menyeluruh untuk field secret lain (botToken, appToken…).
    redact_value(&Value::Object(config))
}

pub async fn list_gateways(State(state): State<Arc<WebState>>) -> Response {
    let cfg = state.manager.load_config();
    let status: std::collections::HashMap<String, (bool, String)> = state
        .manager
        .status()
        .into_iter()
        .map(|(name, running, info)| (name, (running, info)))
        .collect();
    let gateways: Vec<Value> =
        cfg.platforms
            .iter()
            .map(|(id, p)| {
                let (running, info) = status.get(id).cloned().unwrap_or_else(|| {
                    (false, if p.enabled { "ready" } else { "disabled" }.into())
                });
                json!({
                    "id": id,
                    "name": p.name,
                    "enabled": p.enabled,
                    "running": running,
                    "info": info,
                    "config": gateway_config_json(p),
                })
            })
            .collect();
    ok(json!({"success": true, "gateways": gateways}))
}

fn split_csv(raw: &str) -> Vec<Value> {
    raw.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| json!(s))
        .collect()
}

/// Terapkan satu entri simpan frontend ke PlatformConfig yang sudah
/// ada. Nilai secret ter-redact tidak menimpa secret asli.
fn apply_gateway_save(p: &mut emora_gateway::PlatformConfig, entry: &Value) {
    if let Some(enabled) = entry.get("enabled").and_then(|v| v.as_bool()) {
        p.enabled = enabled;
    }
    let Some(config) = entry.get("config").and_then(|v| v.as_object()) else {
        return;
    };
    for (key, value) in config {
        match key.as_str() {
            "token" => {
                if let Some(token) = value.as_str() {
                    if !is_redacted_value(token) {
                        p.token = token.to_string();
                    }
                }
            }
            "allowedIds" | "allowedNumbers" => {
                if let Some(raw) = value.as_str() {
                    p.allowed_users_raw = split_csv(raw);
                }
            }
            "allowedUsers" => {
                if let Some(arr) = value.as_array() {
                    p.allowed_users_raw = arr.clone();
                }
            }
            "phoneNumber" => {
                p.extra.insert(key.clone(), value.clone());
            }
            "appId" => {
                if let Some(s) = value.as_str() {
                    p.app_id = s.to_string();
                }
            }
            "maxUsers" => {
                if let Some(n) = value.as_i64() {
                    p.max_users = n;
                }
            }
            _ => {
                if is_secret_key(key) {
                    if let Some(s) = value.as_str() {
                        if is_redacted_value(s) {
                            continue; // jangan timpa secret asli
                        }
                    }
                }
                p.extra.insert(key.clone(), value.clone());
            }
        }
    }
}

pub async fn post_gateways(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let action = body.get("action").and_then(|v| v.as_str());
    let platform = truthy_str(&body, "platform");
    if action == Some("start") {
        if let Some(platform) = platform {
            return match state.manager.start(platform).await {
                Ok(()) => ok(json!({
                    "success": true,
                    "message": format!("Gateway {platform} started."),
                })),
                Err(e) => err500(e),
            };
        }
    }
    if action == Some("stop") {
        if let Some(platform) = platform {
            return match state.manager.stop(platform).await {
                Ok(()) => ok(json!({
                    "success": true,
                    "message": format!("Gateway {platform} stopped."),
                })),
                Err(e) => err500(e),
            };
        }
    }
    if let Some(gateways) = body.get("gateways").and_then(|v| v.as_array()) {
        let mut cfg = state.manager.load_config();
        for entry in gateways {
            // JS: hanya id yang sudah ada yang diperbarui.
            if let Some(id) = entry.get("id").and_then(|v| v.as_str()) {
                if let Some(p) = cfg.platforms.get_mut(id) {
                    apply_gateway_save(p, entry);
                }
            }
        }
        cfg.enabled = cfg.platforms.values().any(|p| p.enabled);
        return match gw_config::save(&state.root, &cfg) {
            Ok(_) => ok(json!({"success": true, "message": "Gateways saved."})),
            Err(e) => err500(e),
        };
    }
    err400("Invalid gateway action/payload")
}

// ── Cron ────────────────────────────────────────────────────────────────────

pub async fn list_cron(State(state): State<Arc<WebState>>) -> Response {
    let jobs = state.manager.cron_store.list_jobs();
    ok(json!({
        "success": true,
        "jobs": serde_json::to_value(&jobs).unwrap_or(json!([])),
    }))
}

pub async fn post_cron(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let str_field = |key: &str| {
        body.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let chat_id = match body.get("chatId") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let job = CronJob {
        name: str_field("name"),
        schedule: str_field("schedule"),
        prompt: str_field("prompt"),
        platform: str_field("platform"),
        chat_id,
        guild_id: str_field("guildId"),
        enabled: body
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        last_run: None,
        run_count: 0,
    };
    match state.manager.cron_store.save_job(job) {
        Ok(saved) => {
            // Scheduler membaca store tiap tick; pastikan task jalan
            // (idempoten) supaya job baru benar-benar terjadwal.
            state.manager.start_cron();
            ok(json!({
                "success": true,
                "job": serde_json::to_value(&saved).unwrap_or(json!(null)),
            }))
        }
        Err(e) => err500(e),
    }
}

pub async fn delete_cron(State(state): State<Arc<WebState>>, Path(name): Path<String>) -> Response {
    match state.manager.cron_store.delete_job(&name) {
        Ok(()) => {
            state.manager.start_cron();
            ok(json!({"success": true}))
        }
        Err(e) => err500(e),
    }
}

// ── Config AGENT.md / SOUL.md ───────────────────────────────────────────────

pub async fn get_config(State(state): State<Arc<WebState>>) -> Response {
    let read = |name: &str| std::fs::read_to_string(state.root.join(name)).unwrap_or_default();
    let env = state.env();
    let mut out = Map::new();
    out.insert("success".into(), json!(true));
    out.insert("agent".into(), json!(read("AGENT.md")));
    out.insert("soul".into(), json!(read("SOUL.md")));
    out.insert(
        "provider".into(),
        json!(emora_provider::detect_provider(&env)),
    );
    // JS: `model: process.env.MODEL_NAME` — undefined dihilangkan JSON.
    if let Some(model) = env.get("MODEL_NAME") {
        out.insert("model".into(), json!(model));
    }
    ok(Value::Object(out))
}

pub async fn post_config(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    for (key, file) in [("agent", "AGENT.md"), ("soul", "SOUL.md")] {
        if let Some(value) = body.get(key) {
            if value.is_null() {
                continue;
            }
            let Some(text) = value.as_str() else {
                return err500(format!("{key} harus string"));
            };
            if let Err(e) = std::fs::write(state.root.join(file), text) {
                return err500(e.to_string());
            }
        }
    }
    // invalidateSystemPromptCache JS: engine dibangun per-request di
    // Rust (prompt cache per instance), jadi tidak ada cache global
    // yang perlu dibersihkan — AGENT/SOUL baru terbaca turn berikut.
    ok(json!({
        "success": true,
        "message": "Configuration saved and system prompt refreshed.",
    }))
}

// ── Provider ────────────────────────────────────────────────────────────────

fn providers_json() -> Value {
    let mut map = Map::new();
    for meta in emora_provider::PROVIDERS {
        let mut entry = Map::new();
        entry.insert("label".into(), json!(meta.label));
        entry.insert("tier".into(), json!(meta.tier));
        entry.insert("type".into(), json!(meta.kind));
        if let Some(hint) = meta.install_hint {
            entry.insert("installHint".into(), json!(hint));
        }
        map.insert(meta.key.to_string(), Value::Object(entry));
    }
    Value::Object(map)
}

fn hardcoded_models(provider: &str) -> Vec<Value> {
    match emora_provider::provider_meta(provider) {
        Some(meta) => meta
            .models
            .iter()
            .map(|m| {
                let mut v = json!({"id": m.id, "label": m.label});
                if let Some(context) = m.context {
                    v["context"] = json!(context);
                }
                if let Some(tier) = m.tier {
                    v["tier"] = json!(tier);
                }
                v
            })
            .collect(),
        None => Vec::new(),
    }
}

pub async fn get_provider(State(state): State<Arc<WebState>>) -> Response {
    let env = state.env();
    let active = emora_provider::detect_provider(&env);
    let meta = emora_provider::get_provider_meta(&env, Some(&active));
    let mut meta_json = json!({
        "key": meta.key,
        "label": meta.label,
        "tier": meta.tier,
        "type": meta.kind,
    });
    if let Some(hint) = &meta.install_hint {
        meta_json["installHint"] = json!(hint);
    }
    // Live scan + fallback hardcoded (getProviderModels JS); timeout
    // supaya endpoint tidak menggantung saat jaringan mati.
    let models = match tokio::time::timeout(
        Duration::from_secs(6),
        emora_provider::get_provider_models(&env, &active, None, &state.root),
    )
    .await
    {
        Ok(models) => models
            .iter()
            .map(|m| {
                let mut v = json!({"id": m.id, "label": m.label});
                if let Some(context) = m.context {
                    v["context"] = json!(context);
                }
                if let Some(tier) = &m.tier {
                    v["tier"] = json!(tier);
                }
                v
            })
            .collect::<Vec<_>>(),
        Err(_) => hardcoded_models(&active),
    };
    ok(json!({
        "success": true,
        "activeProvider": active,
        "meta": meta_json,
        "currentModel": env.get("MODEL_NAME").unwrap_or("default"),
        "providers": providers_json(),
        "models": models,
    }))
}

pub async fn post_provider(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let provider = truthy_str(&body, "provider").map(str::to_string);
    let model = truthy_str(&body, "model").map(str::to_string);
    let api_key = truthy_str(&body, "apiKey").map(str::to_string);

    // Divergensi: tulis config.yml (sumber config Rust), bukan .env.
    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Some(p) = &provider {
        pairs.push(("MODEL_PROVIDER".into(), p.clone()));
    }
    if let Some(m) = &model {
        pairs.push(("MODEL_NAME".into(), m.clone()));
    }
    if let Some(k) = &api_key {
        pairs.push(("MODEL_API".into(), k.clone()));
    }
    if !pairs.is_empty() {
        let mut cfg = emora_core::Config::load(&state.root);
        for (key, value) in &pairs {
            if let Err(e) = cfg.set(&state.root, key, value) {
                return err500(e.to_string());
            }
        }
    }
    // Reset LLM/factory: CLI membangun ulang deps+env snapshot.
    match (state.rebuild)(&pairs) {
        Ok((deps, env)) => {
            *state.deps.write().unwrap() = deps;
            *state.env.write().unwrap() = env;
        }
        Err(e) => return err500(e),
    }
    let env = state.env();
    let shown_provider = provider
        .as_deref()
        .or_else(|| env.get("MODEL_PROVIDER"))
        .unwrap_or("undefined");
    let shown_model = model
        .as_deref()
        .or_else(|| env.get("MODEL_NAME"))
        .unwrap_or("undefined");
    ok(json!({
        "success": true,
        "message": format!("Switched provider to {shown_provider} ({shown_model})"),
    }))
}

// ── Lainnya ─────────────────────────────────────────────────────────────────

pub async fn bg_tasks() -> Response {
    // Stub persis JS.
    ok(json!({"active": []}))
}

pub async fn api_not_found() -> Response {
    err(StatusCode::NOT_FOUND, "Not found")
}

pub fn not_found_json() -> Response {
    err404("Not found")
}
