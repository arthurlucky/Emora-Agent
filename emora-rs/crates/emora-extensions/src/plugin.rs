//! Plugin manager + hooks runner + sidecar Node — port
//! `core/pluginManager.js` + `core/pluginHooks.js`.
//!
//! Model eksekusi entry JS legacy: sidecar Node persisten per plugin,
//! HANYA bila plugin trusted (gate keamanan; divergensi dari JS yang
//! mengeksekusi entry tanpa izin, termasuk saat `plugin list`) dan
//! `node` tersedia. Shim .mjs di-embed dan ditulis ke
//! `<root>/.emora/plugin-shim.mjs`.
//!
//! Tambahan Rust: kunci `"__plugin__:<id>": "disabled"` di
//! plugins_state.json menonaktifkan seluruh plugin (JS mengabaikan
//! kunci tak dikenal). Penghapusan hardcoded plugins/ponytail JS
//! TIDAK diport.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::util;

// ── State (plugins_state.json, flat {nama: enabled|disabled}) ───────────

fn state_path(root: &Path) -> PathBuf {
    root.join("plugins/plugins_state.json")
}

pub fn load_state(root: &Path) -> HashMap<String, String> {
    util::read_json(&state_path(root))
        .and_then(|v| v.as_object().cloned())
        .map(|o| {
            o.into_iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

pub fn save_state(root: &Path, state: &HashMap<String, String>) -> Result<(), String> {
    let obj: serde_json::Map<String, Value> = state
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    util::write_json_pretty(&state_path(root), &Value::Object(obj))
}

pub fn plugin_state_key(id: &str) -> String {
    format!("__plugin__:{id}")
}

pub fn is_enabled(root: &Path, name: &str) -> bool {
    load_state(root)
        .get(name)
        .map(|s| s != "disabled")
        .unwrap_or(true)
}

pub fn is_plugin_disabled(root: &Path, id: &str) -> bool {
    load_state(root)
        .get(&plugin_state_key(id))
        .map(|s| s == "disabled")
        .unwrap_or(false)
}

pub fn set_enabled(root: &Path, name: &str, enabled: bool) -> Result<(), String> {
    let mut state = load_state(root);
    state.insert(
        name.to_string(),
        if enabled { "enabled" } else { "disabled" }.to_string(),
    );
    save_state(root, &state)
}

// ── Trust store (plugins/.trusted-hooks.json) ────────────────────────────

fn trust_path(root: &Path) -> PathBuf {
    root.join("plugins/.trusted-hooks.json")
}

pub fn list_trusted(root: &Path) -> Vec<String> {
    util::read_json(&trust_path(root))
        .and_then(|v| v.get("trusted").and_then(|t| t.as_array()).cloned())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn is_trusted(root: &Path, id: &str) -> bool {
    list_trusted(root).iter().any(|t| t == id)
}

pub fn set_trusted(root: &Path, id: &str, trusted: bool) -> Result<(), String> {
    let mut list = list_trusted(root);
    if trusted {
        if !list.iter().any(|t| t == id) {
            list.push(id.to_string());
        }
    } else {
        list.retain(|t| t != id);
    }
    util::write_json_pretty(&trust_path(root), &json!({ "trusted": list }))
}

// ── Manifest & kapabilitas ───────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub entry: Option<String>,
    pub hooks: Option<String>,
    pub mcp_servers: Option<Value>,
    pub format: String,
}

pub fn read_manifest(plugin_dir: &Path) -> Result<Option<Manifest>, String> {
    let standard = plugin_dir.join(".claude-plugin/plugin.json");
    let legacy = plugin_dir.join("plugin.json");
    for (path, format) in [(&standard, "claude-plugin"), (&legacy, "legacy")] {
        if path.exists() {
            let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_str(&raw).map_err(|e| {
                format!(
                    "{} di \"{}\" rusak (invalid JSON): {e}",
                    path.file_name().unwrap().to_string_lossy(),
                    plugin_dir.display()
                )
            })?;
            return Ok(Some(Manifest {
                id: v.get("id").and_then(|x| x.as_str()).map(str::to_string),
                name: v.get("name").and_then(|x| x.as_str()).map(str::to_string),
                version: v
                    .get("version")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                description: v
                    .get("description")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
                entry: v.get("entry").and_then(|x| x.as_str()).map(str::to_string),
                hooks: v.get("hooks").and_then(|x| x.as_str()).map(str::to_string),
                mcp_servers: v.get("mcpServers").cloned(),
                format: format.to_string(),
            }));
        }
    }
    let pkg_path = plugin_dir.join("package.json");
    if pkg_path.exists() {
        if let Some(pkg) = util::read_json(&pkg_path) {
            let pkg_name = pkg.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let id = pkg_name.trim_start_matches('@').replace('/', "_");
            let author = match pkg.get("author") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                None => String::new(),
            };
            let _ = author;
            return Ok(Some(Manifest {
                id: if id.is_empty() { None } else { Some(id) },
                name: pkg
                    .get("displayName")
                    .and_then(|x| x.as_str())
                    .or_else(|| pkg.get("name").and_then(|x| x.as_str()))
                    .map(str::to_string),
                version: Some(
                    pkg.get("version")
                        .and_then(|x| x.as_str())
                        .unwrap_or("1.0.0")
                        .to_string(),
                ),
                description: Some(
                    pkg.get("description")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                ),
                entry: Some(
                    pkg.get("main")
                        .and_then(|x| x.as_str())
                        .unwrap_or("index.js")
                        .to_string(),
                ),
                hooks: None,
                mcp_servers: None,
                format: "package.json".into(),
            }));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone)]
pub struct Capabilities {
    pub has_entry: bool,
    pub entry_file: String,
    pub has_skills: bool,
    pub has_commands: bool,
    pub has_hooks: bool,
    pub hooks_path: PathBuf,
    pub has_mcp_file: bool,
    pub has_mcp_in_manifest: bool,
}

pub fn resolve_hooks_path(plugin_dir: &Path, manifest: Option<&Manifest>) -> PathBuf {
    if let Some(h) = manifest
        .and_then(|m| m.hooks.as_ref())
        .filter(|h| !h.trim().is_empty())
    {
        return plugin_dir.join(h.trim());
    }
    plugin_dir.join("hooks/hooks.json")
}

pub fn detect_capabilities(plugin_dir: &Path, manifest: Option<&Manifest>) -> Capabilities {
    let entry_file = manifest
        .and_then(|m| m.entry.clone())
        .unwrap_or_else(|| "index.js".to_string());
    let hooks_path = resolve_hooks_path(plugin_dir, manifest);
    Capabilities {
        has_entry: plugin_dir.join(&entry_file).exists(),
        entry_file,
        has_skills: plugin_dir.join("skills").exists(),
        has_commands: plugin_dir.join("commands").exists(),
        has_hooks: hooks_path.exists(),
        hooks_path,
        has_mcp_file: plugin_dir.join(".mcp.json").exists(),
        has_mcp_in_manifest: manifest
            .and_then(|m| m.mcp_servers.as_ref())
            .and_then(|v| v.as_object())
            .map(|o| !o.is_empty())
            .unwrap_or(false),
    }
}

impl Capabilities {
    pub fn any(&self) -> bool {
        self.has_entry
            || self.has_skills
            || self.has_commands
            || self.has_hooks
            || self.has_mcp_file
            || self.has_mcp_in_manifest
    }
}

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub caps: Capabilities,
    pub skill_count: usize,
    pub command_count: usize,
    pub mcp_server_count: usize,
    pub trusted: bool,
    pub disabled: bool,
}

pub fn sanitize_plugin_id(raw: &str) -> Result<String, String> {
    let id = raw.trim().to_lowercase();
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!("Id plugin tidak valid: {raw:?}"));
    }
    Ok(id)
}

