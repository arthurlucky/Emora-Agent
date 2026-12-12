//! Endpoint konten lokal: skills (root/skill), library
//! (root/library), projects (workspace/.emora_projects), metrics
//! sistem, dan terminal console.
//!
//! Parity server.js dengan sanitasi nama/path (divergensi keamanan):
//! nama skill/project tidak boleh mengandung separator/`..`, file
//! library di-guard component-wise + canonicalize (symlink keluar
//! ditolak). Terminal mempertahankan allowlist token pertama +
//! rate limit 20/menit per IP persis JS, dengan eksekusi shell penuh
//! — risikonya dicatat di RUST_MIGRATION.md (bind tanpa auth default).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Map, Value};

use crate::state::WebState;
use crate::util::{
    err, err400, err404, err500, is_safe_name, iso_now, iso_of_system_time, ok, parse_body,
    query_param, safe_join_existing,
};

// ── Skills ──────────────────────────────────────────────────────────────────

pub async fn list_skills(State(state): State<Arc<WebState>>) -> Response {
    let skill_dir = state.root.join("skill");
    if !skill_dir.is_dir() {
        return ok(json!({"success": true, "skills": []}));
    }
    let mut skills = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&skill_dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        for raw_name in names {
            let disabled = raw_name.ends_with(".disabled");
            let name = raw_name
                .strip_suffix(".disabled")
                .unwrap_or(&raw_name)
                .to_string();
            let description = std::fs::read_to_string(skill_dir.join(&raw_name).join("meta.json"))
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|meta| {
                    meta.get("description")
                        .and_then(|d| d.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            skills.push(json!({
                "name": name,
                "rawName": raw_name,
                "enabled": !disabled,
                "description": description,
            }));
        }
    }
    ok(json!({"success": true, "skills": skills}))
}

pub async fn get_skill(
    State(state): State<Arc<WebState>>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if !is_safe_name(&name) {
        return err404("Skill not found");
    }
    let skill_dir = state.root.join("skill");
    let mut target = skill_dir.join(&name);
    if !target.exists() {
        target = skill_dir.join(format!("{name}.disabled"));
    }
    if !target.is_dir() {
        return err404("Skill not found");
    }
    let content = std::fs::read_to_string(target.join("skill.md"))
        .or_else(|_| std::fs::read_to_string(target.join("SKILL.md")))
        .unwrap_or_default();
    let meta = std::fs::read_to_string(target.join("meta.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| json!({}));
    ok(json!({"success": true, "name": name, "meta": meta, "content": content}))
}

pub async fn toggle_skill(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !is_safe_name(name) {
        return err400("Invalid skill name");
    }
    let skill_dir = state.root.join("skill");
    let (old_path, new_path) = if enabled {
        (
            skill_dir.join(format!("{name}.disabled")),
            skill_dir.join(name),
        )
    } else {
        (
            skill_dir.join(name),
            skill_dir.join(format!("{name}.disabled")),
        )
    };
    // No-op tetap sukses (JS: rename hanya bila oldPath ada).
    if old_path.exists() {
        if let Err(e) = std::fs::rename(&old_path, &new_path) {
            return err500(e.to_string());
        }
    }
    ok(json!({"success": true, "name": name, "enabled": enabled}))
}

// ── Library ─────────────────────────────────────────────────────────────────

fn scan_library_files(dir: &Path, lib_dir: &Path, files: &mut Vec<Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            scan_library_files(&path, lib_dir, files);
        } else if path
            .file_name()
            .map(|n| {
                let n = n.to_string_lossy();
                n.ends_with(".txt") || n.ends_with(".md")
            })
            .unwrap_or(false)
        {
            let rel = path
                .strip_prefix(lib_dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let meta = std::fs::metadata(&path).ok();
            files.push(json!({
                "name": path.file_name().unwrap_or_default().to_string_lossy(),
                "relPath": rel,
                "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                "mtime": meta
                    .and_then(|m| m.modified().ok())
                    .map(iso_of_system_time)
                    .unwrap_or_default(),
            }));
        }
    }
}

pub async fn list_library(State(state): State<Arc<WebState>>) -> Response {
    let lib_dir = state.root.join("library");
    if !lib_dir.is_dir() {
        return ok(json!({"success": true, "topics": []}));
    }
    let mut topics = Vec::new();
    let mut topic_names: Vec<String> = std::fs::read_dir(&lib_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    topic_names.sort();
    for topic_name in topic_names {
        let topic_path = lib_dir.join(&topic_name);
        let mut sub_names: Vec<String> = std::fs::read_dir(&topic_path)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        sub_names.sort();
        let subtopics: Vec<Value> = sub_names
            .iter()
            .map(|sub| {
                let mut files = Vec::new();
                scan_library_files(&topic_path.join(sub), &lib_dir, &mut files);
                json!({"name": sub, "files": files})
            })
            .collect();
        topics.push(json!({"name": topic_name, "subtopics": subtopics}));
    }
    ok(json!({"success": true, "topics": topics}))
}

pub async fn library_file(State(state): State<Arc<WebState>>, uri: Uri) -> Response {
    let Some(rel_path) = query_param(&uri, "path").filter(|p| !p.is_empty()) else {
        return err400("path parameter required");
    };
    let lib_dir = state.root.join("library");
    // Guard component-wise + canonicalize: di luar/symlink keluar 404.
    let Some(full) = safe_join_existing(&lib_dir, &rel_path) else {
        return err404("File not found");
    };
    if !full.is_file() {
        return err404("File not found");
    }
    match std::fs::read_to_string(&full) {
        Ok(content) => ok(json!({"success": true, "path": rel_path, "content": content})),
        Err(e) => err500(e.to_string()),
    }
}

// ── Projects ────────────────────────────────────────────────────────────────

fn projects_dir(state: &WebState) -> PathBuf {
    state.workspace_dir.join(".emora_projects")
}

pub async fn list_projects(State(state): State<Arc<WebState>>) -> Response {
    let dir = projects_dir(&state);
    if !dir.is_dir() {
        return ok(json!({"success": true, "projects": []}));
    }
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.ends_with(".json"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let projects: Vec<Value> = files
        .iter()
        .map(|f| {
            let name = f.strip_suffix(".json").unwrap_or(f).to_string();
            let data = std::fs::read_to_string(dir.join(f))
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
            match data {
                Some(Value::Object(map)) => {
                    let mut out = Map::new();
                    out.insert("name".into(), json!(name));
                    for (k, v) in map {
                        out.insert(k, v);
                    }
                    Value::Object(out)
                }
                _ => json!({"name": name}),
            }
        })
        .collect();
    ok(json!({"success": true, "projects": projects}))
}

pub async fn get_project(
    State(state): State<Arc<WebState>>,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if !is_safe_name(&name) {
        return err404("Project not found");
    }
    let file = projects_dir(&state).join(format!("{name}.json"));
    match std::fs::read_to_string(&file)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    {
        Some(project) => ok(json!({"success": true, "project": project})),
        None if !file.exists() => err404("Project not found"),
        None => err500("Project file rusak (JSON tidak valid)"),
    }
}

/// POST /api/projects {projectName, tasks} — frontend memanggilnya
/// tapi server.js tidak punya route ini; bentuk file mengikuti
/// tool project_manager create_plan.
pub async fn create_project(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let Some(project_name) = body
        .get("projectName")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    else {
        return err400("projectName required");
    };
    if !is_safe_name(project_name) {
        return err400("Invalid project name");
    }
    let tasks_in = body
        .get("tasks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let tasks: Vec<Value> = tasks_in
        .into_iter()
        .map(|t| match t {
            Value::Object(mut map) => {
                map.entry("status".to_string())
                    .or_insert_with(|| json!("PENDING"));
                map.entry("context".to_string())
                    .or_insert_with(|| json!(""));
                Value::Object(map)
            }
            other => json!({"description": other, "status": "PENDING", "context": ""}),
        })
        .collect();
    let now = iso_now();
    let plan = json!({
        "project_name": project_name,
        "tasks": tasks,
        "created_at": now,
        "updated_at": now,
    });
    let dir = projects_dir(&state);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return err500(e.to_string());
    }
    let raw = serde_json::to_string_pretty(&plan).unwrap_or_default();
    if let Err(e) = std::fs::write(dir.join(format!("{project_name}.json")), raw) {
        return err500(e.to_string());
    }
    let mut project = plan.clone();
    project["name"] = json!(project_name);
    ok(json!({"success": true, "project": project}))
}

// ── Metrics ─────────────────────────────────────────────────────────────────

fn proc_value(path: &str, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            return Some(rest.trim().trim_start_matches(':').trim().to_string());
        }
    }
    None
}

pub async fn system_metrics() -> Response {
    // Linux: baca /proc. Platform lain: fallback wajar (nol/Generic).
    let mem_kb = |key: &str| -> u64 {
        proc_value("/proc/meminfo", key)
            .and_then(|v| v.split_whitespace().next().map(str::to_string))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    let total = mem_kb("MemTotal");
    let free = {
        let available = mem_kb("MemAvailable");
        if available > 0 {
            available
        } else {
            mem_kb("MemFree")
        }
    };
    let used = total.saturating_sub(free);
    let percent = if total > 0 {
        ((used as f64 / total as f64) * 100.0).round() as u64
    } else {
        0
    };
    let load_avg = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|raw| raw.split_whitespace().next().map(str::to_string))
        .and_then(|v| v.parse::<f64>().ok())
        .map(|v| format!("{v:.2}"))
        .unwrap_or_else(|| "0.00".to_string());
    let uptime = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|raw| raw.split_whitespace().next().map(str::to_string))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    let cpu_model =
        proc_value("/proc/cpuinfo", "model name").unwrap_or_else(|| "Generic CPU".to_string());
    let cpus_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    };
    ok(json!({
        "success": true,
        "timestamp": crate::util::now_ms(),
        "platform": platform,
        "arch": arch,
        "uptime": uptime,
        "cpusCount": cpus_count,
        "cpuModel": cpu_model,
        "loadAvg": load_avg,
        "memory": {
            "total": total,
            "free": free,
            "used": used,
            "percent": percent,
        },
    }))
}

