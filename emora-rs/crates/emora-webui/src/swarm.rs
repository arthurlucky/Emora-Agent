//! Swarm API: container subagent di root/.emora/containers/{id} —
//! port `swarm/manager.js` + route swarm server.js.
//!
//! Divergensi: id disanitasi (JS path traversal), config GET
//! me-redact `model_api`/`telegram_token` dan POST tidak menimpa
//! secret asli dengan nilai ter-redact, start men-spawn binary Rust
//! ini (`gateway run`, pola CLI Fase 5/7) bukan watchdog Node, dan
//! chat membangun engine per-request dengan env override container
//! tanpa mutasi env global (JS memutasi process.env + restore).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::{json, Map, Value};

use emora_engine::{ChatConfig, ChatEngine, SessionStore};
use emora_provider::{create_llm, CreateOptions};
use emora_tools::ToolContext;

use crate::chat::ask_blocking;
use crate::state::WebState;
use crate::util::{
    err400, err500, is_redacted_value, is_secret_key, is_valid_container_id, ok, parse_body,
    redact_value, truthy_str,
};

fn containers_dir(root: &Path) -> PathBuf {
    root.join(".emora/containers")
}

fn container_dir(root: &Path, id: &str) -> PathBuf {
    containers_dir(root).join(id)
}

/// ensureContainer JS: memory/, gateways.config.json, AGENT.md,
/// SOUL.md (hanya yang belum ada).
fn ensure_container(root: &Path, id: &str) -> Result<PathBuf, String> {
    let dir = container_dir(root, id);
    std::fs::create_dir_all(dir.join("memory")).map_err(|e| e.to_string())?;
    let defaults: [(&str, String); 3] = [
        (
            "gateways.config.json",
            serde_json::to_string_pretty(&json!({"enabled": false, "platforms": {}}))
                .unwrap_or_default(),
        ),
        ("AGENT.md", "You are a specialized Swarm Agent.".into()),
        ("SOUL.md", "Act intelligently and precisely.".into()),
    ];
    for (name, content) in defaults {
        let path = dir.join(name);
        if !path.exists() {
            std::fs::write(&path, content).map_err(|e| e.to_string())?;
        }
    }
    Ok(dir)
}

fn pid_alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        pid > 0 && Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn read_pid(dir: &Path) -> Option<i32> {
    std::fs::read_to_string(dir.join("gateway.pid"))
        .ok()
        .and_then(|raw| raw.trim().parse::<i32>().ok())
}

/// Config mentah container (config.json) atau default JS.
fn raw_container_config(root: &Path, id: &str) -> Value {
    let file = container_dir(root, id).join("config.json");
    std::fs::read_to_string(&file)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| {
            json!({
                "model_provider": "gemini",
                "model_name": "gemini-1.5-flash",
                "model_url": "",
                "model_api": "",
                "gateway_enabled": false,
                "telegram_token": "",
            })
        })
}

fn body_id(headers: &HeaderMap, body: &Bytes) -> Result<Value, Response> {
    parse_body(headers, body).map_err(err500)
}

/// Ambil + validasi id dari body {id}: kosong → 400 persis JS,
/// tidak valid → 400 sanitasi.
fn require_id(body: &Value) -> Result<String, Response> {
    let Some(id) = truthy_str(body, "id") else {
        return Err(err400("Container ID is required"));
    };
    if !is_valid_container_id(id) {
        return Err(err400("ID container tidak valid (huruf/angka/-/_ saja)."));
    }
    Ok(id.to_string())
}

fn require_path_id(id: &str) -> Result<(), Response> {
    if is_valid_container_id(id) {
        Ok(())
    } else {
        Err(err400("ID container tidak valid (huruf/angka/-/_ saja)."))
    }
}

// ── List / create / start / stop / delete ───────────────────────────────────

pub async fn swarm_list(State(state): State<Arc<WebState>>) -> Response {
    let base = containers_dir(&state.root);
    let mut ids: Vec<String> = std::fs::read_dir(&base)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    let list: Vec<Value> = ids
        .iter()
        .map(|id| {
            let dir = base.join(id);
            let pid = read_pid(&dir).filter(|p| pid_alive(*p));
            let logs: Vec<String> = std::fs::read_to_string(dir.join("out.log"))
                .map(|raw| {
                    let lines: Vec<&str> = raw.split('\n').collect();
                    let start = lines.len().saturating_sub(15);
                    lines[start..].iter().map(|s| s.to_string()).collect()
                })
                .unwrap_or_default();
            json!({
                "id": id,
                "status": if pid.is_some() { "running" } else { "stopped" },
                "pid": pid,
                "logs": logs,
            })
        })
        .collect();
    ok(json!(list))
}

