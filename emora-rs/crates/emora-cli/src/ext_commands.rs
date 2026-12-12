//! Perintah CLI Fase 6: skills, plugin, mcp, kl, obsidian, records,
//! install:*/publish:*/community. Error nyata -> ExitCode::FAILURE
//! (perbaikan dari JS yang sering exit 0).

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use serde_json::json;

use emora_extensions::hub::{self, HubClient};
use emora_extensions::library::{self, FmValue};
use emora_extensions::mcp;
use emora_extensions::plugin;
use emora_extensions::records;
use emora_extensions::skill;
use emora_extensions::util;
use emora_extensions::Extensions;

use crate::args::get_arg_value;
use crate::runtime::{apply_config_pairs, AppContext};
use crate::select::{
    confirm, error_line, info_line, input, select, success_line, warn_line, Choice,
};

pub fn extensions(ctx: &AppContext) -> Extensions {
    let env = ctx.env_snapshot(&[]);
    ctx.extensions(&env)
}

fn vars(ctx: &AppContext) -> HashMap<String, String> {
    extensions(ctx).vars
}

fn ok() -> ExitCode {
    ExitCode::SUCCESS
}
fn fail(msg: &str) -> ExitCode {
    error_line(msg);
    ExitCode::FAILURE
}

// ── skills ───────────────────────────────────────────────────────────────

