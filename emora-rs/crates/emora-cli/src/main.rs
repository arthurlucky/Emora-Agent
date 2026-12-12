//! `emora-rs` — Rust port of the EMORA CLI, built incrementally.
//!
//! Implemented so far (phase 1):
//! - `emora-rs --version`
//! - `emora-rs status [--root DIR]`  (subset of `cli/cmd-status.js`:
//!   identity, provider/model, skills, sessions, knowledge library;
//!   live Ollama/Telegram checks arrive with the provider/gateway phases)
//! - `emora-rs config list|get KEY [--root DIR]` (secrets redacted)
//!
//! Everything else still runs through the Node.js entry point
//! (`bin/emora.js`) until its phase lands. See `emora-rs/RUST_MIGRATION.md`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use emora_core::{redact_key, Config};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() {
    println!(
        "EMORA (Rust port) v{VERSION}\n\n\
         Usage:\n  \
         emora-rs status [--root DIR]        Status komponen EMORA\n  \
         emora-rs config list [--root DIR]   Daftar config (secret diredaksi)\n  \
         emora-rs config get KEY [--root DIR]\n  \
         emora-rs --version\n\n\
         --root: folder EMORA (berisi config.yml). Default: $EMORA_ROOT atau folder saat ini."
    );
}

fn is_sensitive(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "SEED_HASH"]
        .iter()
        .any(|marker| k.contains(marker))
}

fn display_value(key: &str, value: &str) -> String {
    if is_sensitive(key) {
        redact_key(value)
    } else {
        value.to_string()
    }
}

fn count_dirs(path: &Path) -> Option<usize> {
    let entries = fs::read_dir(path).ok()?;
    Some(
        entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .count(),
    )
}

fn count_sessions(root: &Path) -> Option<usize> {
    let entries = fs::read_dir(root.join("memory")).ok()?;
    Some(
        entries
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                name.ends_with(".json") && !name.starts_with("sessions.meta")
            })
            .count(),
    )
}

fn package_version(root: &Path) -> String {
    fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| VERSION.to_string())
}

fn row(label: &str, value: &str) {
    println!("  │  ●  {label:<26}{value}");
}

fn cmd_status(root: &Path) -> ExitCode {
    let cfg = Config::load(root);
    println!("\n  ╭─ EMORA STATUS (Rust)");
    println!("  │");
    println!("  │  AGENT");
    row("Name", &cfg.get("NAME", "Emora"));
    row("Version", &format!("v{}", package_version(root)));
    row("Config source", cfg.source);
    println!("  │");
    println!("  │  MODEL PROVIDER");
    row("Provider", &cfg.get("MODEL_PROVIDER", "—"));
    row("Model", &cfg.get("MODEL_NAME", "—"));
    println!("  │");
    println!("  │  SKILLS");
    match count_dirs(&root.join("skill")) {
        Some(n) => row("Total skill", &n.to_string()),
        None => row("Skill", "Folder tidak ditemukan"),
    }
    println!("  │");
    println!("  │  MEMORY & SESSIONS");
    match count_sessions(root) {
        Some(n) => row("Session files", &format!("{n} tersimpan")),
        None => row("Memory", "Folder belum ada"),
    }
    println!("  │");
    println!("  │  KNOWLEDGE LIBRARY");
    let catalog_path = root.join("library/.index/catalog.json");
    if let Ok(raw) = fs::read_to_string(&catalog_path) {
        let count = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v["count"].as_u64())
            .unwrap_or(0);
        row("Status", "Aktif");
        row("Total docs", &count.to_string());
    } else if root.join("library").is_dir() {
        row("Status", "Folder ada, index belum dibangun");
    } else {
        row("Status", "Belum ada");
    }
    let errors = cfg.validate();
    if !errors.is_empty() {
        println!("  │");
        println!("  │  CONFIG WARNINGS");
        for e in &errors {
            row("!", e);
        }
    }
    println!("  │");
    println!("  ╰─\n");
    if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn cmd_config(root: &Path, args: &[String]) -> ExitCode {
    let cfg = Config::load(root);
    match args.first().map(String::as_str) {
        Some("list") => {
            for key in cfg.keys() {
                if let Some(value) = cfg.get_raw(&key) {
                    println!("{key}={}", display_value(&key, &value));
                }
            }
            ExitCode::SUCCESS
        }
        Some("get") => match args.get(1) {
            Some(key) => {
                let value = cfg.get(key, "");
                if value.is_empty() {
                    eprintln!("{key} tidak terisi");
                    ExitCode::FAILURE
                } else {
                    println!("{}", display_value(key, &value));
                    ExitCode::SUCCESS
                }
            }
            None => {
                eprintln!("Usage: emora-rs config get KEY");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("Usage: emora-rs config list|get KEY");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut root: PathBuf = std::env::var("EMORA_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--root" {
            match args.get(i + 1) {
                Some(dir) => {
                    root = PathBuf::from(dir);
                    i += 2;
                }
                None => {
                    eprintln!("--root butuh argumen folder");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }

    match rest.first().map(String::as_str) {
        Some("--version") | Some("-V") | Some("version") => {
            println!("emora-rs {VERSION}");
            ExitCode::SUCCESS
        }
        Some("--help") | Some("-h") | Some("help") | None => {
            usage();
            ExitCode::SUCCESS
        }
        Some("status") => cmd_status(&root),
        Some("config") => cmd_config(&root, &rest[1..]),
        Some(other) => {
            eprintln!(
                "'{other}' belum diport ke Rust — masih lewat Node.js (bin/emora.js). \
                 Lihat emora-rs/RUST_MIGRATION.md untuk urutan fasenya."
            );
            ExitCode::FAILURE
        }
    }
}
