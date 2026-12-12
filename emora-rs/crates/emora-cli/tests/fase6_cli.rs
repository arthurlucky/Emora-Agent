//! Test CLI Fase 6 offline: dispatch parsing + kl install mock HTTP
//! tanpa LLM (--yes) + skills/plugin/mcp/obsidian/records dispatch.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use emora_cli::args::{parse_args, Command};
use emora_cli::ext_commands;
use emora_cli::runtime::AppContext;

fn temp_root(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "emora-fase6-cli-{}-{}-{}",
        std::process::id(),
        tag,
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

#[test]
fn dispatch_fase6_commands() {
    let p = |a: &[&str]| parse_args(&argv(a), false).unwrap().command;
    assert_eq!(p(&["skills", "list"]), Command::Skills(argv(&["list"])));
    assert_eq!(p(&["skill", "audit"]), Command::Skills(argv(&["audit"])));
    assert_eq!(
        p(&["plugin", "install", "./x"]),
        Command::Plugin(argv(&["install", "./x"]))
    );
    assert_eq!(p(&["plugins"]), Command::Plugin(vec![]));
    assert_eq!(p(&["mcp", "serve"]), Command::Mcp(argv(&["serve"])));
    assert_eq!(p(&["kl", "browse"]), Command::Kl(argv(&["browse"])));
    assert_eq!(
        p(&["obsidian", "status"]),
        Command::Obsidian(argv(&["status"]))
    );
    assert_eq!(p(&["records", "list"]), Command::Records(argv(&["list"])));
    assert_eq!(
        p(&["install:tool", "@u/t"]),
        Command::InstallTool(argv(&["@u/t"]))
    );
    assert_eq!(
        p(&["publish:skill", "--namaskill=x"]),
        Command::PublishSkill(argv(&["--namaskill=x"]))
    );
    assert_eq!(
        p(&["publish:tool", "--namatool=y"]),
        Command::PublishTool(argv(&["--namatool=y"]))
    );
    assert_eq!(
        p(&["community", "--setkey=k"]),
        Command::Community(argv(&["--setkey=k"]))
    );
    // Fase 7: gateway/bot/send sudah perintah nyata; stub tersisa webui Fase 8.
    assert_eq!(p(&["gateway"]), Command::Gateway(vec![]));
    assert_eq!(p(&["bot", "list"]), Command::Bot(argv(&["list"])));
    assert_eq!(
        p(&["send", "--to=telegram", "halo"]),
        Command::Send(argv(&["--to=telegram", "halo"]))
    );
    match p(&["--web"]) {
        Command::Stub(s) => assert_eq!(s.phase, 8),
        other => panic!("{other:?}"),
    }
}

#[test]
fn kl_install_mock_http_no_llm_yes() {
    let root = temp_root("kl-install");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = format!(
                "<html><head><title>Panduan Padi Organik</title></head><body><h1>Panduan</h1><p>{}</p><script>var x=1;</script></body></html>",
                "Budidaya padi organik yang baik membutuhkan irigasi teratur dan pupuk kompos. ".repeat(6)
            );
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        }
    });
    let ctx = AppContext::new(root.clone());
    let url = format!("http://{addr}/padi");
    let code = ext_commands::cmd_kl(
        &ctx,
        &argv(&[
            "install",
            &url,
            "--topic",
            "pertanian",
            "--subtopic",
            "padi",
            "--yes",
        ]),
    );
    assert_eq!(code, ExitCode::SUCCESS);
    // File tersimpan di library/pertanian/padi/<tanggal>/panduan_padi_organik.md
    let mut found = Vec::new();
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
    }
    walk(&root.join("library"), &mut found);
    let entry = found
        .iter()
        .find(|p| p.to_string_lossy().contains("panduan_padi_organik"))
        .unwrap_or_else(|| panic!("tidak ada file knowledge: {found:?}"));
    let content = fs::read_to_string(entry).unwrap();
    assert!(content.contains("Budidaya padi organik"), "{content}");
    assert!(!content.contains("var x=1"), "script harus di-strip");
    // Install ulang URL sama -> dedup, tetap sukses, satu entri katalog.
    let code = ext_commands::cmd_kl(
        &ctx,
        &argv(&[
            "install",
            &url,
            "--topic",
            "pertanian",
            "--subtopic",
            "padi",
            "--yes",
        ]),
    );
    assert_eq!(code, ExitCode::SUCCESS);
    let catalog = fs::read_to_string(root.join("library/.index/catalog.json")).unwrap();
    assert!(catalog.contains("\"count\": 1"), "{catalog}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn cli_list_commands_temp_root() {
    let root = temp_root("lists");
    let ctx = AppContext::new(root.clone());
    assert_eq!(
        ext_commands::cmd_skills(&ctx, &argv(&["list"])),
        ExitCode::SUCCESS
    );
    assert_eq!(
        ext_commands::cmd_plugin(&ctx, &argv(&["list"])),
        ExitCode::SUCCESS
    );
    assert_eq!(
        ext_commands::cmd_mcp(&ctx, &argv(&["list"])),
        ExitCode::SUCCESS
    );
    assert_eq!(
        ext_commands::cmd_kl(&ctx, &argv(&["list"])),
        ExitCode::SUCCESS
    );
    assert_eq!(
        ext_commands::cmd_obsidian(&ctx, &argv(&["status"])),
        ExitCode::SUCCESS
    );
    // Error nyata -> FAILURE.
    assert_eq!(
        ext_commands::cmd_skills(&ctx, &argv(&["inspect", "tidakada"])),
        ExitCode::FAILURE
    );
    assert_eq!(
        ext_commands::cmd_mcp(&ctx, &argv(&["test", "tidakada"])),
        ExitCode::FAILURE
    );
    assert_eq!(
        ext_commands::cmd_plugin(&ctx, &argv(&["remove", "tidakada"])),
        ExitCode::FAILURE
    );
    fs::remove_dir_all(root).ok();
}
