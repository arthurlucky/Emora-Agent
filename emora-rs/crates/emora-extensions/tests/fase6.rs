//! Test offline Fase 6: tempdir fixture, mock HTTP lokal, mock MCP
//! stdio (python), sidecar node (skip rapi bila node absen).

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::json;

use emora_extensions::artifact::{ArtifactStore, ArtifactTool};
use emora_extensions::hub::{self, HubClient};
use emora_extensions::library::{self, KnowledgeLibraryTool, ObsidianVaultTool};
use emora_extensions::mcp;
use emora_extensions::pattern;
use emora_extensions::plugin;
use emora_extensions::records;
use emora_extensions::skill::{self, SkillKind};
use emora_extensions::skill_factory::{ReadSkillTool, SkillFactoryTool};
use emora_extensions::util;
use emora_extensions::{build_hooks, build_registry_opts, Extensions};
use emora_tools::{Tool, ToolContext};

fn temp_root(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "emora-fase6-{}-{}-{}",
        std::process::id(),
        tag,
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn make_skill(root: &Path, name: &str, desc: &str) {
    write(
        &root.join("skill").join(name).join("skill.md"),
        &format!("---\nname: {name}\ndescription: {desc}\ncategories: dev, test\n---\n\n# {name}\nIsi skill {name}.\n"),
    );
    write(
        &root.join("skill").join(name).join("meta.json"),
        &json!({"name": name, "description": desc, "version": "1.0.0"}).to_string(),
    );
}

fn make_plugin(root: &Path, id: &str) {
    write(
        &root.join("plugins").join(id).join("plugin.json"),
        &json!({"id": id, "name": id, "version": "2.0.0", "description": "plugin uji"}).to_string(),
    );
    write(
        &root.join("plugins").join(id).join("skills/sapa/SKILL.md"),
        "---\ndescription: Skill sapa dari plugin\n---\nSapa user dengan ramah.\n",
    );
    write(
        &root.join("plugins").join(id).join("commands/sapa.md"),
        "---\ndescription: Command sapa\n---\nSapa: $ARGUMENTS di ${CLAUDE_PLUGIN_ROOT}\n",
    );
}

/// Mock HTTP server satu-thread: handler menerima (method, path, body)
/// dan mengembalikan (status, content-type, body).
fn mock_http<F>(handler: F) -> String
where
    F: Fn(&str, &str, &[u8]) -> (u16, &'static str, Vec<u8>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            // Baca header dulu.
            let header_end = loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break None,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break Some(pos + 4);
                        }
                    }
                    Err(_) => break None,
                }
            };
            let Some(header_end) = header_end else {
                continue;
            };
            let header = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let content_length: usize = header
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while buf.len() < header_end + content_length {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
            }
            let body = buf[header_end..].to_vec();
            let mut parts = header.split_whitespace();
            let method = parts.next().unwrap_or("GET").to_string();
            let path = parts.next().unwrap_or("/").to_string();
            let (status, ctype, resp_body) = handler(&method, &path, &body);
            let _ = write!(
                stream,
                "HTTP/1.1 {status} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp_body.len()
            );
            let _ = stream.write_all(&resp_body);
            let _ = stream.flush();
        }
    });
    format!("http://{addr}")
}

// ── Skill ────────────────────────────────────────────────────────────────

#[test]
fn skill_discovery_catalog_and_skills_dir_dedup() {
    let root = temp_root("skill-discovery");
    make_skill(&root, "alpha", "Skill alpha");
    // skills/ juga discan, dedup: skill/ menang.
    write(
        &root.join("skills/alpha/skill.md"),
        "---\ndescription: Dari skills kalah\n---\nx\n",
    );
    write(
        &root.join("skills/beta/skill.md"),
        "---\ndescription: Skill beta dari skills\n---\nx\n",
    );
    write(&root.join("skill/mati.disabled/skill.md"), "# mati\n");
    let all = skill::list_all(&root);
    let builtin: Vec<_> = all.iter().filter(|e| e.source == "builtin").collect();
    assert_eq!(builtin.len(), 2, "{builtin:?}");
    let alpha = builtin.iter().find(|e| e.name == "alpha").unwrap();
    assert_eq!(alpha.description.as_deref(), Some("Skill alpha"));
    let catalog = skill::build_catalog(&root);
    assert!(
        catalog.contains("- /alpha [skill {dev,test}]: Skill alpha"),
        "{catalog}"
    );
    assert!(catalog.contains("- /beta [skill]: Skill beta dari skills"));
    assert!(!catalog.contains("mati"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn skill_frontmatter_flat_parser() {
    let (meta, body) = skill::parse_frontmatter(
        "---\nname: 'x'\ndescription: \"halo dunia\"\nuse_knowledge: true\n---\nIsi.\n",
    );
    assert_eq!(meta["name"], "x");
    assert_eq!(meta["description"], "halo dunia");
    assert_eq!(body, "Isi.\n");
    let (meta2, body2) = skill::parse_frontmatter("tanpa frontmatter");
    assert!(meta2.is_empty());
    assert_eq!(body2, "tanpa frontmatter");
}

#[test]
fn slash_resolve_builtin_wins_dedup_command_arguments() {
    let root = temp_root("slash");
    make_skill(&root, "sapa", "Builtin sapa");
    make_plugin(&root, "plug-a");
    make_plugin(&root, "plug-b");
    // Builtin menang atas shorthand plugin.
    let c = skill::resolve_candidates(&root, "sapa");
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].source, "builtin");
    // Namespaced: dedup command > skill dalam plugin sama.
    let c = skill::resolve_candidates(&root, "plug-a:sapa");
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].kind, SkillKind::Command);
    let directive = skill::build_directive(&c[0], "Budi").unwrap();
    assert!(
        directive.contains("[MANUAL COMMAND INVOCATION"),
        "{directive}"
    );
    assert!(directive.contains("Sapa: Budi di"), "{directive}");
    assert!(
        directive.contains("[SUMBER: plugin pihak ketiga"),
        "{directive}"
    );
    assert!(!directive.contains("$ARGUMENTS"));
    // Tanpa builtin: ambigu antar plugin.
    fs::remove_dir_all(root.join("skill/sapa")).unwrap();
    let c = skill::resolve_candidates(&root, "sapa");
    assert_eq!(c.len(), 2);
    let msg = skill::format_ambiguity("sapa", &c);
    assert!(
        msg.contains("/plug-a:sapa") && msg.contains("/plug-b:sapa"),
        "{msg}"
    );
    fs::remove_dir_all(root).ok();
}