pub fn plugin_info(root: &Path, id: &str) -> Result<PluginInfo, String> {
    let id = sanitize_plugin_id(id)?;
    let dir = root.join("plugins").join(&id);
    if !dir.is_dir() {
        return Err(format!(
            "Plugin \"{id}\" tidak ditemukan di {}.",
            dir.display()
        ));
    }
    let manifest = read_manifest(&dir)?.unwrap_or_default();
    let caps = detect_capabilities(&dir, Some(&manifest));
    if !caps.any() {
        return Err(format!(
            "Plugin \"{id}\" tidak punya kapabilitas yang dikenali EMORA. Sediakan salah satu: entry file tool (manifest \"entry\", default index.js), folder skills/<nama>/SKILL.md, folder commands/<nama>.md, hooks/hooks.json, atau .mcp.json."
        ));
    }
    let skill_count = fs::read_dir(dir.join("skills"))
        .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).count())
        .unwrap_or(0);
    let command_count = fs::read_dir(dir.join("commands"))
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_lowercase();
                    n.ends_with(".md") || n.ends_with(".toml")
                })
                .count()
        })
        .unwrap_or(0);
    let mcp_server_count = mcp_servers_of(&dir, &manifest).len();
    Ok(PluginInfo {
        trusted: is_trusted(root, &id),
        disabled: is_plugin_disabled(root, &id),
        id,
        dir,
        manifest,
        caps,
        skill_count,
        command_count,
        mcp_server_count,
    })
}

