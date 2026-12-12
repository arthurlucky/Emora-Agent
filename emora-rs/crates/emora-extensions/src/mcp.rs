//! MCP client (stdio / Streamable HTTP / SSE legacy) + MCP server
//! (stdio / SSE) — port `mcp/mcp_client.js`, `tools/mcp_bridge.js`,
//! dan `cli/cmd-mcp.js` runAsServer (diperbaiki: header ke stderr,
//! initialize/ping/tools nyata, error -32601/-32700).
//!
//! Divergensi: inputSchema diteruskan utuh (JS konversi zod lossy);
//! type sse client diimplementasikan (JS tidak pernah mem-bridge).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::plugin;
use crate::util;

pub const PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Clone, Default)]
pub struct McpServerConfig {
    pub name: String,
    pub kind: String, // stdio|http|sse
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub headers: HashMap<String, String>,
    pub insecure_tls: bool,
    pub enabled: bool,
    pub from_plugin: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct McpConfig {
    pub servers: Vec<McpServerConfig>,
    pub emora_as_server_enabled: bool,
    pub emora_as_server_transport: String,
    pub emora_as_server_port: u16,
    pub raw: Value,
}

pub fn config_path(root: &Path) -> PathBuf {
    root.join("mcp/mcp.config.json")
}

fn parse_server(v: &Value) -> Option<McpServerConfig> {
    let name = v.get("name")?.as_str()?.to_string();
    let kind = v
        .get("type")
        .and_then(|t| t.as_str())
        .unwrap_or(if v.get("url").is_some() {
            "http"
        } else {
            "stdio"
        })
        .to_string();
    let str_map = |key: &str| -> HashMap<String, String> {
        v.get(key)
            .and_then(|o| o.as_object())
            .map(|o| {
                o.iter()
                    .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(McpServerConfig {
        name,
        kind,
        command: v
            .get("command")
            .and_then(|c| c.as_str())
            .map(str::to_string),
        args: v
            .get("args")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        env: str_map("env"),
        cwd: v.get("cwd").and_then(|c| c.as_str()).map(str::to_string),
        url: v.get("url").and_then(|c| c.as_str()).map(str::to_string),
        headers: str_map("headers"),
        insecure_tls: v
            .get("insecureTLS")
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        enabled: v.get("enabled").and_then(|b| b.as_bool()).unwrap_or(true),
        from_plugin: None,
    })
}

pub fn load_config(root: &Path) -> McpConfig {
    let raw = util::read_json(&config_path(root)).unwrap_or_else(|| json!({"servers": []}));
    let servers = raw
        .get("servers")
        .and_then(|s| s.as_array())
        .map(|a| a.iter().filter_map(parse_server).collect())
        .unwrap_or_default();
    let eas = raw.get("emora_as_server").cloned().unwrap_or(json!({}));
    McpConfig {
        servers,
        emora_as_server_enabled: eas
            .get("enabled")
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        emora_as_server_transport: eas
            .get("transport")
            .and_then(|t| t.as_str())
            .unwrap_or("stdio")
            .to_string(),
        emora_as_server_port: eas.get("port").and_then(|p| p.as_u64()).unwrap_or(3099) as u16,
        raw,
    }
}

pub fn save_config(root: &Path, cfg: &McpConfig) -> Result<(), String> {
    util::write_json_pretty(&config_path(root), &cfg.raw)
}

/// Server dari plugin (.mcp.json / manifest mcpServers), prefix
/// `<pluginId>_<nama>`, skip plugin disabled.
pub fn plugin_servers(root: &Path) -> Vec<McpServerConfig> {
    let mut out = Vec::new();
    for info in plugin::list_plugins(root)
        .into_iter()
        .filter_map(|r| r.ok())
    {
        if info.disabled {
            continue;
        }
        for (name, def) in plugin::mcp_servers_of(&info.dir, &info.manifest) {
            let prefixed: String = format!("{}_{}", info.id, name)
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let mut v = def.clone();
            if let Some(obj) = v.as_object_mut() {
                obj.insert("name".into(), json!(prefixed));
                if obj.contains_key("url") && !obj.contains_key("type") {
                    obj.insert("type".into(), json!("http"));
                }
            }
            if let Some(mut srv) = parse_server(&v) {
                srv.from_plugin = Some(info.id.clone());
                out.push(srv);
            }
        }
    }
    out
}

pub fn all_servers(root: &Path) -> Vec<McpServerConfig> {
    let mut servers: Vec<McpServerConfig> = load_config(root)
        .servers
        .into_iter()
        .filter(|s| s.enabled)
        .collect();
    servers.extend(plugin_servers(root));
    servers
}

// ── Client ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct McpToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

enum Transport {
    Stdio {
        child: Child,
        stdin: std::process::ChildStdin,
        lines: std::sync::mpsc::Receiver<String>,
        stderr_tail: Arc<Mutex<Vec<String>>>,
    },
    Http {
        url: String,
        headers: Vec<(String, String)>,
        insecure_tls: bool,
        session_id: Option<String>,
    },
    Sse {
        post_url: String,
        headers: Vec<(String, String)>,
        insecure_tls: bool,
        lines: std::sync::mpsc::Receiver<String>,
    },
}

pub struct McpClient {
    pub name: String,
    pub kind: String,
    transport: Mutex<Transport>,
    next_id: Mutex<u64>,
}

fn flatten_content(result: &Value) -> String {
    let parts = result
        .get("content")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    let text = parts
        .iter()
        .map(|p| {
            if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                p.get("text")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                p.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        "(no output)".to_string()
    } else {
        text
    }
}

impl McpClient {
    pub fn connect(
        srv: &McpServerConfig,
        vars: &HashMap<String, String>,
    ) -> Result<McpClient, String> {
        let interp = |s: &str| util::interpolate(s, vars);
        let transport = match srv.kind.as_str() {
            "stdio" => {
                let command = srv
                    .command
                    .clone()
                    .ok_or_else(|| "MCP client: 'command' wajib diisi".to_string())?;
                let mut cmd = Command::new(&command);
                cmd.args(&srv.args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                for (k, v) in &srv.env {
                    cmd.env(k, interp(v));
                }
                if let Some(cwd) = &srv.cwd {
                    cmd.current_dir(cwd);
                }
                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("gagal spawn MCP server \"{}\": {e}", srv.name))?;
                let stdin = child.stdin.take().ok_or("stdin MCP tidak ada")?;
                let stdout = child.stdout.take().ok_or("stdout MCP tidak ada")?;
                let stderr = child.stderr.take();
                let stderr_tail = Arc::new(Mutex::new(Vec::<String>::new()));
                if let Some(stderr) = stderr {
                    let tail = stderr_tail.clone();
                    std::thread::spawn(move || {
                        let reader = BufReader::new(stderr);
                        for line in reader.lines().map_while(Result::ok) {
                            let mut t = tail.lock().unwrap();
                            t.push(line);
                            if t.len() > 50 {
                                t.remove(0);
                            }
                        }
                    });
                }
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
                Transport::Stdio {
                    child,
                    stdin,
                    lines: rx,
                    stderr_tail,
                }
            }
            "http" | "streamable-http" => {
                let url = srv
                    .url
                    .clone()
                    .ok_or_else(|| "MCP http client: 'url' wajib diisi".to_string())?;
                Transport::Http {
                    url: interp(&url),
                    headers: srv
                        .headers
                        .iter()
                        .map(|(k, v)| (k.clone(), interp(v)))
                        .collect(),
                    insecure_tls: srv.insecure_tls,
                    session_id: None,
                }
            }
            "sse" => {
                // Legacy SSE: GET stream, event endpoint -> POST URL.
                let url = srv
                    .url
                    .clone()
                    .ok_or_else(|| "MCP sse client: 'url' wajib diisi".to_string())?;
                let url = interp(&url);
                let headers: Vec<(String, String)> = srv
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), interp(v)))
                    .collect();
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                let (ep_tx, ep_rx) = std::sync::mpsc::channel::<Result<String, String>>();
                let insecure = srv.insecure_tls;
                let get_url = url.clone();
                let get_headers = headers.clone();
                std::thread::spawn(move || {
                    // reqwest streaming di thread sendiri.
                    let rt = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(rt) => rt,
                        Err(e) => {
                            let _ = ep_tx.send(Err(e.to_string()));
                            return;
                        }
                    };
                    rt.block_on(async move {
                        let client = match reqwest::Client::builder()
                            .danger_accept_invalid_certs(insecure)
                            .build()
                        {
                            Ok(c) => c,
                            Err(e) => {
                                let _ = ep_tx.send(Err(e.to_string()));
                                return;
                            }
                        };
                        let mut builder =
                            client.get(&get_url).header("Accept", "text/event-stream");
                        for (k, v) in &get_headers {
                            builder = builder.header(k, v);
                        }
                        let mut resp = match builder.send().await {
                            Ok(r) => r,
                            Err(e) => {
                                let _ = ep_tx.send(Err(e.to_string()));
                                return;
                            }
                        };
                        let mut buf = String::new();
                        let mut endpoint_sent = false;
                        while let Ok(Some(chunk)) = resp.chunk().await {
                            buf.push_str(&String::from_utf8_lossy(&chunk));
                            while let Some(idx) = buf.find('\n') {
                                let line = buf[..idx].trim().to_string();
                                buf.drain(..=idx);
                                if let Some(data) = line.strip_prefix("data:") {
                                    let data = data.trim().to_string();
                                    if !endpoint_sent
                                        && (data.starts_with('/') || data.starts_with("http"))
                                    {
                                        endpoint_sent = true;
                                        let post = if data.starts_with("http") {
                                            data.clone()
                                        } else {
                                            // resolve relatif terhadap origin url
                                            let origin = get_url
                                                .splitn(4, '/')
                                                .take(3)
                                                .collect::<Vec<_>>()
                                                .join("/");
                                            format!("{origin}{data}")
                                        };
                                        let _ = ep_tx.send(Ok(post));
                                    } else if tx.send(data).is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    });
                });
                let post_url = ep_rx
                    .recv_timeout(Duration::from_secs(30))
                    .map_err(|_| "MCP SSE: timeout menunggu event endpoint".to_string())??;
                Transport::Sse {
                    post_url,
                    headers,
                    insecure_tls: srv.insecure_tls,
                    lines: rx,
                }
            }
            other => return Err(format!("Tipe MCP server tidak dikenal: {other}")),
        };
        Ok(McpClient {
            name: srv.name.clone(),
            kind: srv.kind.clone(),
            transport: Mutex::new(transport),
            next_id: Mutex::new(1),
        })
    }

    fn rpc(&self, method: &str, params: Value, notification: bool) -> Result<Value, String> {
        let id = if notification {
            None
        } else {
            let mut n = self.next_id.lock().unwrap();
            let id = *n;
            *n += 1;
            Some(id)
        };
        let payload = match id {
            Some(id) => json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            None => json!({"jsonrpc":"2.0","method":method,"params":params}),
        };
        let mut transport = self.transport.lock().unwrap();
        match &mut *transport {
            Transport::Stdio {
                stdin,
                lines,
                child,
                ..
            } => {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return Err("MCP server tidak berjalan".into());
                }
                writeln!(stdin, "{payload}").map_err(|e| e.to_string())?;
                stdin.flush().map_err(|e| e.to_string())?;
                if notification {
                    return Ok(Value::Null);
                }
                let want = id.unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(30);
                loop {
                    let remaining = deadline
                        .checked_duration_since(std::time::Instant::now())
                        .ok_or_else(|| {
                            format!("MCP timeout: \"{method}\" tidak respon dalam 30s")
                        })?;
                    let line = lines.recv_timeout(remaining).map_err(|_| {
                        format!("MCP timeout: \"{method}\" tidak respon dalam 30s / proses mati")
                    })?;
                    let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if msg.get("id").and_then(|i| i.as_u64()) == Some(want) {
                        if let Some(err) = msg.get("error") {
                            return Err(err
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or(&err.to_string())
                                .to_string());
                        }
                        return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
            }
            Transport::Http {
                url,
                headers,
                insecure_tls,
                session_id,
            } => {
                let mut h = vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    (
                        "Accept".to_string(),
                        "application/json, text/event-stream".to_string(),
                    ),
                ];
                h.extend(headers.iter().cloned());
                if let Some(sid) = session_id {
                    h.push(("Mcp-Session-Id".to_string(), sid.clone()));
                }
                let resp = util::http_sync(util::HttpRequest {
                    method: "POST".into(),
                    url: url.clone(),
                    headers: h,
                    body: Some(payload.to_string().into_bytes()),
                    timeout_secs: 30,
                    insecure_tls: *insecure_tls,
                })
                .map_err(|e| format!("MCP HTTP request gagal: {e}"))?;
                if let Some(sid) = resp.headers.get("mcp-session-id") {
                    *session_id = Some(sid.clone());
                }
                if !(200..300).contains(&resp.status) {
                    let body: String = resp.text().chars().take(300).collect();
                    return Err(format!("MCP HTTP {}: {body}", resp.status));
                }
                if notification {
                    return Ok(Value::Null);
                }
                let want = id.unwrap();
                let content_type = resp
                    .headers
                    .get("content-type")
                    .cloned()
                    .unwrap_or_default();
                let msg: Value = if content_type.contains("text/event-stream") {
                    let mut found = None;
                    for line in resp.text().lines() {
                        let line = line.trim();
                        let Some(data) = line.strip_prefix("data:") else {
                            continue;
                        };
                        if let Ok(parsed) = serde_json::from_str::<Value>(data.trim()) {
                            if parsed.get("id").and_then(|i| i.as_u64()) == Some(want) {
                                found = Some(parsed);
                                break;
                            }
                        }
                    }
                    found.ok_or_else(|| {
                        format!(
                            "MCP HTTP: tidak ada respons JSON-RPC untuk id={want} di SSE stream"
                        )
                    })?
                } else {
                    resp.json()
                        .ok_or_else(|| "MCP HTTP: respons bukan JSON valid".to_string())?
                };
                if let Some(err) = msg.get("error") {
                    return Err(err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or(&err.to_string())
                        .to_string());
                }
                Ok(msg.get("result").cloned().unwrap_or(Value::Null))
            }
            Transport::Sse {
                post_url,
                headers,
                insecure_tls,
                lines,
            } => {
                let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
                h.extend(headers.iter().cloned());
                let resp = util::http_sync(util::HttpRequest {
                    method: "POST".into(),
                    url: post_url.clone(),
                    headers: h,
                    body: Some(payload.to_string().into_bytes()),
                    timeout_secs: 30,
                    insecure_tls: *insecure_tls,
                })?;
                if !(200..300).contains(&resp.status) {
                    return Err(format!("MCP SSE POST {}: {}", resp.status, resp.text()));
                }
                if notification {
                    return Ok(Value::Null);
                }
                let want = id.unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(30);
                loop {
                    let remaining = deadline
                        .checked_duration_since(std::time::Instant::now())
                        .ok_or_else(|| format!("MCP SSE timeout: \"{method}\""))?;
                    let line = lines
                        .recv_timeout(remaining)
                        .map_err(|_| format!("MCP SSE timeout: \"{method}\""))?;
                    let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if msg.get("id").and_then(|i| i.as_u64()) == Some(want) {
                        if let Some(err) = msg.get("error") {
                            return Err(err
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or(&err.to_string())
                                .to_string());
                        }
                        return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
            }
        }
    }

    pub fn initialize(&self) -> Result<Value, String> {
        let result = self.rpc(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "emora-agent", "version": "1.0.0"}
            }),
            false,
        )?;
        let _ = self.rpc("notifications/initialized", json!({}), true);
        Ok(result)
    }

    pub fn list_tools(&self) -> Result<Vec<McpToolDef>, String> {
        let result = self.rpc("tools/list", json!({}), false)?;
        let tools = result
            .get("tools")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(tools
            .iter()
            .filter_map(|t| {
                Some(McpToolDef {
                    name: t.get("name")?.as_str()?.to_string(),
                    description: t
                        .get("description")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                        .to_string(),
                    input_schema: t
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type":"object","properties":{}})),
                })
            })
            .collect())
    }

    pub fn call_tool(&self, name: &str, args: &Value) -> Result<String, String> {
        let result = self.rpc(
            "tools/call",
            json!({"name": name, "arguments": args}),
            false,
        )?;
        let text = flatten_content(&result);
        if result
            .get("isError")
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
        {
            return Err(if text == "(no output)" {
                format!("MCP tool \"{name}\" returned an error")
            } else {
                text
            });
        }
        Ok(text)
    }

    pub fn stderr_tail(&self) -> String {
        let transport = self.transport.lock().unwrap();
        match &*transport {
            Transport::Stdio { stderr_tail, .. } => stderr_tail.lock().unwrap().join("\n"),
            _ => String::new(),
        }
    }

    pub fn close(&self) {
        let mut transport = self.transport.lock().unwrap();
        if let Transport::Stdio { child, stdin, .. } = &mut *transport {
            let _ = stdin.flush();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Ok(mut transport) = self.transport.lock() {
            if let Transport::Stdio { child, .. } = &mut *transport {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

/// Tool dinamis hasil discovery MCP.
pub struct McpTool {
    pub tool_name: String,
    pub description: String,
    pub schema: Value,
    pub server_name: String,
    pub remote_name: String,
    pub client: Arc<McpClient>,
}

impl emora_tools::Tool for McpTool {
    fn name(&self) -> &str {
        &self.tool_name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn schema(&self) -> Value {
        self.schema.clone()
    }
    fn execute(&self, _ctx: &emora_tools::ToolContext, args: &Value) -> String {
        match self.client.call_tool(&self.remote_name, args) {
            Ok(text) => text,
            Err(e) => format!(
                "❌ MCP \"{}.{}\" error: {e}",
                self.server_name, self.remote_name
            ),
        }
    }
}

pub fn sanitize_tool_name(server: &str, tool: &str) -> String {
    format!("mcp_{server}__{tool}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Discovery sekuensial semua server; log ✓/✗ seperti JS.
/// Mengembalikan (tools, client aktif {name,type}).
pub fn discover_tools(
    root: &Path,
    vars: &HashMap<String, String>,
    verbose: bool,
) -> (Vec<McpTool>, Vec<(String, String)>) {
    let mut tools = Vec::new();
    let mut active = Vec::new();
    for srv in all_servers(root) {
        match discover_one(&srv, vars) {
            Ok((client, remote)) => {
                if verbose {
                    eprintln!(
                        "  ✓ MCP server \"{}\" ({}) tersambung — {} tool dimuat{}",
                        srv.name,
                        srv.kind,
                        remote.len(),
                        srv.from_plugin
                            .as_ref()
                            .map(|p| format!(" [dari plugin: {p}]"))
                            .unwrap_or_default()
                    );
                }
                active.push((srv.name.clone(), srv.kind.clone()));
                for rt in remote {
                    let desc = format!(
                        "[MCP:{}] {}",
                        srv.name,
                        if rt.description.is_empty() {
                            &rt.name
                        } else {
                            &rt.description
                        }
                    );
                    tools.push(McpTool {
                        tool_name: sanitize_tool_name(&srv.name, &rt.name),
                        description: desc.chars().take(1024).collect(),
                        schema: rt.input_schema,
                        server_name: srv.name.clone(),
                        remote_name: rt.name,
                        client: client.clone(),
                    });
                }
            }
            Err(e) => {
                if verbose {
                    eprintln!("  ✗ MCP server \"{}\" ({}) gagal: {e}", srv.name, srv.kind);
                }
            }
        }
    }
    (tools, active)
}

pub fn discover_one(
    srv: &McpServerConfig,
    vars: &HashMap<String, String>,
) -> Result<(Arc<McpClient>, Vec<McpToolDef>), String> {
    let client = Arc::new(McpClient::connect(srv, vars)?);
    client.initialize()?;
    let tools = client.list_tools()?;
    Ok((client, tools))
}

// ── MCP server (emora mcp serve) ─────────────────────────────────────────

/// Tangani satu pesan JSON-RPC; None = notifikasi (tanpa balasan).
/// `tools` = (nama, deskripsi, skema) registry tanpa tool MCP discovery;
/// `call` mengeksekusi tool.
pub fn handle_server_message(
    line: &str,
    tools: &[(String, String, Value)],
    call: &dyn Fn(&str, &Value) -> String,
) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(_) => {
            return Some(json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": "Parse error"}
            }))
        }
    };
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let id = id?; // notifikasi: tanpa balasan
    let result = match method {
        "initialize" => json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "emora-agent", "version": "1.0.0"}
        }),
        "ping" => json!({}),
        "tools/list" => json!({
            "tools": tools.iter().map(|(name, desc, schema)| json!({
                "name": name, "description": desc, "inputSchema": schema
            })).collect::<Vec<_>>()
        }),
        "tools/call" => {
            let name = msg
                .pointer("/params/name")
                .and_then(|n| n.as_str())
                .unwrap_or("");
            let args = msg
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if tools.iter().any(|(n, _, _)| n == name) {
                let text = call(name, &args);
                json!({"content": [{"type": "text", "text": text}], "isError": false})
            } else {
                return Some(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32602, "message": format!("Tool tidak dikenal: {name}")}
                }));
            }
        }
        _ => {
            return Some(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": format!("Method tidak dikenal: {method}")}
            }))
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub fn serve_stdio(
    tools: &[(String, String, Value)],
    call: &dyn Fn(&str, &Value) -> String,
) -> Result<(), String> {
    eprintln!("EMORA MCP server (stdio) — menunggu JSON-RPC di stdin…");
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle_server_message(&line, tools, call) {
            writeln!(stdout, "{resp}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// SSE server: GET /sse -> event endpoint /message?sessionId=...,
/// POST /message -> 202, respons via SSE.
pub type ToolCallFn = Arc<dyn Fn(&str, &Value) -> String + Send + Sync>;

pub fn serve_sse(
    port: u16,
    tools: Arc<Vec<(String, String, Value)>>,
    call: ToolCallFn,
) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    eprintln!("EMORA MCP server (SSE) di http://127.0.0.1:{port}/sse");
    let sessions: Arc<Mutex<HashMap<String, std::sync::mpsc::Sender<String>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let sessions = sessions.clone();
        let tools = tools.clone();
        let call = call.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(s) => s,
                Err(_) => return,
            });
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                return;
            }
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0u8; content_length];
            let _ = reader.read_exact(&mut body);
            let parts: Vec<&str> = request_line.split_whitespace().collect();
            let (method, path) = (
                parts.first().copied().unwrap_or(""),
                parts.get(1).copied().unwrap_or(""),
            );
            if method == "GET" && path.starts_with("/sse") {
                let session_id = util::hex_encode(&util::random_bytes(8));
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                sessions.lock().unwrap().insert(session_id.clone(), tx);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n"
                );
                let _ = write!(
                    stream,
                    "event: endpoint\ndata: /message?sessionId={session_id}\n\n"
                );
                let _ = stream.flush();
                while let Ok(msg) = rx.recv() {
                    if write!(stream, "event: message\ndata: {msg}\n\n").is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
                sessions.lock().unwrap().remove(&session_id);
            } else if method == "POST" && path.starts_with("/message") {
                let session_id = path
                    .split("sessionId=")
                    .nth(1)
                    .unwrap_or("")
                    .split('&')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.flush();
                let text = String::from_utf8_lossy(&body).to_string();
                if let Some(resp) = handle_server_message(&text, &tools, &*call) {
                    if let Some(tx) = sessions.lock().unwrap().get(&session_id) {
                        let _ = tx.send(resp.to_string());
                    }
                }
            } else {
                let _ = write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
    }
    Ok(())
}