#[test]
fn slash_skill_no_arguments_substitution() {
    let root = temp_root("slash-skill");
    write(
        &root.join("skill/guide/skill.md"),
        "---\ndescription: Panduan\n---\nLiteral $ARGUMENTS tetap.\n",
    );
    let entry = skill::resolve(&root, "guide").unwrap();
    let directive = skill::build_directive(&entry, "argumen user").unwrap();
    assert!(directive.contains("Literal $ARGUMENTS tetap."));
    assert!(directive.contains("[ARGUMEN TAMBAHAN DARI USER]\nargumen user"));
    assert!(directive.contains("[MANUAL SKILL INVOCATION"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn skill_toggle_builtin() {
    let root = temp_root("toggle");
    make_skill(&root, "alpha", "A");
    assert!(!skill::toggle_builtin(&root, "alpha").unwrap());
    assert!(root.join("skill/alpha.disabled").is_dir());
    assert!(skill::list_all(&root).iter().all(|e| e.name != "alpha"));
    assert!(skill::toggle_builtin(&root, "alpha").unwrap());
    assert!(root.join("skill/alpha").is_dir());
    assert!(skill::toggle_builtin(&root, "../evil").is_err());
    fs::remove_dir_all(root).ok();
}

#[test]
fn plugin_disabled_excludes_skills() {
    let root = temp_root("plugin-disabled");
    make_plugin(&root, "plug-a");
    assert!(skill::list_all(&root)
        .iter()
        .any(|e| e.slash_name == "plug-a:sapa"));
    plugin::set_enabled(&root, &plugin::plugin_state_key("plug-a"), false).unwrap();
    assert!(skill::list_all(&root)
        .iter()
        .all(|e| e.plugin_id.as_deref() != Some("plug-a")));
    fs::remove_dir_all(root).ok();
}

// ── Hooks ────────────────────────────────────────────────────────────────

fn make_hook_plugin(root: &Path, id: &str, hooks_json: &str) {
    write(
        &root.join("plugins").join(id).join("plugin.json"),
        &json!({"id": id}).to_string(),
    );
    write(
        &root.join("plugins").join(id).join("hooks/hooks.json"),
        hooks_json,
    );
}

#[test]
fn hooks_untrusted_never_run() {
    let root = temp_root("hooks-untrusted");
    make_hook_plugin(
        &root,
        "hp",
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"echo halo-hook"}]}]}}"#,
    );
    let runner = plugin::HookRunner::new(root.clone());
    assert!(runner.context_for_turn("s1", "hai").is_none());
    plugin::set_trusted(&root, "hp", true).unwrap();
    let ctx = runner.context_for_turn("s1", "hai").unwrap();
    assert!(ctx.contains("[plugin:hp] halo-hook"), "{ctx}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn hooks_session_start_once_and_payload() {
    let root = temp_root("hooks-session");
    make_hook_plugin(
        &root,
        "hp",
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo PAYLOAD:; cat"}]}]}}"#,
    );
    plugin::set_trusted(&root, "hp", true).unwrap();
    let runner = plugin::HookRunner::new(root.clone());
    let first = runner.context_for_turn("sesi-1", "promptku").unwrap();
    assert!(
        first.contains("\"hook_event_name\":\"SessionStart\""),
        "{first}"
    );
    assert!(first.contains("\"session_id\":\"sesi-1\""));
    assert!(first.contains("\"prompt\":\"promptku\""));
    // Kedua kali sesi sama: SessionStart tidak jalan lagi.
    assert!(runner.context_for_turn("sesi-1", "lagi").is_none());
    // Sesi lain: jalan lagi.
    assert!(runner.context_for_turn("sesi-2", "hai").is_some());
    fs::remove_dir_all(root).ok();
}

#[test]
fn hooks_pre_tool_deny_matcher_and_post_context() {
    let root = temp_root("hooks-prepost");
    let deny = r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"bash dilarang"}}"#;
    let hooks = json!({"hooks": {
        "PreToolUse": [{"matcher": "^bash$", "hooks": [{"type": "command", "command": format!("echo '{deny}'")}]}],
        "PostToolUse": [{"hooks": [{"type": "command", "command": "echo '{\"additionalContext\":\"lint ok\"}'"}]}]
    }});
    make_hook_plugin(&root, "hp", &hooks.to_string());
    plugin::set_trusted(&root, "hp", true).unwrap();
    let runner = plugin::HookRunner::new(root.clone());
    let err = runner
        .pre_tool_use("s", "bash", &json!({"command": "ls"}))
        .unwrap_err();
    assert_eq!(err, "bash dilarang");
    // Matcher tidak cocok -> diizinkan.
    assert!(runner.pre_tool_use("s", "read_file", &json!({})).is_ok());
    let post = runner
        .post_tool_use("s", "bash", &json!({}), "hasil")
        .unwrap();
    assert!(post.contains("[plugin:hp] lint ok"), "{post}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn hooks_fail_open_timeout_and_error() {
    let root = temp_root("hooks-failopen");
    make_hook_plugin(
        &root,
        "hp",
        r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"sleep 2","timeout":0.2},{"type":"command","command":"exit 3"}]}]}}"#,
    );
    plugin::set_trusted(&root, "hp", true).unwrap();
    let runner = plugin::HookRunner::new(root.clone());
    let started = std::time::Instant::now();
    assert!(runner.context_for_turn("s", "hai").is_none());
    assert!(started.elapsed().as_secs() < 2);
    fs::remove_dir_all(root).ok();
}

// ── Plugin state/install/sidecar ─────────────────────────────────────────

#[test]
fn plugin_state_trust_and_install_local() {
    let root = temp_root("plugin-install");
    let src = temp_root("plugin-src");
    write(
        &src.join("myplug/plugin.json"),
        &json!({"id": "myplug", "description": "uji"}).to_string(),
    );
    write(
        &src.join("myplug/skills/x/SKILL.md"),
        "---\ndescription: X\n---\nx\n",
    );
    let info = plugin::install_from_path(&root, &src.join("myplug")).unwrap();
    assert_eq!(info.id, "myplug");
    assert_eq!(info.skill_count, 1);
    assert!(!plugin::is_trusted(&root, "myplug"));
    plugin::set_trusted(&root, "myplug", true).unwrap();
    assert!(plugin::is_trusted(&root, "myplug"));
    plugin::set_enabled(&root, "some_tool", false).unwrap();
    assert!(!plugin::is_enabled(&root, "some_tool"));
    assert!(plugin::is_enabled(&root, "tool_lain"));
    // State file format flat kompatibel JS.
    let raw = fs::read_to_string(root.join("plugins/plugins_state.json")).unwrap();
    assert!(raw.contains("\"some_tool\": \"disabled\""), "{raw}");
    assert!(plugin::uninstall(&root, "myplug").unwrap());
    assert!(!plugin::is_trusted(&root, "myplug"));
    assert!(plugin::sanitize_plugin_id("../evil").is_err());
    fs::remove_dir_all(root).ok();
    fs::remove_dir_all(src).ok();
}