/// Semua plugin di plugins/ (tanpa mengeksekusi entry apa pun).
pub fn list_plugins(root: &Path) -> Vec<Result<PluginInfo, String>> {
    let dir = root.join("plugins");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names.iter().map(|n| plugin_info(root, n)).collect()
}

/// mcpServers dari manifest + .mcp.json (file menang, seperti JS).
pub fn mcp_servers_of(plugin_dir: &Path, manifest: &Manifest) -> Vec<(String, Value)> {
    let mut map: Vec<(String, Value)> = Vec::new();
    let mut push_obj = |obj: &serde_json::Map<String, Value>| {
        for (k, v) in obj {
            map.retain(|(name, _)| name != k);
            map.push((k.clone(), v.clone()));
        }
    };
    if let Some(obj) = manifest.mcp_servers.as_ref().and_then(|v| v.as_object()) {
        push_obj(obj);
    }
    let mcp_json = plugin_dir.join(".mcp.json");
    if mcp_json.exists() {
        match util::read_json(&mcp_json) {
            Some(v) => {
                let inner = v.get("mcpServers").cloned().unwrap_or(v);
                if let Some(obj) = inner.as_object() {
                    push_obj(obj);
                }
            }
            None => eprintln!(
                "[pluginManager] .mcp.json plugin di \"{}\" invalid, diabaikan",
                plugin_dir.display()
            ),
        }
    }
    map
}

pub fn looks_like_git_url(s: &str) -> bool {
    s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("git@")
        || s.ends_with(".git")
}