pub fn cmd_skills(ctx: &AppContext, args: &[String]) -> ExitCode {
    let ext = extensions(ctx);
    match args.first().map(String::as_str) {
        None => {
            // Menu interaktif sejauh wajar; non-TTY = list.
            if std::io::stdin().is_terminal() {
                let choices = vec![
                    Choice::new("Daftar skill", "list"),
                    Choice::new("Audit skill", "audit"),
                    Choice::new("Keluar", "__back__"),
                ];
                match select("Skill Manager", &choices) {
                    Ok(v) if v == "list" => cmd_skills(ctx, &["list".to_string()]),
                    Ok(v) if v == "audit" => cmd_skills(ctx, &["audit".to_string()]),
                    _ => ok(),
                }
            } else {
                cmd_skills(ctx, &["list".to_string()])
            }
        }
        Some("list") => {
            let entries = skill::list_all(&ctx.root);
            if entries.is_empty() {
                println!("  (Belum ada skill tersimpan.)");
                return ok();
            }
            println!("  Skill & command ({}):", entries.len());
            for e in &entries {
                println!(
                    "  /{} [{}]{} — {}",
                    e.slash_name,
                    if e.kind == skill::SkillKind::Command {
                        "command"
                    } else {
                        "skill"
                    },
                    if e.categories.is_empty() {
                        String::new()
                    } else {
                        format!(" {{{}}}", e.categories.join(","))
                    },
                    e.description.as_deref().unwrap_or("(tanpa deskripsi)")
                );
            }
            let _ = ext;
            ok()
        }
        Some("audit") => {
            let issues = skill::audit(&ctx.root);
            if issues.is_empty() {
                success_line("Audit bersih: semua skill punya deskripsi & meta valid.");
            } else {
                for issue in &issues {
                    warn_line(issue);
                }
            }
            ok()
        }
        Some("inspect") => {
            let Some(name) = args.get(1) else {
                return fail("Gunakan: emora skills inspect <nama>");
            };
            let candidates = skill::resolve_candidates(&ctx.root, name);
            match candidates.len() {
                0 => fail(&format!("Skill \"{name}\" tidak ditemukan.")),
                1 => {
                    let e = &candidates[0];
                    info_line("Nama", &format!("/{}", e.slash_name));
                    info_line("Sumber", &e.source);
                    info_line(
                        "Jenis",
                        if e.kind == skill::SkillKind::Command {
                            "command"
                        } else {
                            "skill"
                        },
                    );
                    info_line(
                        "Deskripsi",
                        e.description.as_deref().unwrap_or("(tanpa deskripsi)"),
                    );
                    if !e.categories.is_empty() {
                        info_line("Kategori", &e.categories.join(", "));
                    }
                    if let Some(v) = &e.version {
                        info_line("Versi", v);
                    }
                    info_line("Path", &e.md_path.display().to_string());
                    ok()
                }
                _ => fail(&skill::format_ambiguity(name, &candidates)),
            }
        }
        Some("delete") => {
            let Some(name) = args.get(1) else {
                return fail("Gunakan: emora skills delete <nama>");
            };
            let safe = match util::safe_segment(name) {
                Ok(s) => s,
                Err(e) => return fail(&e),
            };
            let dir = [ctx.root.join("skill"), ctx.root.join("skills")]
                .into_iter()
                .map(|b| b.join(&safe))
                .find(|d| d.is_dir());
            let Some(dir) = dir else {
                return fail(&format!("Skill builtin \"{safe}\" tidak ditemukan."));
            };
            if std::io::stdin().is_terminal() {
                match confirm(&format!("Hapus skill \"{safe}\" ({})?", dir.display()), false) {
                    Ok(true) => {}
                    _ => {
                        println!("  Dibatalkan.");
                        return ok();
                    }
                }
            }
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {
                    ext.bump_catalog();
                    success_line(&format!("Skill \"{safe}\" dihapus."));
                    ok()
                }
                Err(e) => fail(&e.to_string()),
            }
        }
        Some("toggle") => {
            let Some(name) = args.get(1) else {
                return fail("Gunakan: emora skills toggle <nama>");
            };
            match skill::toggle_builtin(&ctx.root, name) {
                Ok(enabled) => {
                    ext.bump_catalog();
                    success_line(&format!(
                        "Skill \"{name}\" sekarang {}.",
                        if enabled { "aktif" } else { "nonaktif" }
                    ));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some(other) => fail(&format!(
            "Subcommand skills tidak dikenal: {other}. Pilihan: list, audit, inspect <nama>, delete <nama>, toggle <nama>"
        )),
    }
}

// ── plugin ───────────────────────────────────────────────────────────────

fn print_plugin_list(ctx: &AppContext) {
    let plugins = plugin::list_plugins(&ctx.root);
    if plugins.is_empty() {
        println!("  Belum ada plugin terpasang di plugins/.");
        return;
    }
    for result in plugins {
        match result {
            Ok(info) => {
                let mut caps = Vec::new();
                if info.caps.has_entry {
                    caps.push(if info.trusted {
                        if plugin::node_available() {
                            "entry(trusted)"
                        } else {
                            "entry(trusted, node absen)"
                        }
                    } else {
                        "entry(belum trusted — tool tidak didaftarkan)"
                    });
                }
                if info.caps.has_skills {
                    caps.push("skills");
                }
                if info.caps.has_commands {
                    caps.push("commands");
                }
                if info.caps.has_hooks {
                    caps.push(if info.trusted {
                        "hooks(trusted)"
                    } else {
                        "hooks(belum trusted)"
                    });
                }
                if info.caps.has_mcp_file || info.caps.has_mcp_in_manifest {
                    caps.push("mcp");
                }
                println!(
                    "  {} {} v{} [{}]{} — {}",
                    if info.disabled { "🚫" } else { "✓" },
                    info.id,
                    info.manifest.version.as_deref().unwrap_or("1.0.0"),
                    caps.join(", "),
                    if info.disabled { " (disabled)" } else { "" },
                    info.manifest.description.as_deref().unwrap_or("")
                );
                if info.skill_count > 0 || info.command_count > 0 || info.mcp_server_count > 0 {
                    println!(
                        "      skills: {}, commands: {}, mcp servers: {}",
                        info.skill_count, info.command_count, info.mcp_server_count
                    );
                }
            }
            Err(e) => warn_line(&e),
        }
    }
}

pub fn cmd_plugin(ctx: &AppContext, args: &[String]) -> ExitCode {
    let ext = extensions(ctx);
    match args.first().map(String::as_str) {
        None | Some("list") => {
            print_plugin_list(ctx);
            ok()
        }
        Some(action @ ("disable" | "enable")) => {
            let Some(name) = args.get(1) else {
                return fail(&format!("Gunakan: emora plugin {action} <id|namaTool>"));
            };
            let enabled = action == "enable";
            // Bila id plugin -> kunci plugin + tool-toolnya; bila nama
            // tool -> seperti JS.
            if plugin::plugin_info(&ctx.root, name).is_ok() {
                if let Err(e) =
                    plugin::set_enabled(&ctx.root, &plugin::plugin_state_key(name), enabled)
                {
                    return fail(&e);
                }
                // Tool entry yang diketahui (hanya bila trusted).
                if let Ok(info) = plugin::plugin_info(&ctx.root, name) {
                    if info.caps.has_entry && info.trusted && plugin::node_available() {
                        if let Ok(defs) = plugin::sidecar_list_tools(&ctx.root, &info) {
                            for def in defs {
                                let _ = plugin::set_enabled(&ctx.root, &def.name, enabled);
                            }
                        }
                    }
                }
                ext.bump_catalog();
                success_line(&format!(
                    "Plugin \"{name}\" {}.",
                    if enabled { "diaktifkan" } else { "dinonaktifkan" }
                ));
                ok()
            } else {
                match plugin::set_enabled(&ctx.root, name, enabled) {
                    Ok(()) => {
                        success_line(&format!(
                            "Tool \"{name}\" {}.",
                            if enabled { "diaktifkan" } else { "dinonaktifkan" }
                        ));
                        ok()
                    }
                    Err(e) => fail(&e),
                }
            }
        }
        Some("reload") => {
            let Some(id) = args.get(1) else {
                // Reload semua: stop semua sidecar yang dikenal.
                for info in plugin::list_plugins(&ctx.root).into_iter().filter_map(|r| r.ok()) {
                    plugin::sidecar_stop(&ctx.root, &info.id);
                }
                ext.bump_catalog();
                success_line("Semua plugin di-reload (sidecar direstart saat dipakai).");
                return ok();
            };
            match plugin::reload(&ctx.root, id) {
                Ok(_) => {
                    ext.bump_catalog();
                    success_line(&format!("Plugin \"{id}\" di-reload."));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("install") => {
            let Some(source) = args.get(1) else {
                return fail("Gunakan: emora plugin install <path|git-url>");
            };
            let result = if plugin::looks_like_git_url(source) {
                plugin::install_from_git(&ctx.root, source)
            } else {
                plugin::install_from_path(&ctx.root, &PathBuf::from(source))
            };
            match result {
                Ok(info) => {
                    success_line(&format!(
                        "Plugin \"{}\" terpasang (skills {}, commands {}, mcp {}, hooks {}).",
                        info.id,
                        info.skill_count,
                        info.command_count,
                        info.mcp_server_count,
                        if info.caps.has_hooks { "ada" } else { "tidak" }
                    ));
                    // Trust prompt hooks+entry saat install interaktif.
                    if (info.caps.has_hooks || info.caps.has_entry)
                        && std::io::stdin().is_terminal()
                        && !info.trusted
                    {
                        let preview = plugin::hooks_preview(&ctx.root, &info.id, 10);
                        if !preview.is_empty() {
                            println!("  Hook commands plugin ini:");
                            for line in &preview {
                                println!("    {line}");
                            }
                        }
                        if info.caps.has_entry {
                            println!(
                                "  Entry JS: {} (dijalankan via sidecar Node hanya bila trusted)",
                                info.caps.entry_file
                            );
                        }
                        match confirm(
                            &format!("Trust plugin \"{}\" (hooks + entry)?", info.id),
                            false,
                        ) {
                            Ok(true) => {
                                let _ = plugin::set_trusted(&ctx.root, &info.id, true);
                                success_line("Plugin di-trust.");
                            }
                            _ => warn_line(
                                "Plugin belum trusted — hooks/entry tidak akan dijalankan.",
                            ),
                        }
                    } else if (info.caps.has_hooks || info.caps.has_entry) && !info.trusted {
                        warn_line(&format!(
                            "Plugin belum trusted — hooks/entry tidak dijalankan. Trust: emora plugin trust-hooks {}",
                            info.id
                        ));
                    }
                    ext.bump_catalog();
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("remove" | "uninstall") => {
            let Some(id) = args.get(1) else {
                return fail("Gunakan: emora plugin remove <id>");
            };
            match plugin::uninstall(&ctx.root, id) {
                Ok(true) => {
                    ext.bump_catalog();
                    success_line(&format!("Plugin \"{id}\" dihapus."));
                    ok()
                }
                Ok(false) => fail(&format!("Plugin \"{id}\" tidak ditemukan.")),
                Err(e) => fail(&e),
            }
        }
        Some("trust-hooks") => {
            let Some(id) = args.get(1) else {
                return fail("Gunakan: emora plugin trust-hooks <id>");
            };
            if let Err(e) = plugin::plugin_info(&ctx.root, id) {
                return fail(&e);
            }
            let preview = plugin::hooks_preview(&ctx.root, id, 10);
            for line in &preview {
                println!("  {line}");
            }
            match plugin::set_trusted(&ctx.root, id, true) {
                Ok(()) => {
                    success_line(&format!("Plugin \"{id}\" di-trust (hooks + entry)."));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("untrust-hooks") => {
            let Some(id) = args.get(1) else {
                return fail("Gunakan: emora plugin untrust-hooks <id>");
            };
            plugin::sidecar_stop(&ctx.root, id);
            match plugin::set_trusted(&ctx.root, id, false) {
                Ok(()) => {
                    success_line(&format!("Trust plugin \"{id}\" dicabut."));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("list-hooks") => {
            let with_hooks = plugin::list_plugins_with_hooks(&ctx.root);
            if with_hooks.is_empty() {
                println!("  Tidak ada plugin dengan hooks.");
            }
            for id in with_hooks {
                println!(
                    "  {} {}",
                    if plugin::is_trusted(&ctx.root, &id) {
                        "✓ trusted"
                    } else {
                        "✗ belum trusted"
                    },
                    id
                );
            }
            ok()
        }
        Some(other) => fail(&format!(
            "Subcommand plugin tidak dikenal: {other}. Pilihan: list, disable, enable, reload, install, remove, trust-hooks, untrust-hooks, list-hooks"
        )),
    }
}

// ── mcp ──────────────────────────────────────────────────────────────────

pub fn cmd_mcp(ctx: &AppContext, args: &[String]) -> ExitCode {
    let ext = extensions(ctx);
    match args.first().map(String::as_str) {
        None | Some("list") => {
            let cfg = mcp::load_config(&ctx.root);
            let plugin_servers = mcp::plugin_servers(&ctx.root);
            if cfg.servers.is_empty() && plugin_servers.is_empty() {
                println!("  Belum ada MCP server terkonfigurasi (mcp/mcp.config.json).");
            }
            for srv in cfg.servers.iter().chain(plugin_servers.iter()) {
                println!(
                    "  {} {} ({}){}{}",
                    if srv.enabled { "✓" } else { "🚫" },
                    srv.name,
                    srv.kind,
                    srv.from_plugin
                        .as_ref()
                        .map(|p| format!(" [dari plugin: {p}]"))
                        .unwrap_or_default(),
                    srv.url
                        .as_ref()
                        .map(|u| format!(" {u}"))
                        .or_else(|| srv.command.as_ref().map(|c| format!(" {c}")))
                        .unwrap_or_default()
                );
            }
            println!(
                "  emora_as_server: {} transport {} port {}",
                if cfg.emora_as_server_enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                cfg.emora_as_server_transport,
                cfg.emora_as_server_port
            );
            ok()
        }
        Some("add") => {
            if args.len() < 2 {
                // Menu interaktif sederhana.
                if !std::io::stdin().is_terminal() {
                    return fail(
                        "Gunakan: emora mcp add <nama> --command <cmd> [--args ...] | --url <url>",
                    );
                }
                let name = match input("Nama server", "", false) {
                    Ok(v) if !v.is_empty() => v,
                    _ => return ok(),
                };
                let kind = match select(
                    "Tipe transport",
                    &[
                        Choice::new("stdio (command lokal)", "stdio"),
                        Choice::new("http (Streamable HTTP)", "http"),
                        Choice::new("sse (legacy)", "sse"),
                    ],
                ) {
                    Ok(v) => v,
                    Err(_) => return ok(),
                };
                let mut new_args = vec!["add".to_string(), name];
                if kind == "stdio" {
                    match input("Command", "", false) {
                        Ok(cmd) if !cmd.is_empty() => {
                            new_args.push("--command".into());
                            new_args.push(cmd);
                        }
                        _ => return ok(),
                    }
                } else {
                    match input("URL", "", false) {
                        Ok(url) if !url.is_empty() => {
                            new_args.push("--url".into());
                            new_args.push(url);
                            if kind == "sse" {
                                new_args.push("--sse".into());
                            }
                        }
                        _ => return ok(),
                    }
                }
                return cmd_mcp(ctx, &new_args);
            }
            let name = args[1].clone();
            let mut cfg = mcp::load_config(&ctx.root);
            let mut server = json!({"name": name, "enabled": true});
            if let Some(command) = get_arg_value(args, "--command") {
                server["type"] = json!("stdio");
                server["command"] = json!(command);
                // --args mengambil sisa argumen setelahnya sampai flag lain.
                let mut cmd_args: Vec<String> = Vec::new();
                let mut i = 0;
                while i < args.len() {
                    if args[i] == "--args" {
                        for a in &args[i + 1..] {
                            if a.starts_with("--") {
                                break;
                            }
                            cmd_args.push(a.clone());
                        }
                        break;
                    }
                    i += 1;
                }
                if !cmd_args.is_empty() {
                    server["args"] = json!(cmd_args);
                }
                let mut env = serde_json::Map::new();
                for a in args {
                    if let Some(kv) = a.strip_prefix("--env=") {
                        if let Some((k, v)) = kv.split_once('=') {
                            env.insert(k.to_string(), json!(v));
                        }
                    }
                }
                // --env K=V (berulang)
                let mut j = 0;
                while j + 1 < args.len() {
                    if args[j] == "--env" {
                        if let Some((k, v)) = args[j + 1].split_once('=') {
                            env.insert(k.to_string(), json!(v));
                        }
                    }
                    j += 1;
                }
                if !env.is_empty() {
                    server["env"] = serde_json::Value::Object(env);
                }
            } else if let Some(url) = get_arg_value(args, "--url") {
                server["type"] = json!(if args.iter().any(|a| a == "--sse") {
                    "sse"
                } else {
                    "http"
                });
                server["url"] = json!(url);
                let mut headers = serde_json::Map::new();
                let mut j = 0;
                while j + 1 < args.len() {
                    if args[j] == "--header" {
                        if let Some((k, v)) = args[j + 1].split_once('=') {
                            headers.insert(k.to_string(), json!(v));
                        }
                    }
                    j += 1;
                }
                if !headers.is_empty() {
                    server["headers"] = serde_json::Value::Object(headers);
                }
                if args.iter().any(|a| a == "--insecure") {
                    server["insecureTLS"] = json!(true);
                }
            } else {
                return fail("Butuh --command <cmd> atau --url <url>.");
            }
            if cfg.raw.get("servers").is_none() {
                cfg.raw["servers"] = json!([]);
            }
            if let Some(servers) = cfg.raw.get_mut("servers").and_then(|s| s.as_array_mut()) {
                servers.retain(|s| s.get("name").and_then(|n| n.as_str()) != Some(&name));
                servers.push(server);
            }
            match mcp::save_config(&ctx.root, &cfg) {
                Ok(()) => {
                    success_line(&format!("MCP server \"{name}\" ditambahkan."));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("remove") => {
            let Some(name) = args.get(1) else {
                return fail("Gunakan: emora mcp remove <nama>");
            };
            let mut cfg = mcp::load_config(&ctx.root);
            let before = cfg
                .raw
                .get("servers")
                .and_then(|s| s.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if let Some(servers) = cfg.raw.get_mut("servers").and_then(|s| s.as_array_mut()) {
                servers.retain(|s| s.get("name").and_then(|n| n.as_str()) != Some(name.as_str()));
            }
            let after = cfg
                .raw
                .get("servers")
                .and_then(|s| s.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if before == after {
                return fail(&format!("MCP server \"{name}\" tidak ditemukan."));
            }
            match mcp::save_config(&ctx.root, &cfg) {
                Ok(()) => {
                    success_line(&format!("MCP server \"{name}\" dihapus."));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("test") => {
            let Some(name) = args.get(1) else {
                return fail("Gunakan: emora mcp test <nama>");
            };
            let servers = mcp::all_servers(&ctx.root);
            let Some(srv) = servers.iter().find(|s| &s.name == name) else {
                return fail(&format!("MCP server \"{name}\" tidak ditemukan."));
            };
            match mcp::discover_one(srv, &ext.vars) {
                Ok((client, tools)) => {
                    success_line(&format!(
                        "MCP server \"{name}\" ({}) tersambung — {} tool:",
                        srv.kind,
                        tools.len()
                    ));
                    for t in &tools {
                        println!("  - {} — {}", t.name, t.description);
                    }
                    client.close();
                    ok()
                }
                Err(e) => fail(&format!("MCP server \"{name}\" gagal: {e}")),
            }
        }
        Some("serve") => {
            let cfg = mcp::load_config(&ctx.root);
            let transport = get_arg_value(args, "--transport")
                .unwrap_or_else(|| cfg.emora_as_server_transport.clone());
            let port: u16 = get_arg_value(args, "--port")
                .and_then(|p| p.parse().ok())
                .unwrap_or(cfg.emora_as_server_port);
            let registry = Arc::new(emora_extensions::build_registry_no_mcp(&ext));
            let tools: Vec<(String, String, serde_json::Value)> = registry
                .iter()
                .map(|t| {
                    (
                        t.name().to_string(),
                        t.description().to_string(),
                        t.schema(),
                    )
                })
                .collect();
            let root = ctx.root.clone();
            let call = move |name: &str, call_args: &serde_json::Value| -> String {
                let tool_ctx = emora_tools::ToolContext::new(root.clone());
                registry.execute(&tool_ctx, name, call_args)
            };
            let result = if transport == "sse" {
                mcp::serve_sse(port, Arc::new(tools), Arc::new(call))
            } else {
                mcp::serve_stdio(&tools, &call)
            };
            match result {
                Ok(()) => ok(),
                Err(e) => fail(&e),
            }
        }
        Some(other) => fail(&format!(
            "Subcommand mcp tidak dikenal: {other}. Pilihan: list, add, remove, test, serve"
        )),
    }
}

// ── kl ───────────────────────────────────────────────────────────────────

pub fn cmd_kl(ctx: &AppContext, args: &[String]) -> ExitCode {
    let ext = extensions(ctx);
    let lib = ext.knowledge_root();
    match args.first().map(String::as_str) {
        None | Some("list") => {
            let topics = library::list_topics(&lib);
            if topics.is_empty() {
                println!("  Library masih kosong ({}).", lib.root.display());
                return ok();
            }
            let catalog = library::load_index(&lib);
            println!(
                "  Library {} (mode {}): {} file di {} topik",
                lib.root.display(),
                lib.mode,
                catalog.count,
                topics.len()
            );
            for (topic, subs) in &topics {
                println!("  📁 {topic}/");
                for s in subs {
                    println!("     └─ {s}/");
                }
            }
            ok()
        }
        Some("vault") => {
            let Some(mode) = args.get(1) else {
                println!("  Mode vault aktif: {} ({})", lib.mode, lib.root.display());
                println!("  Gunakan: emora kl vault <default|obsidian|custom> [path]");
                return ok();
            };
            if !["default", "obsidian", "custom"].contains(&mode.as_str()) {
                return fail("Mode vault harus default|obsidian|custom.");
            }
            let mut pairs = vec![("KL_VAULT".to_string(), mode.clone())];
            if let Some(path) = args.get(2) {
                match mode.as_str() {
                    "custom" => pairs.push(("KL_VAULT_PATH".into(), path.clone())),
                    "obsidian" => pairs.push(("OBSIDIAN_VAULT_PATH".into(), path.clone())),
                    _ => {}
                }
            }
            match apply_config_pairs(&ctx.root, &pairs) {
                Ok(()) => {
                    let ext2 = extensions(ctx);
                    let lib2 = ext2.knowledge_root();
                    success_line(&format!(
                        "Vault knowledge: mode {} -> {}",
                        lib2.mode,
                        lib2.root.display()
                    ));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("search") => {
            let query = args[1..].join(" ");
            if query.trim().is_empty() {
                return fail("Gunakan: emora kl search <query>");
            }
            let results = library::search_index(&lib, &query, 10, "", "");
            if results.is_empty() {
                println!("  Tidak ditemukan knowledge untuk \"{query}\".");
                return ok();
            }
            for (i, r) in results.iter().enumerate() {
                println!(
                    "  [{}] {}/{}/{}/{} (skor {})",
                    i + 1,
                    r.topic,
                    r.subtopic,
                    r.date,
                    r.filename,
                    r.score
                );
                println!("      {}", r.rel_path);
            }
            ok()
        }
        Some("info") => {
            let Some(rel) = args.get(1) else {
                return fail("Gunakan: emora kl info <relPath>");
            };
            match library::read_entry(&lib, rel) {
                Ok(content) => {
                    info_line("Path", rel);
                    info_line("Ukuran", &format!("{} chars", content.chars().count()));
                    if let Some(fm) = library::parse_library_frontmatter(&content) {
                        for (k, v) in &fm {
                            let val = match v {
                                FmValue::Str(s) => s.clone(),
                                FmValue::List(items) => items.join(", "),
                            };
                            info_line(k, &val);
                        }
                    }
                    let links = library::find_backlinks(&lib, rel);
                    if links.is_empty() {
                        println!("  Backlinks: (tidak ada)");
                    } else {
                        println!("  Backlinks ({}):", links.len());
                        for l in links {
                            println!("    - {}", l.rel_path);
                        }
                    }
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("browse") => {
            if args.iter().any(|a| a == "--web") {
                let query = args[1..]
                    .iter()
                    .filter(|a| *a != "--web")
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                if query.trim().is_empty() {
                    return fail("Gunakan: emora kl browse --web <query>");
                }
                let key = ext
                    .vars
                    .get("TAVILY_API_KEY")
                    .cloned()
                    .or_else(|| std::env::var("TAVILY_API_KEY").ok())
                    .unwrap_or_default();
                if key.is_empty() {
                    return fail("TAVILY_API_KEY tidak dikonfigurasi untuk browse --web.");
                }
                return match library::tavily_search(&ext.tavily_base, &key, &query, 8, "basic", false) {
                    Ok(data) => {
                        let results = data
                            .get("results")
                            .and_then(|r| r.as_array())
                            .cloned()
                            .unwrap_or_default();
                        if results.is_empty() {
                            println!("  Tidak ada hasil web untuk \"{query}\".");
                        }
                        for (i, r) in results.iter().enumerate() {
                            println!(
                                "  [{}] {}",
                                i + 1,
                                r.get("title").and_then(|t| t.as_str()).unwrap_or("")
                            );
                            println!(
                                "      {}",
                                r.get("url").and_then(|t| t.as_str()).unwrap_or("")
                            );
                            println!("      Install: emora kl install {}", r.get("url").and_then(|t| t.as_str()).unwrap_or(""));
                        }
                        ok()
                    }
                    Err(e) => fail(&e),
                };
            }
            let catalog = library::load_index(&lib);
            if catalog.entries.is_empty() {
                println!("  Library masih kosong.");
                return ok();
            }
            let choices: Vec<Choice> = catalog
                .entries
                .iter()
                .take(50)
                .map(|e| Choice::new(e.rel_path.clone(), e.rel_path.clone()))
                .collect();
            match select("Pilih entri knowledge", &choices) {
                Ok(rel) if rel != "__back__" => match library::read_entry(&lib, &rel) {
                    Ok(content) => {
                        println!("=== {rel} ===\n\n{content}");
                        ok()
                    }
                    Err(e) => fail(&e),
                },
                _ => ok(),
            }
        }
        Some("install") => {
            let Some(url) = args.get(1).filter(|u| !u.starts_with("--")) else {
                return fail("Gunakan: emora kl install <url> [--topic T --subtopic S --name N] [--yes]");
            };
            kl_install(ctx, &ext, url, args)
        }
        Some(other) => fail(&format!(
            "Subcommand kl tidak dikenal: {other}. Pilihan: vault, list, search, info, browse, install"
        )),
    }
}

fn kl_install(ctx: &AppContext, ext: &Extensions, url: &str, args: &[String]) -> ExitCode {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return fail("URL harus http(s)://...");
    }
    let resp = match util::http_get(url, &[("User-Agent".into(), "EMORA-KL/1.0".into())], 30) {
        Ok(r) => r,
        Err(e) => return fail(&format!("Gagal fetch {url}: {e}")),
    };
    if resp.status >= 400 {
        return fail(&format!("Gagal fetch {url}: HTTP {}", resp.status));
    }
    let html = resp.text();
    let title = util::html_title(&html).unwrap_or_else(|| "Tanpa Judul".to_string());
    let text = util::strip_html(&html);
    if text.chars().count() < 200 {
        return fail(&format!(
            "Konten terlalu pendek ({} chars < 200), ditolak.",
            text.chars().count()
        ));
    }
    let mut topic = get_arg_value(args, "--topic").unwrap_or_default();
    let mut subtopic = get_arg_value(args, "--subtopic").unwrap_or_default();
    let name = get_arg_value(args, "--name");
    let yes = args.iter().any(|a| a == "--yes");

    // Klasifikasi + verifikasi policy LLM bila provider terkonfigurasi.
    let llm = records::llm_from_vars(&ext.vars).ok();
    let policy =
        std::fs::read_to_string(ctx.root.join("library/knowledge_policy.md")).unwrap_or_default();
    let mut content = text.clone();
    if let Some(llm) = &llm {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => return fail(&e.to_string()),
        };
        let classify = rt.block_on(records::invoke_llm_text(
            llm,
            "Kamu adalah pengklasifikasi knowledge EMORA.",
            &format!(
                "Klasifikasikan dokumen berikut. Jawab HANYA format:\nTOPIC: <satu kata lowercase>\nSUBTOPIC: <satu kata lowercase>\n\nJudul: {title}\n\n{}",
                text.chars().take(3000).collect::<String>()
            ),
        ));
        if let Ok(out) = classify {
            for line in out.lines() {
                if let Some(v) = line.strip_prefix("TOPIC:") {
                    if topic.is_empty() {
                        topic = v.trim().to_lowercase();
                    }
                }
                if let Some(v) = line.strip_prefix("SUBTOPIC:") {
                    if subtopic.is_empty() {
                        subtopic = v.trim().to_lowercase();
                    }
                }
            }
        }
        // Verifikasi policy (copyright dll), maks 2 putaran.
        for round in 0..2 {
            let verdict = rt.block_on(records::invoke_llm_text(
                llm,
                "Kamu adalah verifikator policy knowledge EMORA.",
                &format!(
                    "Policy:\n{policy}\n\nPeriksa dokumen berikut terhadap policy. Jawab HANYA format:\nVERDICT: ACCEPT atau REJECT\nREASON: <alasan singkat>\n\nJudul: {title}\nSumber: {url}\n\n{}",
                    content.chars().take(6000).collect::<String>()
                ),
            ));
            let verdict_text = verdict.unwrap_or_default();
            let rejected = verdict_text.to_uppercase().contains("VERDICT: REJECT")
                || verdict_text.to_uppercase().contains("VERDICT:REJECT");
            if !rejected {
                break;
            }
            let reason = verdict_text
                .lines()
                .find(|l| l.to_uppercase().starts_with("REASON:"))
                .map(|l| l[7..].trim().to_string())
                .unwrap_or_default();
            if round == 0 && reason.to_lowercase().contains("copyright") {
                // Ringkasan LLM lalu verifikasi ulang.
                if let Ok(summary) = rt.block_on(records::invoke_llm_text(
                    llm,
                    "Kamu adalah peringkas dokumen.",
                    &format!(
                        "Ringkas dokumen berikut dengan kata-kata sendiri (hindari menyalin verbatim):\n\n{}",
                        content.chars().take(8000).collect::<String>()
                    ),
                )) {
                    content = summary;
                    continue;
                }
            }
            // REJECT final.
            let log_dir = ctx.root.join(".emora/kl-logs");
            let _ = std::fs::create_dir_all(&log_dir);
            let _ = std::fs::write(
                log_dir.join("rejected.log"),
                format!("{url}\nREASON: {reason}\n"),
            );
            return fail(&format!(
                "Knowledge ditolak policy: {reason} (dicatat di .emora/kl-logs/rejected.log)"
            ));
        }
    } else if !yes {
        // Tanpa LLM: konfirmasi manual interaktif.
        if topic.is_empty() {
            match input("Topic", "umum", false) {
                Ok(v) => topic = v,
                Err(_) => return ok(),
            }
        }
        if subtopic.is_empty() {
            match input("Subtopic", "lainnya", false) {
                Ok(v) => subtopic = v,
                Err(_) => return ok(),
            }
        }
        match confirm(&format!("Simpan \"{title}\" ke {topic}/{subtopic}?"), false) {
            Ok(true) => {}
            _ => {
                println!("  Dibatalkan.");
                return ok();
            }
        }
    }
    if topic.is_empty() {
        topic = "umum".into();
    }
    if subtopic.is_empty() {
        subtopic = "lainnya".into();
    }
    let filename = name.unwrap_or_else(|| {
        let slug: String = title
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("{}.md", slug.trim_matches('_'))
    });
    let lib = ext.knowledge_root();
    let language = if text.to_lowercase().contains(" yang ") {
        "id"
    } else {
        "en"
    };
    let meta = vec![
        ("title".to_string(), FmValue::Str(title.clone())),
        ("language".to_string(), FmValue::Str(language.to_string())),
        (
            "tags".to_string(),
            FmValue::List(vec![topic.clone(), subtopic.clone()]),
        ),
    ];
    match library::write_entry(
        &lib,
        &topic,
        &subtopic,
        &filename,
        &content,
        chrono::Local::now().date_naive(),
        &meta,
        url,
    ) {
        Ok(result) => {
            ext.bump_catalog();
            success_line(&format!(
                "Knowledge {}: {}",
                if result.updated {
                    "diperbarui (dedup sourceUrl)"
                } else {
                    "tersimpan"
                },
                result.rel_path
            ));
            ok()
        }
        Err(e) => fail(&e),
    }
}

// ── obsidian ─────────────────────────────────────────────────────────────

pub fn cmd_obsidian(ctx: &AppContext, args: &[String]) -> ExitCode {
    let ext = extensions(ctx);
    let v = &ext.vars;
    match args.first().map(String::as_str) {
        None | Some("status") => {
            let mode = v.get("OBSIDIAN_MODE").cloned().unwrap_or_default();
            let vault = v.get("OBSIDIAN_VAULT_PATH").cloned().unwrap_or_default();
            let has_key = v
                .get("OBSIDIAN_API_KEY")
                .map(|k| !k.is_empty())
                .unwrap_or(false);
            if mode.is_empty() && vault.is_empty() && !has_key {
                println!("  Obsidian belum dikonfigurasi. Jalankan: emora obsidian setup");
                return ok();
            }
            info_line(
                "Mode",
                if mode.is_empty() {
                    "(belum diset)"
                } else {
                    &mode
                },
            );
            if !vault.is_empty() {
                let count = count_md(&PathBuf::from(&vault));
                info_line("Vault", &format!("{vault} ({count} note .md)"));
            }
            info_line(
                "API key",
                if has_key {
                    "terkonfigurasi"
                } else {
                    "tidak ada"
                },
            );
            let cfg = mcp::load_config(&ctx.root);
            let has_mcp = cfg.servers.iter().any(|s| s.name == "obsidian");
            info_line(
                "MCP server obsidian",
                if has_mcp {
                    "terdaftar"
                } else {
                    "tidak terdaftar"
                },
            );
            ok()
        }
        Some("setup") => match args.get(1).map(String::as_str) {
            Some("manual") => {
                let Some(path) = args.get(2) else {
                    return fail("Gunakan: emora obsidian setup manual <path>");
                };
                obsidian_setup_manual(ctx, path)
            }
            Some("mcp") => {
                let (Some(url), Some(key)) = (args.get(2), args.get(3)) else {
                    return fail("Gunakan: emora obsidian setup mcp <url> <api_key>");
                };
                obsidian_setup_mcp(ctx, url, key)
            }
            _ => {
                if !std::io::stdin().is_terminal() {
                    return fail(
                        "Gunakan: emora obsidian setup manual <path> | setup mcp <url> <api_key>",
                    );
                }
                let choice = select(
                    "Mode Obsidian",
                    &[
                        Choice::new("Manual (filesystem vault)", "manual"),
                        Choice::new("MCP (Local REST API plugin)", "mcp"),
                    ],
                );
                match choice {
                    Ok(v) if v == "manual" => match input("Path vault Obsidian", "", false) {
                        Ok(path) if !path.is_empty() => obsidian_setup_manual(ctx, &path),
                        _ => ok(),
                    },
                    Ok(v) if v == "mcp" => {
                        let url = input("URL REST API", "https://127.0.0.1:27124", false)
                            .unwrap_or_default();
                        let key = input("API key", "", true).unwrap_or_default();
                        if url.is_empty() || key.is_empty() {
                            return ok();
                        }
                        obsidian_setup_mcp(ctx, &url, &key)
                    }
                    _ => ok(),
                }
            }
        },
        Some("test") => {
            let vault = v.get("OBSIDIAN_VAULT_PATH").cloned().unwrap_or_default();
            if !vault.is_empty() {
                let path = PathBuf::from(&vault);
                if path.exists() {
                    success_line(&format!(
                        "Vault manual OK: {} ({} note .md)",
                        vault,
                        count_md(&path)
                    ));
                    return ok();
                }
                return fail(&format!("Vault tidak ditemukan: {vault}"));
            }
            let cfg = mcp::load_config(&ctx.root);
            if let Some(srv) = cfg.servers.iter().find(|s| s.name == "obsidian") {
                return match mcp::discover_one(srv, &ext.vars) {
                    Ok((client, tools)) => {
                        success_line(&format!("MCP Obsidian OK — {} tool.", tools.len()));
                        client.close();
                        ok()
                    }
                    Err(e) => fail(&format!("MCP Obsidian gagal: {e}")),
                };
            }
            fail("Obsidian belum dikonfigurasi. Jalankan: emora obsidian setup")
        }
        Some("remove") => {
            let mut cfg = mcp::load_config(&ctx.root);
            if let Some(servers) = cfg.raw.get_mut("servers").and_then(|s| s.as_array_mut()) {
                servers.retain(|s| s.get("name").and_then(|n| n.as_str()) != Some("obsidian"));
            }
            let _ = mcp::save_config(&ctx.root, &cfg);
            let mut config = emora_core::Config::load(&ctx.root);
            for key in ["OBSIDIAN_VAULT_PATH", "OBSIDIAN_MODE", "OBSIDIAN_API_KEY"] {
                let _ = config.delete(&ctx.root, key);
            }
            success_line("Konfigurasi Obsidian dihapus.");
            ok()
        }
        Some(other) => fail(&format!(
            "Subcommand obsidian tidak dikenal: {other}. Pilihan: setup, status, test, remove"
        )),
    }
}

fn count_md(dir: &PathBuf) -> usize {
    let mut count = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if path.is_dir() && !name.starts_with('.') {
                count += count_md(&path);
            } else if name.to_lowercase().ends_with(".md") {
                count += 1;
            }
        }
    }
    count
}

fn obsidian_setup_manual(ctx: &AppContext, path: &str) -> ExitCode {
    let vault = PathBuf::from(path);
    if !vault.is_dir() {
        return fail(&format!("Folder vault tidak ditemukan: {path}"));
    }
    match apply_config_pairs(
        &ctx.root,
        &[
            ("OBSIDIAN_VAULT_PATH".into(), path.to_string()),
            ("OBSIDIAN_MODE".into(), "manual".into()),
        ],
    ) {
        Ok(()) => {
            success_line(&format!(
                "Obsidian manual terkonfigurasi: {path} ({} note .md). Tool obsidian_vault aktif.",
                count_md(&vault)
            ));
            ok()
        }
        Err(e) => fail(&e),
    }
}

fn obsidian_setup_mcp(ctx: &AppContext, url: &str, api_key: &str) -> ExitCode {
    let base = url.trim_end_matches('/');
    // Tes REST GET / + MCP initialize/list ke /mcp/.
    let headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
    match util::http_sync(util::HttpRequest {
        method: "GET".into(),
        url: format!("{base}/"),
        headers: headers.clone(),
        body: None,
        timeout_secs: 10,
        insecure_tls: base.starts_with("https://"),
    }) {
        Ok(resp) if resp.status < 400 => {}
        Ok(resp) => return fail(&format!("REST API Obsidian HTTP {}", resp.status)),
        Err(e) => return fail(&format!("Gagal menghubungi REST API Obsidian: {e}")),
    }
    let srv = mcp::McpServerConfig {
        name: "obsidian".into(),
        kind: "http".into(),
        url: Some(format!("{base}/mcp/")),
        headers: [("Authorization".to_string(), format!("Bearer {api_key}"))]
            .into_iter()
            .collect(),
        insecure_tls: base.starts_with("https://"),
        enabled: true,
        ..Default::default()
    };
    let tool_count = match mcp::discover_one(&srv, &HashMap::new()) {
        Ok((client, tools)) => {
            let n = tools.len();
            client.close();
            n
        }
        Err(e) => return fail(&format!("MCP Obsidian gagal: {e}")),
    };
    if let Err(e) = apply_config_pairs(
        &ctx.root,
        &[
            ("OBSIDIAN_API_KEY".into(), api_key.to_string()),
            ("OBSIDIAN_MODE".into(), "mcp".into()),
        ],
    ) {
        return fail(&e);
    }
    // Upsert server obsidian di mcp.config.json.
    let mut cfg = mcp::load_config(&ctx.root);
    if cfg.raw.get("servers").is_none() {
        cfg.raw["servers"] = json!([]);
    }
    let server = json!({
        "name": "obsidian",
        "type": "http",
        "url": format!("{base}/mcp/"),
        "headers": {"Authorization": "Bearer ${OBSIDIAN_API_KEY}"},
        "insecureTLS": base.starts_with("https://"),
        "enabled": true,
    });
    if let Some(servers) = cfg.raw.get_mut("servers").and_then(|s| s.as_array_mut()) {
        servers.retain(|s| s.get("name").and_then(|n| n.as_str()) != Some("obsidian"));
        servers.push(server);
    }
    if let Err(e) = mcp::save_config(&ctx.root, &cfg) {
        return fail(&e);
    }
    success_line(&format!(
        "Obsidian MCP terkonfigurasi ({tool_count} tool). Server \"obsidian\" terdaftar di mcp.config.json."
    ));
    ok()
}

// ── records ──────────────────────────────────────────────────────────────

fn records_password(prompt: &str) -> Option<String> {
    if let Ok(key) = std::env::var("EMORA_RECORDS_KEY") {
        if !key.is_empty() && !std::io::stdin().is_terminal() {
            return Some(key);
        }
    }
    match input(prompt, "", true) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => None,
    }
}

pub fn cmd_records(ctx: &AppContext, args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        None | Some("status") => {
            if records::is_initialized(&ctx.root) {
                println!("  🔐 Records vault terinisialisasi (.emora/records.vault).");
                println!("  Perintah: emora records view|list|reset");
            } else {
                println!("  Records vault belum dibuat. Jalankan: emora records setup");
            }
            ok()
        }
        Some("setup") => {
            let Some(password) = records_password("Password master vault") else {
                return fail("Password wajib diisi (atau set EMORA_RECORDS_KEY untuk non-TTY).");
            };
            if std::io::stdin().is_terminal() {
                match input("Ulangi password", "", true) {
                    Ok(again) if again == password => {}
                    _ => return fail("Password tidak sama."),
                }
            }
            match records::set_master_password(&ctx.root, &password) {
                Ok(()) => {
                    success_line("Records vault siap (AES-256-GCM).");
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("view") => {
            let Some(password) = records_password("Password master vault") else {
                return fail("Password wajib diisi.");
            };
            match records::load_vault(&ctx.root, &password) {
                Ok(store) => {
                    println!("{}", records::format_store(&store));
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("list") => {
            let Some(password) = records_password("Password master vault") else {
                return fail("Password wajib diisi.");
            };
            match records::load_vault(&ctx.root, &password) {
                Ok(store) => {
                    for (label, count) in records::store_counts(&store) {
                        println!("  {label}: {count} fakta");
                    }
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some("reset") => {
            if std::io::stdin().is_terminal() {
                match confirm("Hapus records vault permanen?", false) {
                    Ok(true) => {}
                    _ => {
                        println!("  Dibatalkan.");
                        return ok();
                    }
                }
            }
            match records::reset_vault(&ctx.root) {
                Ok(()) => {
                    success_line("Records vault dihapus. Setup ulang: emora records setup");
                    ok()
                }
                Err(e) => fail(&e),
            }
        }
        Some(other) => fail(&format!(
            "Subcommand records tidak dikenal: {other}. Pilihan: setup, view, list, reset"
        )),
    }
}

// ── community ────────────────────────────────────────────────────────────

fn hub_client(ctx: &AppContext) -> HubClient {
    let v = vars(ctx);
    HubClient::new(
        hub::hub_base(&v),
        v.get("EMORA_HUB_API_KEY")
            .cloned()
            .or_else(|| std::env::var("EMORA_HUB_API_KEY").ok()),
    )
}

pub fn cmd_install(ctx: &AppContext, kind: &str, args: &[String]) -> ExitCode {
    let ext = extensions(ctx);
    let Some(name) = args.first().filter(|a| !a.starts_with("--")) else {
        return fail(&format!(
            "Gunakan: emora install:{kind} <@user/nama|nama> [--yes]"
        ));
    };
    let hub = hub_client(ctx);
    let pkg = match hub::resolve_package(&hub, kind, name) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    println!(
        "  ✅ Ditemukan: {} ({})",
        pkg.get("name").and_then(|n| n.as_str()).unwrap_or(name),
        pkg.get("version").and_then(|n| n.as_str()).unwrap_or("?")
    );
    println!(
        "  📖 {}",
        pkg.get("description")
            .and_then(|n| n.as_str())
            .unwrap_or("")
    );
    let yes = args.iter().any(|a| a == "--yes");
    if !yes && std::io::stdin().is_terminal() {
        match confirm(&format!("Install {kind} ini?"), false) {
            Ok(true) => {}
            _ => {
                println!("  ⏹️ Dibatalkan.");
                return ok();
            }
        }
    }
    if kind == "skill" {
        match hub::install_skill_from_package(&ctx.root, &hub, &pkg, &ext.catalog_version) {
            Ok(dir) => {
                success_line(&format!(
                    "Skill berhasil diinstall ke {} (meta.json dibuat, masuk katalog).",
                    dir.display()
                ));
                ok()
            }
            Err(e) => fail(&format!("Gagal install skill: {e}")),
        }
    } else {
        match hub::install_tool_from_package(&ctx.root, &hub, &pkg) {
            Ok(dir) => {
                success_line(&format!(
                    "Tool terpasang sebagai plugin di {}.",
                    dir.display()
                ));
                warn_line(&format!(
                    "Entry JS hanya jalan bila trusted: emora plugin trust-hooks {} lalu restart EMORA.",
                    dir.file_name().unwrap().to_string_lossy()
                ));
                ok()
            }
            Err(e) => fail(&format!("Gagal install tool: {e}")),
        }
    }
}

pub fn cmd_publish(ctx: &AppContext, kind: &str, args: &[String]) -> ExitCode {
    let hub = hub_client(ctx);
    let desc = get_arg_value(args, "--desc").unwrap_or_default();
    let tags = get_arg_value(args, "--tags").unwrap_or_default();
    let result = if kind == "skill" {
        let Some(name) = get_arg_value(args, "--namaskill") else {
            return fail("Gunakan: emora publish:skill --namaskill=<nama> [--desc=.. --tags=..]");
        };
        hub::publish_skill(&ctx.root, &hub, &name, &desc, &tags)
    } else {
        let Some(name) = get_arg_value(args, "--namatool") else {
            return fail("Gunakan: emora publish:tool --namatool=<nama> [--desc=.. --tags=..]");
        };
        hub::publish_tool(&ctx.root, &hub, &name, &desc, &tags)
    };
    match result {
        Ok(resp) => {
            if resp.get("success").and_then(|b| b.as_bool()) == Some(true) {
                let d = resp.get("data").cloned().unwrap_or(json!({}));
                success_line(&format!(
                    "Publish berhasil: {} ({}) versi {}",
                    d.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                    d.get("slug").and_then(|n| n.as_str()).unwrap_or(""),
                    d.get("version").and_then(|n| n.as_str()).unwrap_or("")
                ));
            } else {
                println!("  Respons hub: {resp}");
            }
            ok()
        }
        Err(e) => fail(&e),
    }
}

pub fn cmd_community(ctx: &AppContext, args: &[String]) -> ExitCode {
    if let Some(key) = get_arg_value(args, "--setkey") {
        return match apply_config_pairs(&ctx.root, &[("EMORA_HUB_API_KEY".into(), key)]) {
            Ok(()) => {
                success_line("API key komunitas tersimpan di config.yml.");
                ok()
            }
            Err(e) => fail(&e),
        };
    }
    println!("  EMORA Community Hub: {}", hub::hub_base(&vars(ctx)));
    println!("  Perintah: install:skill, install:tool, publish:skill, publish:tool, community --setkey=<key>");
    ok()
}