#[test]
fn plugin_manifest_fallbacks() {
    let root = temp_root("plugin-manifest");
    write(
        &root.join("plugins/pkg/package.json"),
        &json!({"name": "@scope/pkg", "version": "3.0.0", "main": "main.js"}).to_string(),
    );
    write(&root.join("plugins/pkg/main.js"), "export default [];\n");
    let info = plugin::plugin_info(&root, "pkg").unwrap();
    assert_eq!(info.manifest.format, "package.json");
    assert!(info.caps.has_entry);
    assert_eq!(info.caps.entry_file, "main.js");
    fs::remove_dir_all(root).ok();
}

#[test]
fn sidecar_plain_object_tools() {
    if !plugin::node_available() {
        eprintln!("skip: node absen");
        return;
    }
    let root = temp_root("sidecar");
    write(
        &root.join("plugins/echoplug/plugin.json"),
        &json!({"id": "echoplug", "entry": "index.js"}).to_string(),
    );
    write(
        &root.join("plugins/echoplug/index.js"),
        "export default [{ name: 'echo_tool', description: 'Echo input', schema: { type: 'object', properties: { text: { type: 'string' } } }, invoke: async (input) => 'echo:' + (input.text || '') }];\n",
    );
    let info = plugin::plugin_info(&root, "echoplug").unwrap();
    // Belum trusted: registry tidak mendaftarkan tool entry.
    let ext = Extensions::new(root.clone(), HashMap::new());
    let reg = build_registry_opts(&ext, false);
    assert!(reg.get("echo_tool").is_none());
    plugin::set_trusted(&root, "echoplug", true).unwrap();
    let defs = plugin::sidecar_list_tools(&root, &info).unwrap();
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].name, "echo_tool");
    let out =
        plugin::sidecar_call_tool(&root, &info, "echo_tool", &json!({"text": "halo"})).unwrap();
    assert_eq!(out, "echo:halo");
    // Disable tool -> cek state fresh.
    plugin::set_enabled(&root, "echo_tool", false).unwrap();
    let out = plugin::sidecar_call_tool(&root, &info, "echo_tool", &json!({"text": "x"})).unwrap();
    assert!(out.contains("dinonaktifkan"), "{out}");
    plugin::sidecar_stop(&root, "echoplug");
    fs::remove_dir_all(root).ok();
}

// ── MCP ──────────────────────────────────────────────────────────────────

#[test]
fn mcp_stdio_mock_server() {
    let root = temp_root("mcp-stdio");
    let script = root.join("mock_mcp.py");
    write(
        &script,
        r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "tambah", "description": "Tambah dua angka", "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}, "b": {"type": "number"}}}}]}
    elif method == "tools/call":
        args = msg["params"]["arguments"]
        result = {"content": [{"type": "text", "text": str(args["a"] + args["b"])}], "isError": False}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": "unknown"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#,
    );
    let srv = mcp::McpServerConfig {
        name: "mock".into(),
        kind: "stdio".into(),
        command: Some("python3".into()),
        args: vec![script.to_string_lossy().to_string()],
        enabled: true,
        ..Default::default()
    };
    let (client, tools) = mcp::discover_one(&srv, &HashMap::new()).unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "tambah");
    let out = client
        .call_tool("tambah", &json!({"a": 2, "b": 3}))
        .unwrap();
    assert_eq!(out, "5");
    client.close();
    fs::remove_dir_all(root).ok();
}

#[test]
fn mcp_http_mock_and_sse_parse() {
    let base = mock_http(|_method, _path, body| {
        let msg: serde_json::Value = serde_json::from_slice(body).unwrap_or(json!({}));
        let id = msg.get("id").cloned().unwrap_or(json!(0));
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let result = match method {
            "initialize" => json!({"protocolVersion": "2024-11-05", "capabilities": {}}),
            "tools/list" => {
                json!({"tools": [{"name": "ping_tool", "description": "Ping", "inputSchema": {"type": "object", "properties": {}}}]})
            }
            "tools/call" => {
                json!({"content": [{"type": "text", "text": "pong"}], "isError": false})
            }
            _ => json!({}),
        };
        if msg.get("id").is_none() {
            return (202, "application/json", b"{}".to_vec());
        }
        // Balas sebagai SSE untuk menguji parsing.
        let payload = format!(
            "event: message\ndata: {}\n\n",
            json!({"jsonrpc": "2.0", "id": id, "result": result})
        );
        (200, "text/event-stream", payload.into_bytes())
    });
    let srv = mcp::McpServerConfig {
        name: "httpmock".into(),
        kind: "http".into(),
        url: Some(format!("{base}/mcp")),
        enabled: true,
        ..Default::default()
    };
    let (client, tools) = mcp::discover_one(&srv, &HashMap::new()).unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(client.call_tool("ping_tool", &json!({})).unwrap(), "pong");
    client.close();
}

#[test]
fn mcp_serve_handle_message() {
    let tools = vec![(
        "echo".to_string(),
        "Echo".to_string(),
        json!({"type": "object", "properties": {}}),
    )];
    let call = |name: &str, _args: &serde_json::Value| format!("hasil {name}");
    let init = mcp::handle_server_message(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        &tools,
        &call,
    )
    .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(init["result"]["serverInfo"]["name"], "emora-agent");
    let ping =
        mcp::handle_server_message(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, &tools, &call)
            .unwrap();
    assert_eq!(ping["result"], json!({}));
    let list = mcp::handle_server_message(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
        &tools,
        &call,
    )
    .unwrap();
    assert_eq!(list["result"]["tools"][0]["name"], "echo");
    let called = mcp::handle_server_message(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"echo","arguments":{}}}"#,
        &tools,
        &call,
    )
    .unwrap();
    assert_eq!(called["result"]["content"][0]["text"], "hasil echo");
    // Notifikasi tanpa balasan.
    assert!(mcp::handle_server_message(
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        &tools,
        &call
    )
    .is_none());
    let unknown = mcp::handle_server_message(
        r#"{"jsonrpc":"2.0","id":5,"method":"ngawur"}"#,
        &tools,
        &call,
    )
    .unwrap();
    assert_eq!(unknown["error"]["code"], -32601);
    let parse = mcp::handle_server_message("bukan json", &tools, &call).unwrap();
    assert_eq!(parse["error"]["code"], -32700);
}