// ── Terminal ────────────────────────────────────────────────────────────────

const TERMINAL_ALLOWED: &[&str] = &[
    "ls", "cat", "echo", "pwd", "find", "grep", "head", "tail", "wc", "node", "npm", "python",
    "python3", "pip", "pip3", "git", "curl", "wget", "ps", "top", "df", "du", "free", "uname",
    "which", "type", "env", "printenv", "date", "uptime", "whoami", "mkdir", "rm", "cp", "mv",
    "touch", "chmod",
];

fn terminal_allowed(command: &str) -> bool {
    let first = command
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();
    TERMINAL_ALLOWED
        .iter()
        .any(|p| first == *p || first.ends_with(&format!("/{p}")))
}

pub async fn terminal_exec(
    State(state): State<Arc<WebState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err500(e),
    };
    let command = body
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if command.trim().is_empty() {
        return err400("Command is required");
    }
    if state.terminal_rate_limited(&addr.ip().to_string()) {
        return err(
            StatusCode::TOO_MANY_REQUESTS,
            "Rate limit: maks 20 perintah/menit.",
        );
    }
    if !terminal_allowed(&command) {
        let token = command.split_whitespace().next().unwrap_or("");
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({
                "error": format!("Perintah tidak diizinkan: {token}"),
                "hint": "Hanya perintah aman yang diizinkan (ls, cat, git, node, npm, python, dll.)",
            })),
        )
            .into_response();
    }

    // Eksekusi shell penuh cwd=root timeout 30s (parity childExec JS;
    // allowlist hanya memeriksa token pertama — lihat catatan risiko).
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", &command]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", &command]);
        c
    };
    cmd.current_dir(&state.root).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await;
    match output {
        Ok(Ok(out)) => {
            let exit_code = out.status.code().unwrap_or(1);
            ok(json!({
                "success": out.status.success(),
                "command": command,
                "stdout": String::from_utf8_lossy(&out.stdout),
                "stderr": String::from_utf8_lossy(&out.stderr),
                "exitCode": exit_code,
            }))
        }
        Ok(Err(e)) => ok(json!({
            "success": false,
            "command": command,
            "stdout": "",
            "stderr": e.to_string(),
            "exitCode": 1,
        })),
        Err(_) => ok(json!({
            "success": false,
            "command": command,
            "stdout": "",
            "stderr": "Command timeout setelah 30 detik.",
            "exitCode": 1,
        })),
    }
}