fn id_from_folder(path: &Path) -> String {
    path.file_name()
        .map(|n| {
            n.to_string_lossy()
                .to_lowercase()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn install_from_path(root: &Path, source: &Path) -> Result<PluginInfo, String> {
    if !source.is_dir() {
        return Err(format!(
            "Folder sumber tidak ditemukan: {}",
            source.display()
        ));
    }
    let manifest = read_manifest(source)?.unwrap_or_default();
    let id = sanitize_plugin_id(
        &manifest
            .id
            .clone()
            .unwrap_or_else(|| id_from_folder(source)),
    )?;
    let target = root.join("plugins").join(&id);
    util::copy_dir_recursive(source, &target)?;
    plugin_info(root, &id)
}

pub fn install_from_git(root: &Path, git_url: &str) -> Result<PluginInfo, String> {
    let repo = git_url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("plugin")
        .trim_end_matches(".git")
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let target = root.join("plugins").join(&repo);
    fs::create_dir_all(root.join("plugins")).map_err(|e| e.to_string())?;
    let status = if target.exists() {
        Command::new("git")
            .args(["-C"])
            .arg(&target)
            .arg("pull")
            .status()
    } else {
        Command::new("git")
            .arg("clone")
            .arg(git_url)
            .arg(&target)
            .status()
    }
    .map_err(|e| format!("git tidak bisa dijalankan: {e}"))?;
    if !status.success() {
        return Err(format!("git gagal untuk {git_url}"));
    }
    let manifest = read_manifest(&target)?.unwrap_or_default();
    let id = sanitize_plugin_id(&manifest.id.clone().unwrap_or_else(|| repo.clone()))?;
    if id != repo {
        let id_dir = root.join("plugins").join(&id);
        if !id_dir.exists() {
            fs::rename(&target, &id_dir).map_err(|e| e.to_string())?;
        }
    }
    plugin_info(root, &id)
}

pub fn uninstall(root: &Path, id: &str) -> Result<bool, String> {
    let id = sanitize_plugin_id(id)?;
    // Kill sidecar bila jalan.
    sidecar_stop(root, &id);
    let dir = root.join("plugins").join(&id);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    // Bersihkan state + trust plugin itu.
    let mut state = load_state(root);
    state.remove(&plugin_state_key(&id));
    save_state(root, &state)?;
    set_trusted(root, &id, false)?;
    Ok(true)
}

/// Preview command hooks (maks `max`) untuk prompt trust saat install.
pub fn hooks_preview(root: &Path, id: &str, max: usize) -> Vec<String> {
    let Ok(info) = plugin_info(root, id) else {
        return Vec::new();
    };
    let Some(cfg) = read_hooks_json(&info.caps.hooks_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(obj) = cfg.as_object() {
        for (event, entries) in obj {
            if let Some(entries) = entries.as_array() {
                for entry in entries {
                    if let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) {
                        for h in hooks {
                            if let Some(cmd) = h.get("command").and_then(|c| c.as_str()) {
                                out.push(format!("{event}: {cmd}"));
                                if out.len() >= max {
                                    return out;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

pub fn list_plugins_with_hooks(root: &Path) -> Vec<String> {
    list_plugins(root)
        .into_iter()
        .filter_map(|r| r.ok())
        .filter(|p| p.caps.has_hooks)
        .map(|p| p.id)
        .collect()
}

// ── Hooks runner ─────────────────────────────────────────────────────────

fn read_hooks_json(path: &Path) -> Option<Value> {
    let v = util::read_json(path)?;
    Some(v.get("hooks").cloned().unwrap_or(v))
}

fn substitute_vars(cmd: &str, plugin_dir: &Path) -> String {
    let dir = plugin_dir.to_string_lossy();
    cmd.replace("${CLAUDE_PLUGIN_ROOT}", &dir)
        .replace("${PLUGIN_ROOT}", &dir)
        .replace("%CLAUDE_PLUGIN_ROOT%", &dir)
        .replace("%PLUGIN_ROOT%", &dir)
}

fn hook_entry_matches(entry: &Value, tool_name: Option<&str>) -> bool {
    let Some(tool) = tool_name else {
        return true;
    };
    let Some(matcher) = entry.get("matcher").and_then(|m| m.as_str()) else {
        return true;
    };
    if matcher.is_empty() || matcher == "*" {
        return true;
    }
    match regex::Regex::new(matcher) {
        Ok(re) => re.is_match(tool),
        Err(_) => matcher == tool,
    }
}

/// Jalankan satu hook command; fail-open (None) pada error/timeout.
fn run_one_hook(
    plugin_id: &str,
    plugin_dir: &Path,
    hook_def: &Value,
    payload: &Value,
) -> Option<String> {
    if hook_def.get("type").and_then(|t| t.as_str()) != Some("command") {
        return None;
    }
    let is_win = cfg!(windows);
    let raw_cmd = if is_win {
        hook_def
            .get("commandWindows")
            .and_then(|c| c.as_str())
            .or_else(|| hook_def.get("command").and_then(|c| c.as_str()))
    } else {
        hook_def.get("command").and_then(|c| c.as_str())
    }?;
    if raw_cmd.is_empty() {
        return None;
    }
    let cmd = substitute_vars(raw_cmd, plugin_dir);
    let timeout_secs = hook_def
        .get("timeout")
        .and_then(|t| t.as_f64())
        .filter(|t| *t > 0.0)
        .unwrap_or(10.0)
        .min(30.0);
    let (shell, flag) = if is_win {
        ("cmd.exe", "/c")
    } else {
        ("/bin/sh", "-c")
    };
    let mut child = Command::new(shell)
        .args([flag, &cmd])
        .current_dir(plugin_dir)
        .env("CLAUDE_PLUGIN_ROOT", plugin_dir)
        .env("PLUGIN_ROOT", plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    // Baca stdout di thread agar timeout bisa membunuh proses.
    let mut stdout_pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout_pipe.read_to_string(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().unwrap_or_default();
                if status.success() {
                    return Some(out);
                }
                eprintln!("[pluginHooks] hook \"{plugin_id}\" gagal: exit {status}");
                return None;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    eprintln!("[pluginHooks] hook \"{plugin_id}\" timeout");
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
}

fn extract_additional_context(stdout: &str) -> String {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => {
            for cand in [
                v.pointer("/hookSpecificOutput/additionalContext"),
                v.get("additionalContext"),
                v.get("systemMessage"),
            ] {
                if let Some(s) = cand.and_then(|x| x.as_str()) {
                    return s.to_string();
                }
            }
            String::new()
        }
        Err(_) => trimmed.to_string(),
    }
}

fn extract_permission(stdout: &str) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(stdout.trim()).ok()?;
    let decision = v
        .pointer("/hookSpecificOutput/permissionDecision")
        .or_else(|| v.get("permissionDecision"))
        .and_then(|d| d.as_str())?;
    if decision != "deny" && decision != "allow" {
        return None;
    }
    let reason = v
        .pointer("/hookSpecificOutput/permissionDecisionReason")
        .or_else(|| v.get("permissionDecisionReason"))
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .to_string();
    Some((decision.to_string(), reason))
}

pub struct HookRunner {
    root: PathBuf,
    session_start_ran: Mutex<HashSet<String>>,
}

impl HookRunner {
    pub fn new(root: PathBuf) -> Self {
        HookRunner {
            root,
            session_start_ran: Mutex::new(HashSet::new()),
        }
    }

    fn trusted_plugins(&self) -> Vec<String> {
        list_trusted(&self.root)
            .into_iter()
            .filter(|id| !is_plugin_disabled(&self.root, id))
            .collect()
    }

    fn run_event(
        &self,
        event: &str,
        session_id: &str,
        prompt: &str,
        tool_name: Option<&str>,
        tool_input: Option<&Value>,
        tool_response: Option<&str>,
    ) -> String {
        let mut parts = Vec::new();
        for plugin_id in self.trusted_plugins() {
            let plugin_dir = self.root.join("plugins").join(&plugin_id);
            let manifest = read_manifest(&plugin_dir).ok().flatten();
            let hooks_path = resolve_hooks_path(&plugin_dir, manifest.as_ref());
            let Some(cfg) = read_hooks_json(&hooks_path) else {
                continue;
            };
            let Some(entries) = cfg.get(event).and_then(|e| e.as_array()) else {
                continue;
            };
            let mut payload = json!({
                "hook_event_name": event,
                "session_id": session_id,
                "cwd": self.root.to_string_lossy(),
                "prompt": prompt,
            });
            if let Some(t) = tool_name {
                payload["tool_name"] = json!(t);
            }
            if let Some(i) = tool_input {
                payload["tool_input"] = i.clone();
            }
            if let Some(r) = tool_response {
                payload["tool_response"] = json!(r);
            }
            for entry in entries {
                if !hook_entry_matches(entry, tool_name) {
                    continue;
                }
                let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) else {
                    continue;
                };
                for hook_def in hooks {
                    if let Some(stdout) = run_one_hook(&plugin_id, &plugin_dir, hook_def, &payload)
                    {
                        let ctx = extract_additional_context(&stdout);
                        if !ctx.is_empty() {
                            parts.push(format!("[plugin:{plugin_id}] {ctx}"));
                        }
                    }
                }
            }
        }
        parts.join("\n")
    }

    pub fn context_for_turn(&self, session_id: &str, prompt: &str) -> Option<String> {
        if self.trusted_plugins().is_empty() {
            return None;
        }
        let mut results = Vec::new();
        let first = {
            let mut ran = self.session_start_ran.lock().unwrap();
            ran.insert(session_id.to_string())
        };
        if first {
            let ctx = self.run_event("SessionStart", session_id, prompt, None, None, None);
            if !ctx.is_empty() {
                results.push(ctx);
            }
        }
        let ctx = self.run_event("UserPromptSubmit", session_id, prompt, None, None, None);
        if !ctx.is_empty() {
            results.push(ctx);
        }
        if results.is_empty() {
            None
        } else {
            Some(results.join("\n"))
        }
    }

    /// Ok(()) = diizinkan; Err(reason) = deny pertama menang.
    pub fn pre_tool_use(
        &self,
        session_id: &str,
        tool_name: &str,
        tool_input: &Value,
    ) -> Result<(), String> {
        for plugin_id in self.trusted_plugins() {
            let plugin_dir = self.root.join("plugins").join(&plugin_id);
            let manifest = read_manifest(&plugin_dir).ok().flatten();
            let hooks_path = resolve_hooks_path(&plugin_dir, manifest.as_ref());
            let Some(cfg) = read_hooks_json(&hooks_path) else {
                continue;
            };
            let Some(entries) = cfg.get("PreToolUse").and_then(|e| e.as_array()) else {
                continue;
            };
            let payload = json!({
                "hook_event_name": "PreToolUse",
                "session_id": session_id,
                "cwd": self.root.to_string_lossy(),
                "tool_name": tool_name,
                "tool_input": tool_input,
            });
            for entry in entries {
                if !hook_entry_matches(entry, Some(tool_name)) {
                    continue;
                }
                let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) else {
                    continue;
                };
                for hook_def in hooks {
                    if let Some(stdout) = run_one_hook(&plugin_id, &plugin_dir, hook_def, &payload)
                    {
                        if let Some((decision, reason)) = extract_permission(&stdout) {
                            if decision == "deny" {
                                return Err(if reason.is_empty() {
                                    format!("Diblokir oleh hook PreToolUse plugin \"{plugin_id}\" (tanpa alasan spesifik).")
                                } else {
                                    reason
                                });
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn post_tool_use(
        &self,
        session_id: &str,
        tool_name: &str,
        tool_input: &Value,
        tool_response: &str,
    ) -> Option<String> {
        let ctx = self.run_event(
            "PostToolUse",
            session_id,
            "",
            Some(tool_name),
            Some(tool_input),
            Some(tool_response),
        );
        if ctx.is_empty() {
            None
        } else {
            Some(ctx)
        }
    }
}

// ── Sidecar Node untuk entry JS legacy ───────────────────────────────────

pub const SHIM_SOURCE: &str = include_str!("plugin_shim.mjs");

pub fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct PluginToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

struct Sidecar {
    child: Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
}

static SIDECARS: Mutex<Option<HashMap<String, Arc<Mutex<Sidecar>>>>> = Mutex::new(None);

fn sidecars() -> std::sync::MutexGuard<'static, Option<HashMap<String, Arc<Mutex<Sidecar>>>>> {
    SIDECARS.lock().unwrap()
}

fn sidecar_key(root: &Path, plugin_id: &str) -> String {
    format!("{}\0{plugin_id}", root.display())
}

pub fn sidecar_stop(root: &Path, plugin_id: &str) {
    let mut guard = sidecars();
    if let Some(map) = guard.as_mut() {
        if let Some(sc) = map.remove(&sidecar_key(root, plugin_id)) {
            if let Ok(mut sc) = sc.lock() {
                let _ = sc.child.kill();
                let _ = sc.child.wait();
            }
        }
    }
}

fn sidecar_start(root: &Path, info: &PluginInfo) -> Result<Arc<Mutex<Sidecar>>, String> {
    {
        let guard = sidecars();
        if let Some(sc) = guard
            .as_ref()
            .and_then(|m| m.get(&sidecar_key(root, &info.id)))
        {
            return Ok(sc.clone());
        }
    }
    if !node_available() {
        return Err("node tidak ditemukan di PATH".into());
    }
    let shim_dir = root.join(".emora");
    fs::create_dir_all(&shim_dir).map_err(|e| e.to_string())?;
    let shim_path = shim_dir.join("plugin-shim.mjs");
    fs::write(&shim_path, SHIM_SOURCE).map_err(|e| e.to_string())?;
    let entry = info.dir.join(&info.caps.entry_file);
    let mut child = Command::new("node")
        .arg(&shim_path)
        .arg(&entry)
        .current_dir(&info.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("gagal spawn sidecar node: {e}"))?;
    let stdin = child.stdin.take().ok_or("stdin sidecar tidak ada")?;
    let stdout = child.stdout.take().ok_or("stdout sidecar tidak ada")?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let sc = Arc::new(Mutex::new(Sidecar {
        child,
        stdin,
        lines: rx,
    }));
    sidecars()
        .get_or_insert_with(HashMap::new)
        .insert(sidecar_key(root, &info.id), sc.clone());
    Ok(sc)
}

fn sidecar_request(
    root: &Path,
    info: &PluginInfo,
    req: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let sc = sidecar_start(root, info)?;
    let mut sc = sc.lock().map_err(|_| "sidecar lock poisoned")?;
    writeln!(sc.stdin, "{req}").map_err(|e| format!("sidecar stdin: {e}"))?;
    sc.stdin.flush().map_err(|e| e.to_string())?;
    let line = sc
        .lines
        .recv_timeout(timeout)
        .map_err(|_| "sidecar timeout / proses mati".to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("respons sidecar tidak valid: {e}"))
}

/// Daftar tool entry plugin. Hanya dipanggil untuk plugin trusted.
pub fn sidecar_list_tools(root: &Path, info: &PluginInfo) -> Result<Vec<PluginToolDef>, String> {
    let resp = sidecar_request(
        root,
        info,
        &json!({"method": "list_tools"}),
        Duration::from_secs(30),
    )?;
    if let Some(err) = resp.get("error").and_then(|e| e.as_str()) {
        return Err(err.to_string());
    }
    let tools = resp
        .get("tools")
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(tools
        .iter()
        .filter_map(|t| {
            Some(PluginToolDef {
                name: t.get("name")?.as_str()?.to_string(),
                description: t
                    .get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or("")
                    .to_string(),
                schema: t
                    .get("schema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type":"object","properties":{}})),
            })
        })
        .collect())
}

pub fn sidecar_call_tool(
    root: &Path,
    info: &PluginInfo,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    // Cek state fresh sebelum eksekusi (toggle dari proses lain).
    if is_plugin_disabled(root, &info.id) || !is_enabled(root, name) {
        return Ok(format!(
            "❌ Tool \"{name}\" sedang dinonaktifkan (plugin disable). Aktifkan: emora plugin enable {name}"
        ));
    }
    let resp = sidecar_request(
        root,
        info,
        &json!({"method": "call_tool", "name": name, "input": input}),
        Duration::from_secs(120),
    );
    match resp {
        Ok(v) => {
            if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                Ok(format!("❌ Tool plugin \"{name}\" error: {err}"))
            } else {
                match v.get("result") {
                    Some(Value::String(s)) => Ok(s.clone()),
                    Some(other) => Ok(other.to_string()),
                    None => Ok(String::new()),
                }
            }
        }
        Err(e) => {
            sidecar_stop(root, &info.id);
            Ok(format!("❌ Tool plugin \"{name}\" error: {e}"))
        }
    }
}

/// Reload = restart sidecar.
pub fn reload(root: &Path, id: &str) -> Result<PluginInfo, String> {
    sidecar_stop(root, id);
    plugin_info(root, id)
}

/// Waktu modifikasi state (untuk cek fresh bila perlu).
pub fn state_mtime(root: &Path) -> Option<SystemTime> {
    fs::metadata(state_path(root))
        .and_then(|m| m.modified())
        .ok()
}