#[test]
fn mcp_config_and_plugin_servers() {
    let root = temp_root("mcp-config");
    write(
        &root.join("mcp/mcp.config.json"),
        &json!({
            "servers": [{"name": "satu", "type": "stdio", "command": "echo", "enabled": true},
                        {"name": "mati", "type": "http", "url": "http://x", "enabled": false}],
            "emora_as_server": {"enabled": true, "transport": "sse", "port": 3099}
        })
        .to_string(),
    );
    make_plugin(&root, "plug-a");
    write(
        &root.join("plugins/plug-a/.mcp.json"),
        &json!({"mcpServers": {"remote": {"url": "https://example.com/mcp"}}}).to_string(),
    );
    let servers = mcp::all_servers(&root);
    let names: Vec<_> = servers.iter().map(|s| s.name.clone()).collect();
    assert!(names.contains(&"satu".to_string()));
    assert!(!names.contains(&"mati".to_string()));
    assert!(names.contains(&"plug-a_remote".to_string()), "{names:?}");
    let cfg = mcp::load_config(&root);
    assert!(cfg.emora_as_server_enabled);
    assert_eq!(cfg.emora_as_server_port, 3099);
    assert_eq!(
        mcp::sanitize_tool_name("srv-x", "tool.y"),
        "mcp_srv_x__tool_y"
    );
    fs::remove_dir_all(root).ok();
}

// ── Library ──────────────────────────────────────────────────────────────

fn lib_root(root: &Path) -> library::KnowledgeRoot {
    library::resolve_knowledge_root(root, &HashMap::new())
}