pub async fn swarm_create(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match body_id(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = match require_id(&body) {
        Ok(id) => id,
        Err(r) => return r,
    };
    match ensure_container(&state.root, &id) {
        Ok(_) => ok(json!({"success": true, "message": format!("Container {id} created.")})),
        Err(e) => err500(e),
    }
}

pub async fn swarm_start(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match body_id(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = match require_id(&body) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let dir = match ensure_container(&state.root, &id) {
        Ok(d) => d,
        Err(e) => return err500(e),
    };
    if let Some(pid) = read_pid(&dir) {
        if pid_alive(pid) {
            return err400("Container is already running");
        }
        let _ = std::fs::remove_file(dir.join("gateway.pid"));
    }
    let config = raw_container_config(&state.root, &id);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("emora-rs"));
    let out_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("out.log"))
        .ok();
    let err_log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("err.log"))
        .ok();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["gateway", "run", "--root"])
        .arg(&state.root)
        .current_dir(&state.root)
        .env("NAME", format!("Emora-{id}"))
        .env("EMORA_MEMORY_DIR", dir.join("memory"))
        .env("EMORA_GATEWAY_CONFIG", dir.join("gateways.config.json"))
        .env("EMORA_AGENT_PATH", dir.join("AGENT.md"))
        .env("EMORA_SOUL_PATH", dir.join("SOUL.md"))
        .env("EMORA_CRON_FILE", dir.join("jobs.json"))
        .env("EMORA_PID_FILE", dir.join("gateway.pid"))
        .env("EMORA_TUI_LOCK_FILE", dir.join("tui.lock"))
        .stdin(std::process::Stdio::null());
    for (cfg_key, env_key) in [
        ("model_provider", "MODEL_PROVIDER"),
        ("model_name", "MODEL_NAME"),
        ("model_url", "MODEL_URL"),
        ("model_api", "MODEL_API"),
    ] {
        if let Some(v) = config
            .get(cfg_key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            cmd.env(env_key, v);
        }
    }
    if let Some(out) = out_log {
        cmd.stdout(out);
    }
    if let Some(err) = err_log {
        cmd.stderr(err);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    match cmd.spawn() {
        Ok(child) => {
            let pid = child.id();
            let _ = std::fs::write(dir.join("gateway.pid"), pid.to_string());
            ok(json!({"success": true, "pid": pid}))
        }
        Err(e) => err400(e.to_string()),
    }
}

fn stop_container(root: &Path, id: &str) -> Result<(), String> {
    let dir = container_dir(root, id);
    let pid = read_pid(&dir).ok_or("Container is not running or already stopped")?;
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .arg(pid.to_string())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
    let _ = std::fs::remove_file(dir.join("gateway.pid"));
    Ok(())
}

pub async fn swarm_stop(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match body_id(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = match require_id(&body) {
        Ok(id) => id,
        Err(r) => return r,
    };
    match stop_container(&state.root, &id) {
        Ok(()) => ok(json!({"success": true})),
        Err(message) => err400(message),
    }
}

pub async fn swarm_delete(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match body_id(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = match require_id(&body) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let _ = stop_container(&state.root, &id);
    let dir = container_dir(&state.root, &id);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => ok(json!({"success": true, "message": format!("Container {id} deleted.")})),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            ok(json!({"success": true, "message": format!("Container {id} deleted.")}))
        }
        Err(e) => err500(e.to_string()),
    }
}

// ── Config ──────────────────────────────────────────────────────────────────

pub async fn swarm_get_config(
    State(state): State<Arc<WebState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(r) = require_path_id(&id) {
        return r;
    }
    // Divergensi: JS plaintext; Rust redact model_api/telegram_token.
    ok(redact_value(&raw_container_config(&state.root, &id)))
}

pub async fn swarm_post_config(
    State(state): State<Arc<WebState>>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_path_id(&id) {
        return r;
    }
    let body = match body_id(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let dir = container_dir(&state.root, &id);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return err500(e.to_string());
    }
    // Merge di atas config lama: nilai secret ter-redact yang dikirim
    // balik frontend tidak menimpa secret asli.
    let existing = raw_container_config(&state.root, &id);
    let mut merged: Map<String, Value> = existing.as_object().cloned().unwrap_or_default();
    if let Some(incoming) = body.as_object() {
        for (key, value) in incoming {
            if is_secret_key(key) {
                if let Some(s) = value.as_str() {
                    if is_redacted_value(s) {
                        continue;
                    }
                }
            }
            merged.insert(key.clone(), value.clone());
        }
    }
    let config = Value::Object(merged);
    let raw = serde_json::to_string_pretty(&config).unwrap_or_default();
    if let Err(e) = std::fs::write(dir.join("config.json"), raw) {
        return err500(e.to_string());
    }
    // gateways.config.json turunan (updateContainerConfig JS).
    let gateway_enabled = config
        .get("gateway_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let gateways = json!({
        "enabled": gateway_enabled,
        "platforms": {
            "telegram": {
                "type": "telegram",
                "enabled": gateway_enabled,
                "token": config.get("telegram_token").and_then(|v| v.as_str()).unwrap_or(""),
                "allowedUsers": [],
                "maxUsers": 0,
                "extra": {},
            }
        }
    });
    let raw = serde_json::to_string_pretty(&gateways).unwrap_or_default();
    if let Err(e) = std::fs::write(dir.join("gateways.config.json"), raw) {
        return err500(e.to_string());
    }
    ok(json!({"success": true}))
}

// ── Chat ────────────────────────────────────────────────────────────────────

/// Bangun engine swarm per-request: memory/agent/soul container +
/// provider/model dari config container, tanpa mutasi env global.
fn build_swarm_engine(
    state: &Arc<WebState>,
    id: &str,
    dir: &Path,
    config: &Value,
) -> Result<ChatEngine, String> {
    if let Some(factory) = &state.swarm_engine_factory {
        return factory(id, dir, config);
    }
    let cfg_str = |key: &str| {
        config
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut overrides: Vec<(String, String)> = vec![
        ("NAME".into(), format!("Emora-{id}")),
        (
            "EMORA_MEMORY_DIR".into(),
            dir.join("memory").display().to_string(),
        ),
        (
            "EMORA_AGENT_PATH".into(),
            dir.join("AGENT.md").display().to_string(),
        ),
        (
            "EMORA_SOUL_PATH".into(),
            dir.join("SOUL.md").display().to_string(),
        ),
    ];
    for (cfg_key, env_key) in [
        ("model_provider", "MODEL_PROVIDER"),
        ("model_name", "MODEL_NAME"),
        ("model_url", "MODEL_URL"),
        ("model_api", "MODEL_API"),
    ] {
        if let Some(v) = cfg_str(cfg_key) {
            overrides.push((env_key.into(), v));
        }
    }
    let pairs: Vec<(&str, &str)> = overrides
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let env = state.env().with_overrides(pairs);

    let registry = Arc::new(emora_extensions::build_registry(&state.ext));
    let definitions = emora_extensions::tool_definitions(&registry);
    let opts = CreateOptions {
        api_key: cfg_str("model_api"),
        model: cfg_str("model_name"),
        url: cfg_str("model_url"),
        ..Default::default()
    };
    let provider = cfg_str("model_provider").unwrap_or_else(|| "gemini".to_string());
    let llm = create_llm(&env, definitions, Some(&provider), &opts).map_err(|e| e.message)?;
    let llm: Arc<dyn emora_engine::ChatLlm> = Arc::new(llm);
    let hooks = emora_extensions::build_hooks_with_llm(&state.ext, llm.clone());

    let mut cfg = ChatConfig::from_env(state.root.clone(), &env);
    cfg.memory_dir = dir.join("memory");
    cfg.name = format!("Emora-{id}");
    cfg.agent_path_override = Some(dir.join("AGENT.md"));
    cfg.soul_path_override = Some(dir.join("SOUL.md"));
    let mut tool_ctx = ToolContext::new(state.root.clone());
    tool_ctx.session_id = format!("swarm_{id}");
    Ok(ChatEngine::new(cfg, llm, registry, tool_ctx).with_hooks(hooks))
}

pub async fn swarm_chat(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match body_id(&headers, &body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (Some(id), Some(message)) = (truthy_str(&body, "id"), truthy_str(&body, "message")) else {
        return err400("id and message required");
    };
    if !is_valid_container_id(id) {
        return err400("ID container tidak valid (huruf/angka/-/_ saja).");
    }
    let id = id.to_string();
    let message = message.to_string();
    let dir = container_dir(&state.root, &id);
    let config = raw_container_config(&state.root, &id);
    let session_id = format!("swarm_{id}");

    let engine = match build_swarm_engine(&state, &id, &dir, &config) {
        Ok(e) => e,
        Err(e) => return err500(e),
    };
    SessionStore::new(dir.join("memory")).touch_session(&session_id, Some(&message));
    let env_override: HashMap<String, String> = [
        ("NAME".to_string(), format!("Emora-{id}")),
        (
            "EMORA_AGENT_PATH".to_string(),
            dir.join("AGENT.md").display().to_string(),
        ),
        (
            "EMORA_SOUL_PATH".to_string(),
            dir.join("SOUL.md").display().to_string(),
        ),
    ]
    .into_iter()
    .collect();
    match ask_blocking(engine, session_id.clone(), message, env_override, None).await {
        Ok(content) => ok(json!({
            "type": "swarm_chat",
            "content": content,
            "sessionId": session_id,
        })),
        Err(e) => err500(e),
    }
}