#[test]
fn library_crud_search_dedup() {
    let root = temp_root("library");
    let lib = lib_root(&root);
    let date = chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
    let r = library::write_entry(
        &lib,
        "pertanian",
        "padi",
        "tata_cara.txt",
        "Isi knowledge tentang padi organik yang panjang.",
        date,
        &[],
        "https://example.com/padi",
    )
    .unwrap();
    assert_eq!(
        r.rel_path,
        "library/pertanian/padi/02_01_2026/tata_cara.txt"
    );
    assert!(!r.updated);
    // Dedup sourceUrl -> update.
    let r2 = library::write_entry(
        &lib,
        "pertanian",
        "padi",
        "lain.txt",
        "Isi diperbarui tentang padi.",
        date,
        &[],
        "https://example.com/padi",
    )
    .unwrap();
    assert!(r2.updated);
    assert_eq!(library::load_index(&lib).count, 1);
    let results = library::search_index(&lib, "padi", 10, "", "");
    assert_eq!(results.len(), 1);
    assert!(results[0].score >= 1);
    let filtered = library::search_index(&lib, "", 10, "pertanian", "padi");
    assert_eq!(filtered[0].score, 20);
    let content = library::read_entry(&lib, &r.rel_path).unwrap();
    assert!(content.contains("diperbarui"));
    assert!(content.contains("source: https://example.com/padi"));
    let topics = library::list_topics(&lib);
    assert_eq!(topics["pertanian"], vec!["padi".to_string()]);
    assert!(library::library_summary(&lib).contains("Total 1 dokumen"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn library_obsidian_mode_md_wikilink() {
    let root = temp_root("library-obsidian");
    let vault = root.join("vault");
    fs::create_dir_all(vault.join("EMORA/Knowledge/pertanian/jagung")).unwrap();
    let mut vars = HashMap::new();
    vars.insert("KL_VAULT".into(), "obsidian".into());
    vars.insert(
        "OBSIDIAN_VAULT_PATH".into(),
        vault.to_string_lossy().to_string(),
    );
    let lib = library::resolve_knowledge_root(&root, &vars);
    assert_eq!(lib.mode, "obsidian");
    let r = library::write_entry(
        &lib,
        "pertanian",
        "padi",
        "catatan.txt",
        "Lihat pertanian/padi/02_01_2026/lain.md untuk detail.",
        chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(),
        &[],
        "",
    )
    .unwrap();
    assert!(r.rel_path.ends_with("catatan.md"), "{}", r.rel_path);
    let content = fs::read_to_string(&r.abs_path).unwrap();
    assert!(content.contains("[[lain]]"), "{content}");
    assert!(content.contains("## Related"), "{content}");
    assert!(content.contains("- [[jagung]]"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn library_traversal_guard_and_corrupt_catalog() {
    let root = temp_root("library-guard");
    let lib = lib_root(&root);
    assert!(library::write_entry(
        &lib,
        "../evil",
        "x",
        "f.txt",
        "isi",
        chrono::Local::now().date_naive(),
        &[],
        ""
    )
    .is_err());
    assert!(library::read_entry(&lib, "library/../../etc/passwd").is_err());
    // Catalog korup -> rebuild.
    write(&lib.root.join(".index/catalog.json"), "{rusak");
    // Paksa stale check lolos dengan mtime baru: load harus rebuild.
    let catalog = library::load_index(&lib);
    assert_eq!(catalog.count, 0);
    let raw = fs::read_to_string(lib.root.join(".index/catalog.json")).unwrap();
    assert!(raw.contains("\"count\": 0"), "{raw}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn validator_no_tavily_can_write_and_confidence_fix() {
    let v = library::validate_knowledge(
        "http://127.0.0.1:1",
        None,
        "pertanian",
        "padi",
        "konten",
        "",
    );
    assert!(v.can_write);
    assert_eq!(v.level, "unverified");
    assert!(v.warnings[0].contains("TAVILY_API_KEY"));
    // Dengan Tavily mock: confidence tidak mentok 100 berlebihan.
    let base = mock_http(|_m, _p, _b| {
        (
            200,
            "application/json",
            json!({"results": [
                {"url": "https://a", "title": "A", "content": "padi organik sawah irigasi pupuk kompos panen gabah"},
                {"url": "https://b", "title": "B", "content": "padi organik sawah irigasi pupuk kompos panen gabah"}
            ]})
            .to_string()
            .into_bytes(),
        )
    });
    let content = "padi organik sawah irigasi pupuk kompos panen gabah ".repeat(6);
    let v = library::validate_knowledge(&base, Some("key"), "pertanian", "padi", &content, "");
    assert!(v.confidence > 0 && v.confidence <= 100, "{}", v.confidence);
    assert!(v.can_write);
    let formatted = library::format_validation(&v);
    assert!(formatted.contains("Validasi: Confidence"));
}

#[test]
fn knowledge_tool_actions() {
    let root = temp_root("kl-tool");
    let tool = KnowledgeLibraryTool {
        root: root.clone(),
        vars: HashMap::new(),
        tavily_base: "http://127.0.0.1:1".into(),
        catalog_version: Arc::new(AtomicU64::new(0)),
    };
    let ctx = ToolContext::with_dirs(&root, &root);
    let out = tool.execute(&ctx, &json!({"action": "list_topics"}));
    assert!(out.contains("Library masih kosong"), "{out}");
    let out = tool.execute(
        &ctx,
        &json!({"action": "write", "topic": "pertanian", "subtopic": "padi",
                "filename": "padi.txt",
                "content": "Knowledge padi organik yang cukup panjang untuk lolos validasi minimal lima puluh karakter."}),
    );
    assert!(out.contains("✅ Knowledge berhasil disimpan"), "{out}");
    assert!(
        out.contains("validasi dilewati") || out.contains("Validasi"),
        "{out}"
    );
    let out = tool.execute(&ctx, &json!({"action": "check", "query": "padi"}));
    assert!(out.contains("Ditemukan 1 file"), "{out}");
    let out = tool.execute(
        &ctx,
        &json!({"action": "read_latest", "topic": "pertanian", "subtopic": "padi"}),
    );
    assert!(out.contains("Knowledge padi"), "{out}");
    let out = tool.execute(&ctx, &json!({"action": "collect", "query": "padi"}));
    assert!(out.contains("TAVILY_API_KEY tidak dikonfigurasi"), "{out}");
    let out = tool.execute(&ctx, &json!({"action": "rebuild_index"}));
    assert!(out.contains("1 file"), "{out}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn obsidian_tool_traversal_and_limits() {
    let root = temp_root("obsidian-tool");
    let vault = root.join("vault");
    write(
        &vault.join("Daily/note.md"),
        "halo dunia\nbaris kedua halo\n",
    );
    write(&vault.join("lain.md"), &"x".repeat(9000));
    let tool = ObsidianVaultTool {
        vault: vault.clone(),
    };
    let ctx = ToolContext::with_dirs(&root, &root);
    let out = tool.execute(&ctx, &json!({"action": "search", "query": "halo"}));
    assert!(out.contains("Daily/note.md (baris 1, 2)"), "{out}");
    let out = tool.execute(&ctx, &json!({"action": "read", "path": "../secret.md"}));
    assert!(out.contains("di luar vault"), "{out}");
    let out = tool.execute(&ctx, &json!({"action": "read", "path": "lain.md"}));
    assert!(
        out.contains("dipotong, total 9000 chars"),
        "{}",
        &out[out.len() - 60..]
    );
    let out = tool.execute(
        &ctx,
        &json!({"action": "write", "path": "baru/note.md", "content": "isi"}),
    );
    assert!(out.contains("✅ Note tersimpan"), "{out}");
    let out = tool.execute(
        &ctx,
        &json!({"action": "append", "path": "baru/note.md", "content": "tambahan"}),
    );
    assert!(out.contains("✅ Ditambahkan"), "{out}");
    assert_eq!(
        fs::read_to_string(vault.join("baru/note.md")).unwrap(),
        "isi\ntambahan"
    );
    let out = tool.execute(&ctx, &json!({"action": "tree"}));
    assert!(out.contains("📁 Daily"), "{out}");
    fs::remove_dir_all(root).ok();
}

// ── Records ──────────────────────────────────────────────────────────────

#[test]
fn records_vault_roundtrip_and_wrong_password() {
    let root = temp_root("records");
    records::set_master_password(&root, "rahasia123").unwrap();
    assert!(records::is_initialized(&root));
    assert!(records::verify_master_password(&root, "rahasia123"));
    assert!(!records::verify_master_password(&root, "salah"));
    let mut store = records::load_vault(&root, "rahasia123").unwrap();
    store["hobby"] = json!([{"fact": "Suka catur", "confidence": 0.9, "updatedAt": "2026-01-01"}]);
    records::save_vault(&root, "rahasia123", &store).unwrap();
    let loaded = records::load_vault(&root, "rahasia123").unwrap();
    assert_eq!(loaded["hobby"][0]["fact"], "Suka catur");
    assert!(records::load_vault(&root, "salah").is_err());
    // Format file persis JS.
    let vault_raw = fs::read_to_string(root.join(".emora/records.vault")).unwrap();
    for field in [
        "\"salt\"",
        "\"iv\"",
        "\"authTag\"",
        "\"data\"",
        "\"updatedAt\"",
    ] {
        assert!(vault_raw.contains(field), "{field}");
    }
    let hash_raw = fs::read_to_string(root.join(".emora/records_key.hash")).unwrap();
    assert!(hash_raw.contains("\"salt\"") && hash_raw.contains("\"hash\""));
    records::reset_vault(&root).unwrap();
    assert!(!records::is_initialized(&root));
    // Load tanpa vault -> store kosong.
    let empty = records::load_vault(&root, "apa").unwrap();
    assert_eq!(empty["hobby"], json!([]));
    fs::remove_dir_all(root).ok();
}

#[test]
fn records_signals_and_extract_mock() {
    assert!(records::has_personality_signals(&[
        "hobi saya main catur".to_string()
    ]));
    assert!(!records::has_personality_signals(&[
        "tolong hitung 2+2".to_string()
    ]));
    let root = temp_root("records-extract");
    records::set_master_password(&root, "rahasia123").unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let messages = vec!["hobi saya main catur dan teman saya Budi".to_string()];
    let n = rt
        .block_on(records::extract_and_record(
            &root,
            &messages,
            "rahasia123",
            |_system, _user| async {
                Ok(json!({
                    "hobby": [{"fact": "Suka main catur", "confidence": 0.95},
                              {"fact": "Ragu-ragu", "confidence": 0.5}],
                    "friends": [{"fact": "Temannya Budi", "confidence": 0.9}]
                })
                .to_string())
            },
        ))
        .unwrap();
    assert_eq!(n, 2);
    let store = records::load_vault(&root, "rahasia123").unwrap();
    assert_eq!(store["hobby"].as_array().unwrap().len(), 1);
    assert_eq!(store["friends"][0]["fact"], "Temannya Budi");
    fs::remove_dir_all(root).ok();
}

// ── Artifact / pattern / evaluator ───────────────────────────────────────

#[test]
fn artifact_crud_and_tool_session() {
    let root = temp_root("artifact");
    let store = ArtifactStore::new(&root);
    let a = store
        .create("sesi-1", "Laporan", "markdown", "# isi", json!({}))
        .unwrap();
    let id = a["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("ART-") && id.len() == 10);
    let updated = store.update("sesi-1", &id, "# isi v2", "revisi").unwrap();
    assert_eq!(updated["version"], 2);
    assert_eq!(
        store
            .history("sesi-1", &id)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(store.list("sesi-1").unwrap().len(), 1);
    // Sesi lain tidak melihat.
    assert!(store.get("sesi-2", &id).is_err());
    assert!(store.get("../evil", &id).is_err());
    let tool = ArtifactTool;
    let mut ctx = ToolContext::with_dirs(&root, &root);
    ctx.session_id = "sesi-1".into();
    let out = tool.execute(&ctx, &json!({"action": "list"}));
    assert!(out.contains("Laporan"), "{out}");
    let out = tool.execute(&ctx, &json!({"action": "get", "id": id}));
    assert!(out.contains("# isi v2"), "{out}");
    assert!(store.delete("sesi-1", &id).unwrap());
    fs::remove_dir_all(root).ok();
}

#[test]
fn pattern_threshold_and_ops() {
    let root = temp_root("pattern");
    let seq = vec!["read_file".to_string(), "patch".to_string()];
    for i in 1..5 {
        assert!(
            pattern::record_tool_sequence(&root, "s", &seq).is_none(),
            "{i}"
        );
    }
    assert_eq!(
        pattern::record_tool_sequence(&root, "s", &seq).as_deref(),
        Some("read_file>patch")
    );
    let p = pattern::get_pattern(&root, "read_file>patch").unwrap();
    assert_eq!(p["count"], 5);
    pattern::mark_skill_created(&root, "read_file>patch", "skill_x");
    assert_eq!(
        pattern::get_pattern(&root, "read_file>patch").unwrap()["skill_name"],
        "skill_x"
    );
    pattern::reset_pattern(&root, "read_file>patch");
    assert_eq!(
        pattern::get_pattern(&root, "read_file>patch").unwrap()["count"],
        0
    );
    pattern::delete_pattern(&root, "read_file>patch");
    assert!(pattern::get_pattern(&root, "read_file>patch").is_none());
    assert!(pattern::record_tool_sequence(&root, "s", &["bash".to_string()]).is_none());
    fs::remove_dir_all(root).ok();
}

#[test]
fn evaluator_guard_and_mock_llm() {
    assert!(!pattern::evaluator_guard("pendek", &[]));
    assert!(!pattern::evaluator_guard("pendek", &["bash".to_string()]));
    assert!(pattern::evaluator_guard(
        "input yang cukup panjang untuk lolos",
        &["bash".to_string()]
    ));
    let root = temp_root("evaluator");
    // Skill non-auto tidak ditimpa.
    make_skill(&root, "existing", "Punya user");
    let version = Arc::new(AtomicU64::new(0));
    let result = json!({
        "is_good": true, "reason": "bagus", "skill_name": "existing",
        "skill_content": "# timpa", "script": "echo hi"
    });
    assert!(pattern::apply_evaluator_result(&root, &result, &version).is_none());
    assert!(fs::read_to_string(root.join("skill/existing/skill.md"))
        .unwrap()
        .contains("Isi skill existing"));
    // Skill baru + script non-executable.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let created = rt.block_on(pattern::evaluate_and_extract(
        &root,
        "tolong refactor modul pembayaran dan buat laporan lengkap",
        "selesai",
        &["read_file".to_string(), "patch".to_string()],
        &version,
        |_s, _u| async {
            Ok(json!({
                "is_good": true, "reason": "workflow refactor reusable",
                "skill_name": "refactor_modul",
                "skill_content": "---\nname: refactor_modul\ndescription: Refactor\n---\n# Panduan",
                "references": [{"filename": "../evil.md", "content": "x"},
                               {"filename": "context.md", "content": "konteks"}],
                "script": "#!/bin/sh\necho hi"
            })
            .to_string())
        },
    ));
    assert_eq!(created.as_deref(), Some("refactor_modul"));
    assert!(root
        .join("skill/refactor_modul/references/context.md")
        .exists());
    assert!(!root.join("skill/evil.md").exists());
    let script = root.join("skill/refactor_modul/scripts/run.sh.disabled");
    assert!(script.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }
    assert!(version.load(Ordering::SeqCst) > 0);
    fs::remove_dir_all(root).ok();
}

#[test]
fn evolver_honest_audit() {
    let root = temp_root("evolver");
    write(
        &root.join("core/chat.js"),
        "const cachedSkillCatalog = null;",
    );
    let version = Arc::new(AtomicU64::new(0));
    let log = pattern::run_evolver(&root, &version);
    assert!(log.contains("1 modul diperiksa"), "{log}");
    assert!(log.contains("0 patch diterapkan"), "{log}");
    assert!(!log.contains("patch diterapkan.") || log.contains("0 patch"));
    assert_eq!(version.load(Ordering::SeqCst), 1);
    fs::remove_dir_all(root).ok();
}

// ── Skill factory tool ───────────────────────────────────────────────────

#[test]
fn skill_factory_create_list_read_patterns() {
    let root = temp_root("skill-factory");
    let version = Arc::new(AtomicU64::new(0));
    let tool = SkillFactoryTool {
        root: root.clone(),
        vars: HashMap::new(),
        catalog_version: version.clone(),
    };
    let ctx = ToolContext::with_dirs(&root, &root);
    let out = tool.execute(
        &ctx,
        &json!({"action": "create_skill", "skill_name": "web_research",
                "skill_description": "Riset web dan analisis sumber",
                "skill_content": "# Web Research\nLangkah riset.",
                "skill_script": "#!/bin/sh\necho riset"}),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["success"], true, "{out}");
    let md = fs::read_to_string(root.join("skill/web_research/skill.md")).unwrap();
    assert!(md.contains("categories: research"), "{md}");
    assert!(root.join("skill/web_research/run.sh.disabled").exists());
    assert!(version.load(Ordering::SeqCst) > 0);
    let out = tool.execute(&ctx, &json!({"action": "list_skills"}));
    assert!(out.contains("web_research"), "{out}");
    let out = tool.execute(
        &ctx,
        &json!({"action": "read_skill", "skill_name_target": "web_research"}),
    );
    assert!(out.contains("Langkah riset"), "{out}");
    let out = tool.execute(&ctx, &json!({"action": "list_patterns"}));
    assert!(out.contains("Belum ada pola"), "{out}");
    // Batas ukuran.
    let out = tool.execute(
        &ctx,
        &json!({"action": "create_skill", "skill_name": "x".repeat(65),
                "skill_content": "# x"}),
    );
    assert!(out.contains(">64"), "{out}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn read_skill_tool_and_connected_knowledge() {
    let root = temp_root("read-skill");
    write(
        &root.join("skill/python/skill.md"),
        "---\nname: python\ndescription: Panduan python\nuse_knowledge: true\nconnection:\n  - knowledge/pertanian/padi\n---\n# Python\n",
    );
    let lib = lib_root(&root);
    library::write_entry(
        &lib,
        "pertanian",
        "padi",
        "padi.txt",
        "Knowledge padi terhubung.",
        chrono::Local::now().date_naive(),
        &[],
        "",
    )
    .unwrap();
    let (connected, content, files) =
        library::read_connected_knowledge(&root, &lib, "python", 24_000);
    assert!(connected);
    assert!(content.contains("Knowledge padi terhubung"), "{content}");
    assert_eq!(files.len(), 1);
    let tool = ReadSkillTool { root: root.clone() };
    let ctx = ToolContext::with_dirs(&root, &root);
    let out = tool.execute(&ctx, &json!({"language": "python"}));
    assert!(out.contains("PEDOMAN DITEMUKAN"), "{out}");
    let out = tool.execute(&ctx, &json!({"language": "tidakada"}));
    assert!(out.contains("tidak ditemukan"), "{out}");
    fs::remove_dir_all(root).ok();
}

// ── Hub ──────────────────────────────────────────────────────────────────

#[test]
fn hub_install_skill_and_tool_mock() {
    let root = temp_root("hub-install");
    let skill_zip = util::zip_create(&[(
        "keren.md".to_string(),
        b"---\ndescription: Skill keren\n---\n# Keren\n".to_vec(),
    )]);
    let tool_zip = util::zip_create(&[(
        "alat.js".to_string(),
        b"export default [{name:'alat', invoke: async () => 'ok'}];\n".to_vec(),
    )]);
    let base = mock_http(move |_m, path, _b| {
        if path.starts_with("/api/searchskill") {
            (
                200,
                "application/json",
                json!({"data": [{"name": "Keren", "author": "budi", "slug": "keren", "description": "Skill keren"}]})
                    .to_string()
                    .into_bytes(),
            )
        } else if path.starts_with("/api/install/skill/") {
            (
                200,
                "application/json",
                json!({"success": true, "data": {"name": "Keren", "slug": "keren", "version": "1.0.0", "description": "Skill keren", "download": "/dl/keren.zip"}})
                    .to_string()
                    .into_bytes(),
            )
        } else if path.starts_with("/api/install/tool/") {
            (
                200,
                "application/json",
                json!({"success": true, "data": {"name": "Alat", "slug": "alat", "version": "1.0.0", "description": "Alat", "download": "/dl/alat.zip"}})
                    .to_string()
                    .into_bytes(),
            )
        } else if path == "/dl/keren.zip" {
            (200, "application/zip", skill_zip.clone())
        } else if path == "/dl/alat.zip" {
            (200, "application/zip", tool_zip.clone())
        } else {
            (404, "application/json", b"{}".to_vec())
        }
    });
    let hub = HubClient::new(base, None);
    let version = Arc::new(AtomicU64::new(0));
    let pkg = hub::resolve_package(&hub, "skill", "keren").unwrap();
    let dir = hub::install_skill_from_package(&root, &hub, &pkg, &version).unwrap();
    assert!(dir.join("skill.md").exists());
    let meta = util::read_json(&dir.join("meta.json")).unwrap();
    assert_eq!(meta["description"], "Skill keren");
    assert!(skill::build_catalog(&root).contains("/keren"));
    let pkg = hub::resolve_package(&hub, "tool", "@budi/alat").unwrap();
    let plugin_dir = hub::install_tool_from_package(&root, &hub, &pkg).unwrap();
    assert!(plugin_dir.join("index.js").exists());
    assert!(plugin_dir.join("plugin.json").exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn hub_publish_mock_and_zip_slip() {
    let root = temp_root("hub-publish");
    make_skill(&root, "pubskill", "Untuk publish");
    let base = mock_http(|method, path, body| {
        assert_eq!(method, "POST");
        assert!(path.starts_with("/post?apikey="), "{path}");
        let text = String::from_utf8_lossy(body);
        assert!(text.contains("name=\"tipe\""), "{text}");
        assert!(text.contains("pubskill"), "{text}");
        (
            200,
            "application/json",
            json!({"success": true, "data": {"name": "pubskill", "slug": "pubskill", "version": "1.0.0"}})
                .to_string()
                .into_bytes(),
        )
    });
    let hub = HubClient::new(base, Some("key123".into()));
    let resp = hub::publish_skill(&root, &hub, "pubskill", "desc", "tag").unwrap();
    assert_eq!(resp["success"], true);
    // Zip-slip ditolak.
    let evil = util::zip_create(&[("../evil.txt".to_string(), b"x".to_vec())]);
    assert!(util::zip_extract(&evil, &root.join("out")).is_err());
    assert!(!root.join("evil.txt").exists());
    // Roundtrip zip store + inflate deflate via python bila ada.
    let data = util::zip_create(&[("a/b.txt".to_string(), b"halo zip".to_vec())]);
    let entries = util::zip_read(&data).unwrap();
    assert_eq!(entries[0].name, "a/b.txt");
    assert_eq!(entries[0].data, b"halo zip");
    fs::remove_dir_all(root).ok();
}

#[test]
fn zip_inflate_deflate_from_python() {
    let root = temp_root("zip-deflate");
    let zip_path = root.join("deflated.zip");
    let status = std::process::Command::new("python3")
        .args([
            "-c",
            &format!(
                "import zipfile; z=zipfile.ZipFile(r'{}','w',zipfile.ZIP_DEFLATED); z.writestr('halo.txt', 'isi terkompresi deflate '*50); z.close()",
                zip_path.display()
            ),
        ])
        .status();
    match status {
        Ok(s) if s.success() => {}
        _ => {
            eprintln!("skip: python3/zipfile absen");
            return;
        }
    }
    let data = fs::read(&zip_path).unwrap();
    let entries = util::zip_read(&data).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        String::from_utf8_lossy(&entries[0].data),
        "isi terkompresi deflate ".repeat(50)
    );
    fs::remove_dir_all(root).ok();
}

// ── Integrasi registry/hooks ─────────────────────────────────────────────

#[test]
fn build_registry_and_hooks_integration() {
    let root = temp_root("registry");
    make_skill(&root, "alpha", "Skill alpha");
    let ext = Extensions::new(root.clone(), HashMap::new());
    let reg = build_registry_opts(&ext, false);
    for name in [
        "read_file",
        "skill_factory",
        "knowledge_library",
        "artifact",
        "read_skill",
        "emora_hub",
    ] {
        assert!(reg.get(name).is_some(), "{name} hilang: {:?}", reg.names());
    }
    // Alias artifact_tool -> artifact.
    assert!(reg.get("artifact_tool").is_some());
    let hooks = build_hooks(&ext);
    assert!(hooks.skill_catalog().contains("/alpha"));
    assert!(hooks.library_summary().contains("Library kosong"));
    match hooks.resolve_slash_invocation("/alpha halo") {
        Some(emora_engine::SlashOutcome::Directive { name, directive }) => {
            assert_eq!(name, "alpha");
            assert!(directive.contains("Isi skill alpha"));
        }
        other => panic!("{other:?}"),
    }
    assert!(hooks.resolve_slash_invocation("/tidakada").is_none());
    assert_eq!(hooks.catalog_version(), 0);
    ext.bump_catalog();
    assert_eq!(hooks.catalog_version(), 1);
    fs::remove_dir_all(root).ok();
}

#[test]
fn util_safe_join_and_interpolate() {
    let base = Path::new("/tmp/vault");
    assert!(util::safe_join(base, "a/b.md").is_ok());
    assert!(util::safe_join(base, "../vault-evil/x").is_err());
    assert!(util::safe_join(base, "/etc/passwd").is_err());
    let mut vars = HashMap::new();
    vars.insert("KEY".to_string(), "nilai".to_string());
    assert_eq!(util::interpolate("Bearer ${KEY}", &vars), "Bearer nilai");
    assert_eq!(
        util::b64_decode(&util::b64_encode(b"halo dunia")).unwrap(),
        b"halo dunia"
    );
}

#[test]
fn records_js_format_two_way_compat() {
    if !plugin::node_available() {
        eprintln!("skip: node absen");
        return;
    }
    let root = temp_root("records-js");
    fs::create_dir_all(root.join(".emora")).unwrap();
    // Tulis vault persis format core/recordsManager.js via Node crypto.
    let script = format!(
        r#"
const crypto = require('crypto'); const fs = require('fs');
const password = 'rahasia123';
const salt = crypto.randomBytes(16);
const hash = crypto.pbkdf2Sync(password, salt, 100000, 32, 'sha256').toString('hex');
fs.writeFileSync({hash:?}, JSON.stringify({{ salt: salt.toString('hex'), hash }}));
const store = {{ hobby: [{{ fact: 'Dari JS', confidence: 0.9, updatedAt: '2026-01-01' }}],
  writingStyle: [], dreams: [], emotion: [], lovedOnes: [], trustedPeople: [], friends: [],
  lastUpdated: new Date().toISOString() }};
const vsalt = crypto.randomBytes(16);
const key = crypto.pbkdf2Sync(password, vsalt, 100000, 32, 'sha256');
const iv = crypto.randomBytes(12);
const cipher = crypto.createCipheriv('aes-256-gcm', key, iv);
let data = cipher.update(JSON.stringify(store), 'utf8', 'hex'); data += cipher.final('hex');
fs.writeFileSync({vault:?}, JSON.stringify({{
  salt: vsalt.toString('hex'), iv: iv.toString('hex'),
  authTag: cipher.getAuthTag().toString('hex'), data,
  updatedAt: new Date().toISOString() }}, null, 2));
"#,
        hash = root.join(".emora/records_key.hash").to_string_lossy(),
        vault = root.join(".emora/records.vault").to_string_lossy(),
    );
    let status = std::process::Command::new("node")
        .args(["-e", &script])
        .status()
        .unwrap();
    assert!(status.success());
    // Rust membaca vault JS.
    assert!(records::verify_master_password(&root, "rahasia123"));
    let mut store = records::load_vault(&root, "rahasia123").unwrap();
    assert_eq!(store["hobby"][0]["fact"], "Dari JS");
    // Rust menulis, Node (logika JS) membaca balik.
    store["friends"] =
        json!([{"fact": "Dari Rust", "confidence": 0.95, "updatedAt": "2026-01-02"}]);
    records::save_vault(&root, "rahasia123", &store).unwrap();
    let read_script = format!(
        r#"
const crypto = require('crypto'); const fs = require('fs');
const {{ salt, iv, authTag, data }} = JSON.parse(fs.readFileSync({vault:?}, 'utf8'));
const key = crypto.pbkdf2Sync('rahasia123', Buffer.from(salt, 'hex'), 100000, 32, 'sha256');
const d = crypto.createDecipheriv('aes-256-gcm', key, Buffer.from(iv, 'hex'));
d.setAuthTag(Buffer.from(authTag, 'hex'));
let out = d.update(data, 'hex', 'utf8'); out += d.final('utf8');
process.stdout.write(out);
"#,
        vault = root.join(".emora/records.vault").to_string_lossy(),
    );
    let output = std::process::Command::new("node")
        .args(["-e", &read_script])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let back: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(back["friends"][0]["fact"], "Dari Rust");
    assert_eq!(back["hobby"][0]["fact"], "Dari JS");
    fs::remove_dir_all(root).ok();
}

#[test]
fn hub_tool_search_download_mock() {
    let root = temp_root("hub-tool");
    let zip = util::zip_create(&[("x.md".to_string(), b"# X".to_vec())]);
    let base = mock_http(move |_m, path, _b| {
        if path.starts_with("/api/searchskill") {
            (
                200,
                "application/json",
                json!({"data": [{"name": "Keren", "author": "budi", "description": "Skill keren", "downloads": 7}]})
                    .to_string()
                    .into_bytes(),
            )
        } else if path == "/dl/keren.zip" {
            (200, "application/zip", zip.clone())
        } else {
            (404, "application/json", b"{}".to_vec())
        }
    });
    let mut vars = HashMap::new();
    vars.insert("EMORA_HUB".to_string(), base.clone());
    let tool = hub::EmoraHubTool {
        root: root.clone(),
        vars,
    };
    let ctx = ToolContext::with_dirs(&root, &root);
    let out = tool.execute(&ctx, &json!({"action": "search_skills", "query": "keren"}));
    assert!(out.contains("Keren"), "{out}");
    let out = tool.execute(
        &ctx,
        &json!({"action": "download_item", "download_url": "/dl/keren.zip",
                "item_type": "skill", "item_name": "keren", "api_key": "dari-llm-diabaikan"}),
    );
    assert!(out.contains("berhasil didownload"), "{out}");
    assert!(root.join("downloads/keren.zip").exists());
    fs::remove_dir_all(root).ok();
}
