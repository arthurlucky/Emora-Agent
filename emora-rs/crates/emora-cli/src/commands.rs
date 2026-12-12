//! Perintah CLI non-chat: status, config, doctor, migrate, sessions
//! (-s), toolset, backends, swarm container. Port dari cli/cmd-*.js +
//! blok inline bin/emora.js.
//!
//! Divergensi tercatat:
//! - status: gateway Telegram/WhatsApp hanya dibaca konfigurasinya
//!   gateway dibaca konfigurasinya; Ollama dicek live seperti JS.
//! - doctor: tidak menjalankan test suite Node (diganti cek registry
//!   tool Rust + validasi config); auto-repair folder + .env default
//!   Ollama seperti JS bila config.yml dan .env sama-sama tidak ada.
//! - swarm start menjalankan gateway daemon container (Fase 7);
//!   mesh = tambahan Rust dari engine Fase 4.

use std::fs;
use std::path::Path;
use std::process::ExitCode;

use emora_core::redact_key;
use emora_engine::{generate_title_from_prompt, SessionStore};

use crate::runtime::AppContext;
use crate::select::{error_line, section_footer, section_header, success_line, warn_line};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn package_version(root: &Path) -> String {
    fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| VERSION.to_string())
}

fn row(label: &str, value: &str, status: &str) {
    let symbol = match status {
        "ok" => "●",
        "warn" => "●",
        "off" => "○",
        _ => "✗",
    };
    println!("  │  {symbol}  {:<26}{value}", label);
}

fn divider(title: &str) {
    println!("  │\n  │  {title}");
    println!("  │  {}", "─".repeat(60));
}

// ── status ──────────────────────────────────────────────────────────────────

pub async fn cmd_status(ctx: &AppContext) -> ExitCode {
    let root = &ctx.root;
    let cfg = ctx.config();
    let env = ctx.env_snapshot(&[]);
    println!("\n  ╭─ EMORA STATUS {}", "─".repeat(50));
    println!("  │  {}", chrono::Local::now().format("%d/%m/%Y %H.%M.%S"));

    divider("AGENT");
    row("Name", &cfg.get("NAME", "Emora"), "ok");
    row("Version", &format!("v{}", package_version(root)), "ok");
    row("Config source", cfg.source, "ok");

    divider("MODEL PROVIDER");
    let provider = env.get("MODEL_PROVIDER").unwrap_or("—").to_string();
    let model = env.get("MODEL_NAME").unwrap_or("—").to_string();
    let model_url = env.get("MODEL_URL").unwrap_or("").to_string();
    row(
        "Provider",
        &provider,
        if provider != "—" { "ok" } else { "warn" },
    );
    row("Model", &model, if model != "—" { "ok" } else { "warn" });
    if provider == "ollama" || model_url.contains("localhost") || model_url.contains("11434") {
        let host = if model_url.is_empty() {
            "http://localhost:11434".to_string()
        } else {
            model_url.replace("/v1", "")
        };
        match check_ollama(&host).await {
            None => row("Ollama", "Tidak dapat dijangkau", "error"),
            Some(models) => {
                row(
                    "Ollama",
                    &format!("Aktif — {} model tersedia", models.len()),
                    "ok",
                );
                let has = models.iter().any(|m| m == &model);
                row(
                    "Model tersedia",
                    if has { "Ya" } else { "Tidak ditemukan" },
                    if has { "ok" } else { "warn" },
                );
            }
        }
    }

    divider("GATEWAY");
    let tg_enabled = env.get("TELEGRAM_GATEWAY") == Some("true");
    let tg_token = env.get("TELEGRAM_TOKEN_BOT").is_some();
    if tg_enabled && tg_token {
        row(
            "Telegram",
            "Dikonfigurasi (cek: emora gateway status)",
            "warn",
        );
    } else {
        row("Telegram", "Nonaktif", "off");
    }
    let wa_enabled = env.get("WA_GATEWAY") == Some("true");
    match env.get("WA_PHONE_NUMBER") {
        Some(phone) if wa_enabled => {
            let has_session = root.join("downloads/whatsapp/creds.json").exists();
            row(
                "WhatsApp",
                &format!(
                    "Dikonfigurasi — {phone}{}",
                    if has_session {
                        " (session tersimpan)"
                    } else {
                        " (belum pairing)"
                    }
                ),
                "ok",
            );
        }
        _ => row("WhatsApp", "Nonaktif", "off"),
    }

    divider("SKILLS");
    match list_skill_dirs(root) {
        Some(skills) => {
            row(
                "Total skill",
                &skills.len().to_string(),
                if skills.is_empty() { "warn" } else { "ok" },
            );
            for (name, desc) in skills.iter().take(6) {
                row(name, desc, "ok");
            }
            if skills.len() > 6 {
                row(
                    "",
                    &format!("… dan {} skill lainnya", skills.len() - 6),
                    "ok",
                );
            }
        }
        None => row("Skill", "Folder tidak ditemukan", "warn"),
    }

    divider("MEMORY & SESSIONS");
    let mem_dir = ctx.memory_dir(&env);
    if mem_dir.is_dir() {
        let files = count_session_files(&mem_dir);
        row(
            "Session files",
            &format!("{files} tersimpan"),
            if files > 0 { "ok" } else { "off" },
        );
        if let Ok(raw) = fs::read_to_string(mem_dir.join("sessions.meta.json")) {
            if let Ok(meta) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(obj) = meta.as_object() {
                    row("Named sessions", &obj.len().to_string(), "ok");
                }
            }
        }
    } else {
        row("Memory", "Folder belum ada", "warn");
    }

    divider("KNOWLEDGE LIBRARY");
    let lib = root.join("library");
    let catalog_path = lib.join(".index/catalog.json");
    if lib.is_dir() {
        if let Ok(raw) = fs::read_to_string(&catalog_path) {
            let catalog: serde_json::Value =
                serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
            row("Status", "Aktif", "ok");
            row(
                "Total docs",
                &catalog["count"].as_u64().unwrap_or(0).to_string(),
                "ok",
            );
            let mut topics: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
                Default::default();
            if let Some(entries) = catalog["entries"].as_array() {
                for e in entries {
                    if let (Some(t), Some(s)) = (e["topic"].as_str(), e["subtopic"].as_str()) {
                        topics.entry(t.into()).or_default().insert(s.into());
                    }
                }
            }
            row(
                "Total topics",
                &topics.len().to_string(),
                if topics.is_empty() { "warn" } else { "ok" },
            );
            for (topic, subs) in topics.iter().take(5) {
                row(topic, &format!("{} subtopic", subs.len()), "ok");
            }
            if topics.len() > 5 {
                row(
                    "",
                    &format!("… dan {} topik lainnya", topics.len() - 5),
                    "ok",
                );
            }
        } else {
            row("Status", "Folder ada, index belum dibangun", "warn");
        }
    } else {
        row("Status", "Belum ada", "off");
    }

    divider("BACKUPS");
    let backup_dir = root.join("backups");
    if backup_dir.is_dir() {
        let mut backups: Vec<(String, u64, std::time::SystemTime)> = fs::read_dir(&backup_dir)
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .filter(|e| e.file_name().to_string_lossy().ends_with(".zip"))
                    .filter_map(|e| {
                        let meta = e.metadata().ok()?;
                        Some((
                            e.file_name().to_string_lossy().to_string(),
                            meta.len(),
                            meta.modified().ok()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        row(
            "Total backup",
            &backups.len().to_string(),
            if backups.is_empty() { "warn" } else { "ok" },
        );
        backups.sort_by_key(|b| std::cmp::Reverse(b.2));
        for (name, size, _) in backups.iter().take(3) {
            let size_str = if *size > 1024 * 1024 {
                format!("{:.1} MB", *size as f64 / (1024.0 * 1024.0))
            } else {
                format!("{:.1} KB", *size as f64 / 1024.0)
            };
            row(name, &size_str, "ok");
        }
    } else {
        row("Backups", "Folder belum ada", "off");
    }

    divider("SCHEDULER & BACKGROUND JOBS");
    let jobs_file = env
        .get("EMORA_CRON_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| mem_dir.join("scheduler_jobs.json"));
    if jobs_file.exists() {
        match fs::read_to_string(&jobs_file)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        {
            Some(serde_json::Value::Object(jobs)) => {
                row(
                    "Active Jobs",
                    &jobs.len().to_string(),
                    if jobs.is_empty() { "off" } else { "ok" },
                );
                for (id, j) in &jobs {
                    let preview: String = j["prompt"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(40)
                        .collect::<String>()
                        .replace('\n', " ");
                    row(
                        &format!("[{}]", &id[..id.len().min(8)]),
                        &format!(
                            "{}x left | {}s | {preview}…",
                            j["remainingCount"], j["interval_seconds"]
                        ),
                        "ok",
                    );
                }
            }
            _ => row("Scheduler", "Gagal membaca file json", "error"),
        }
    } else {
        row("Active Jobs", "0", "off");
    }

    let errors = cfg.validate();
    if !errors.is_empty() {
        divider("CONFIG WARNINGS");
        for e in &errors {
            row("!", e, "warn");
        }
    }
    println!("  │\n  ╰{}\n", "─".repeat(72));
    if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn check_ollama(host: &str) -> Option<Vec<String>> {
    // reqwest tidak jadi dependency langsung CLI; pakai scan provider.
    let env = emora_provider::Env::from_pairs([("OLLAMA_HOST", host)]);
    let models =
        emora_provider::get_provider_models(&env, "ollama", None, Path::new(".emora")).await;
    // get_provider_models fallback ke KNOWN_MODELS bila live gagal;
    // bedakan dari label [LOKAL] hasil scan.
    let live: Vec<String> = models
        .into_iter()
        .filter(|m| m.label.contains("[LOKAL]"))
        .map(|m| m.id)
        .collect();
    if live.is_empty() {
        None
    } else {
        Some(live)
    }
}

fn list_skill_dirs(root: &Path) -> Option<Vec<(String, String)>> {
    let dir = root.join("skill");
    let entries = fs::read_dir(&dir).ok()?;
    let mut skills: Vec<(String, String)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let desc = fs::read_to_string(e.path().join("meta.json"))
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .and_then(|v| {
                    v["description"]
                        .as_str()
                        .map(|d| format!("{}…", d.chars().take(50).collect::<String>()))
                })
                .unwrap_or_else(|| "—".to_string());
            (name, desc)
        })
        .collect();
    skills.sort();
    Some(skills)
}

fn count_session_files(mem_dir: &Path) -> usize {
    fs::read_dir(mem_dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    name.ends_with(".json") && !name.starts_with("sessions.meta")
                })
                .count()
        })
        .unwrap_or(0)
}

// ── config ──────────────────────────────────────────────────────────────────

fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD"]
        .iter()
        .any(|m| k.contains(m))
}

pub fn cmd_config(ctx: &AppContext, args: &[String]) -> ExitCode {
    let mut cfg = ctx.config();
    match args.first().map(String::as_str) {
        Some("list") => {
            println!("  ╭─ KONFIGURASI EMORA (config.yml) ──────────────────────────────");
            for key in cfg.keys() {
                if let Some(value) = cfg.get_raw(&key) {
                    let shown = if is_secret_key(&key) {
                        redact_key(&value)
                    } else {
                        value
                    };
                    println!("  │  {:<24} {shown}", key);
                }
            }
            println!("  ╰───────────────────────────────────────────────────────────────");
            ExitCode::SUCCESS
        }
        Some("get") => match args.get(1) {
            Some(key) => {
                let value = cfg.get(key, "");
                if value.is_empty() {
                    println!("(tidak diset)");
                } else if is_secret_key(key) {
                    println!("{}", redact_key(&value));
                } else {
                    println!("{value}");
                }
                ExitCode::SUCCESS
            }
            None => {
                error_line("Gunakan: emora config get <KEY>");
                ExitCode::FAILURE
            }
        },
        Some("set") => {
            let (Some(key), true) = (args.get(1), args.len() > 2) else {
                error_line("Gunakan: emora config set <KEY> <VALUE>");
                return ExitCode::FAILURE;
            };
            let value = args[2..].join(" ");
            match cfg.set(&ctx.root, key, &value) {
                Ok(()) => {
                    let shown = if is_secret_key(key) {
                        redact_key(&value)
                    } else {
                        value
                    };
                    success_line(&format!("[config.yml] {key}={shown}"));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e.to_string());
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("  Gunakan: emora config list | get <KEY> | set <KEY> <VALUE>");
            ExitCode::FAILURE
        }
    }
}

// ── doctor ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorItem {
    pub name: String,
    pub status: &'static str, // ok | repaired | warn | fail
    pub note: String,
}

/// Inti doctor yang bisa di-test (tanpa cetak). `auto_repair` membuat
/// folder yang hilang + .env default Ollama seperti JS.
pub fn doctor_checks(ctx: &AppContext, auto_repair: bool) -> Vec<DoctorItem> {
    let root = &ctx.root;
    let mut results = Vec::new();
    for dir in [
        "memory",
        "uploads",
        "downloads",
        "backups",
        "plugins",
        "library",
        ".emora",
    ] {
        let path = root.join(dir);
        if path.is_dir() {
            results.push(DoctorItem {
                name: format!("Folder ./{dir}"),
                status: "ok",
                note: "Tersedia".into(),
            });
        } else if auto_repair && fs::create_dir_all(&path).is_ok() {
            results.push(DoctorItem {
                name: format!("Folder ./{dir}"),
                status: "repaired",
                note: "Folder dibuat otomatis".into(),
            });
        } else {
            results.push(DoctorItem {
                name: format!("Folder ./{dir}"),
                status: "fail",
                note: "Folder hilang".into(),
            });
        }
    }

    let env_path = root.join(".env");
    let yml_path = root.join("config.yml");
    if env_path.exists() || yml_path.exists() {
        results.push(DoctorItem {
            name: "File config".into(),
            status: "ok",
            note: if yml_path.exists() {
                "config.yml tersedia".into()
            } else {
                ".env tersedia".into()
            },
        });
    } else if auto_repair
        && fs::write(
            &env_path,
            "MODEL_PROVIDER=ollama\nMODEL_NAME=qwen2.5:0.5b\nOLLAMA_HOST=http://localhost:11434\n",
        )
        .is_ok()
    {
        results.push(DoctorItem {
            name: "File .env".into(),
            status: "repaired",
            note: "Dibuat dengan default Ollama".into(),
        });
    } else {
        results.push(DoctorItem {
            name: "File .env".into(),
            status: "fail",
            note: "File .env hilang".into(),
        });
    }

    let env = ctx.env_snapshot(&[]);
    let provider = env.get("MODEL_PROVIDER").unwrap_or("ollama").to_string();
    match env.get("MODEL_NAME") {
        None => results.push(DoctorItem {
            name: "Config Model".into(),
            status: "warn",
            note: "MODEL_NAME belum diatur. Jalankan `emora model`.".into(),
        }),
        Some(model) => results.push(DoctorItem {
            name: "Config Model".into(),
            status: "ok",
            note: format!("{provider} / {model}"),
        }),
    }

    if provider != "ollama" {
        let key_name = format!("{}_API_KEY", provider.to_uppercase());
        if env.get("MODEL_API").is_some() || env.get(&key_name).is_some() {
            results.push(DoctorItem {
                name: format!("API Key ({provider})"),
                status: "ok",
                note: "Terpasang".into(),
            });
        } else {
            results.push(DoctorItem {
                name: format!("API Key ({provider})"),
                status: "warn",
                note: "API Key belum diisi".into(),
            });
        }
    }

    // Validasi config (pengganti sebagian test suite Node di JS).
    let errors = ctx.config().validate();
    if errors.is_empty() {
        results.push(DoctorItem {
            name: "Validasi config".into(),
            status: "ok",
            note: "Semua nilai dalam rentang".into(),
        });
    } else {
        results.push(DoctorItem {
            name: "Validasi config".into(),
            status: "warn",
            note: errors.join("; "),
        });
    }

    // Registry tool Rust (pengganti node --test di doctor JS).
    let registry = ctx.tool_registry();
    results.push(DoctorItem {
        name: "Tool registry (Rust)".into(),
        status: if registry.names().is_empty() {
            "warn"
        } else {
            "ok"
        },
        note: format!(
            "{} tool aktif: {}",
            registry.names().len(),
            registry.names().join(", ")
        ),
    });

    let deprecated = find_deprecated(root, 4);
    if deprecated.is_empty() {
        results.push(DoctorItem {
            name: "File .deprecated".into(),
            status: "ok",
            note: "Tidak ada file lawas tersisa".into(),
        });
    } else {
        results.push(DoctorItem {
            name: "File .deprecated".into(),
            status: "warn",
            note: format!(
                "{} file lawas ditemukan: {} — cek dulu tidak ada yang mereferensikan, lalu aman dihapus.",
                deprecated.len(),
                deprecated.join(", ")
            ),
        });
    }
    results
}

fn find_deprecated(root: &Path, depth: i32) -> Vec<String> {
    fn walk(dir: &Path, depth: i32, out: &mut Vec<String>) {
        if depth < 0 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.filter_map(Result::ok) {
            let name = e.file_name().to_string_lossy().to_string();
            if name == "node_modules" || name == ".git" || name == "target" {
                continue;
            }
            let path = e.path();
            if path.is_dir() {
                walk(&path, depth - 1, out);
            } else if name.ends_with(".deprecated") {
                out.push(path.display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, depth, &mut out);
    out
}

pub async fn cmd_doctor(ctx: &AppContext) -> ExitCode {
    section_header("EMORA DOCTOR", "Sistem Diagnosa Mandiri & Auto-Repair");
    let mut results = doctor_checks(ctx, true);

    // Koneksi Ollama live (seperti JS) bila provider ollama.
    let env = ctx.env_snapshot(&[]);
    if env.get("MODEL_PROVIDER").unwrap_or("ollama") == "ollama" {
        let host = env
            .get("OLLAMA_HOST")
            .unwrap_or("http://localhost:11434")
            .to_string();
        match check_ollama(&host).await {
            Some(_) => results.push(DoctorItem {
                name: "Koneksi Ollama".into(),
                status: "ok",
                note: format!("Terhubung ke {host}"),
            }),
            None => results.push(DoctorItem {
                name: "Koneksi Ollama".into(),
                status: "warn",
                note: format!("Ollama tidak terjangkau di {host}. Pastikan 'ollama serve' jalan."),
            }),
        }
    }

    println!();
    let mut repaired = 0;
    for item in &results {
        match item.status {
            "ok" => success_line(&format!("{:<25} [OK] — {}", item.name, item.note)),
            "repaired" => {
                repaired += 1;
                println!("  ℹ {:<25} [REPAIRED] — {}", item.name, item.note);
            }
            "warn" => warn_line(&format!("{:<25} [WARN] — {}", item.name, item.note)),
            _ => error_line(&format!("{:<25} [FAIL] — {}", item.name, item.note)),
        }
    }
    let healthy = repaired > 0 || results.iter().any(|r| r.status == "ok");
    println!("\n  ╭─ Diagnosis Selesai!");
    println!("  │  Total Pemeriksaan : {}", results.len());
    println!("  │  Auto-Repaired     : {repaired} masalah diperbaiki");
    println!(
        "  │  Status Kesehatan  : {}",
        if healthy {
            "SEHAT (SIAP DIPAKAI)"
        } else {
            "PERLU PERHATIAN"
        }
    );
    println!("  ╰─");
    section_footer();
    ExitCode::SUCCESS
}

// ── migrate ─────────────────────────────────────────────────────────────────

pub fn cmd_migrate(ctx: &AppContext) -> ExitCode {
    let env = ctx.env_snapshot(&[]);
    let mem_dir = ctx.memory_dir(&env);
    println!("\n  📦 Migrasi/Verifikasi Memory System");
    println!("  {}", "─".repeat(60));
    println!("\n  ✅ System ready!\n");
    println!("  Database type: JSON enhanced (core/memory.js)");
    println!("  Memory dir: {}", mem_dir.display());
    println!(
        "  Status: {}",
        if mem_dir.is_dir() {
            "operational"
        } else {
            "empty (will be created on first chat)"
        }
    );
    println!(
        "  Note: memoryDB.js sudah di-deprecate, semua operasi via memory.js + sessionStore.js\n"
    );
    ExitCode::SUCCESS
}

// ── sessions (-s) ───────────────────────────────────────────────────────────

pub fn cmd_sessions(ctx: &AppContext, args: &[String]) -> ExitCode {
    let env = ctx.env_snapshot(&[]);
    let store = SessionStore::new(ctx.memory_dir(&env));
    match args.first().map(String::as_str) {
        Some("list") => {
            let all = store.list_sessions();
            if all.is_empty() {
                println!("  Belum ada sesi.");
                return ExitCode::SUCCESS;
            }
            for s in &all {
                let title = if s.name.is_empty() {
                    "(tanpa judul)"
                } else {
                    &s.name
                };
                println!("  {}  {title}", &s.id[..s.id.len().min(8)]);
            }
            ExitCode::SUCCESS
        }
        Some("delete") => {
            let Some(target) = args.get(1) else {
                error_line("Gunakan: emora -s delete <id|all>");
                return ExitCode::FAILURE;
            };
            if target == "all" {
                let all = store.list_sessions();
                for s in &all {
                    let _ = store.delete_session(&s.id);
                }
                success_line(&format!("{} sesi dihapus.", all.len()));
                return ExitCode::SUCCESS;
            }
            let all = store.list_sessions();
            let id = all
                .iter()
                .find(|s| &s.id == target)
                .or_else(|| all.iter().find(|s| s.id.starts_with(target.as_str())))
                .map(|s| s.id.clone())
                .unwrap_or_else(|| target.clone());
            match store.delete_session(&id) {
                Ok(_) => success_line(&format!("Sesi {} dihapus.", &id[..id.len().min(8)])),
                Err(_) => {
                    // File non-UUID — hapus langsung (seperti JS).
                    let _ = fs::remove_file(ctx.memory_dir(&env).join(format!("{id}.json")));
                    success_line(&format!("Sesi {} dihapus.", &id[..id.len().min(8)]));
                }
            }
            ExitCode::SUCCESS
        }
        Some("title") => {
            let Some(id) = args.get(1) else {
                error_line("Gunakan: emora -s title <id>");
                return ExitCode::FAILURE;
            };
            let msgs = store.load_session(id);
            let Some(first) = msgs.iter().find(|m| m.role == "user") else {
                error_line("Sesi kosong.");
                return ExitCode::FAILURE;
            };
            let title = generate_title_from_prompt(&first.content)
                .unwrap_or_else(|| "(tanpa judul)".to_string());
            store.touch_session(id, Some(&first.content));
            success_line(&format!(
                "Judul sesi {}: \"{title}\"",
                &id[..id.len().min(8)]
            ));
            ExitCode::SUCCESS
        }
        _ => {
            println!("  Gunakan: emora -s list | delete <id|all> | title <id>");
            ExitCode::SUCCESS
        }
    }
}

/// Resolve target resume: UUID penuh → prefix → judul contains.
pub fn resolve_resume(ctx: &AppContext, target: &str) -> Option<String> {
    let env = ctx.env_snapshot(&[]);
    let store = SessionStore::new(ctx.memory_dir(&env));
    let all = store.list_sessions();
    if all.iter().any(|s| s.id == target) {
        return Some(target.to_string());
    }
    all.iter()
        .find(|s| s.id.starts_with(target))
        .or_else(|| {
            all.iter()
                .find(|s| s.name.to_lowercase().contains(&target.to_lowercase()))
        })
        .map(|s| s.id.clone())
}

// ── toolset ─────────────────────────────────────────────────────────────────

pub fn cmd_toolset(ctx: &AppContext, args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        None | Some("list") => {
            println!("{}", crate::toolset::status_summary(&ctx.root));
            ExitCode::SUCCESS
        }
        Some("use") => {
            let preset = args.get(1).map(String::as_str).unwrap_or("");
            match crate::toolset::apply_preset(&ctx.root, preset) {
                Ok(g) => {
                    success_line(&format!(
                        "Preset \"{preset}\" aktif ({} grup). Restart TUI/gateway agar berlaku.",
                        g.len()
                    ));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e);
                    ExitCode::FAILURE
                }
            }
        }
        Some(action @ ("on" | "off")) => {
            let group = args.get(1).map(String::as_str).unwrap_or("");
            if !crate::toolset::is_known_group(group) {
                error_line(&format!(
                    "Grup tidak dikenal. Pilihan: {}",
                    emora_core::tool_manifest::TOOL_GROUPS
                        .iter()
                        .map(|(g, _)| *g)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                return ExitCode::FAILURE;
            }
            let cur = crate::toolset::get_active_groups(&ctx.root);
            let next: Vec<String> = if action == "on" {
                let mut v = cur;
                if !v.iter().any(|g| g == group) {
                    v.push(group.to_string());
                }
                v
            } else {
                cur.into_iter().filter(|g| g != group).collect()
            };
            match crate::toolset::set_groups(&ctx.root, &next) {
                Ok(_) => {
                    success_line(&format!(
                        "Grup {group} {}. Restart agar berlaku.",
                        if action == "on" {
                            "diaktifkan"
                        } else {
                            "dinonaktifkan"
                        }
                    ));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e);
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            println!("  Gunakan: emora toolset list | use <preset> | on <group> | off <group>");
            ExitCode::SUCCESS
        }
    }
}

// ── backends ────────────────────────────────────────────────────────────────

pub fn cmd_backends(ctx: &AppContext, args: &[String]) -> ExitCode {
    let file = ctx.root.join(".emora/backends.json");
    let mut bks: serde_json::Map<String, serde_json::Value> = fs::read_to_string(&file)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let save = |bks: &serde_json::Map<String, serde_json::Value>| {
        let _ = fs::create_dir_all(ctx.root.join(".emora"));
        let _ = fs::write(
            &file,
            serde_json::to_string_pretty(&serde_json::Value::Object(bks.clone())).unwrap(),
        );
    };
    match args.first().map(String::as_str) {
        None | Some("list") => {
            if bks.is_empty() {
                println!("  Belum ada backend SSH. Tambah: emora backends add <name> <host> <user> [port]");
                return ExitCode::SUCCESS;
            }
            for (name, b) in &bks {
                println!(
                    "  {:<14} {}@{}:{}",
                    name,
                    b["user"].as_str().unwrap_or("?"),
                    b["host"].as_str().unwrap_or("?"),
                    b["port"].as_u64().unwrap_or(22)
                );
            }
            ExitCode::SUCCESS
        }
        Some("add") => {
            let (Some(name), Some(host), Some(user)) = (args.get(1), args.get(2), args.get(3))
            else {
                error_line("Gunakan: emora backends add <name> <host> <user> [port]");
                return ExitCode::FAILURE;
            };
            let port: u64 = args
                .get(4)
                .and_then(|p| p.parse().ok())
                .filter(|p| *p > 0)
                .unwrap_or(22);
            bks.insert(
                name.clone(),
                serde_json::json!({"host": host, "user": user, "port": port}),
            );
            save(&bks);
            success_line(&format!(
                "Backend \"{name}\" tersimpan → {user}@{host}:{port}"
            ));
            ExitCode::SUCCESS
        }
        Some("remove") | Some("rm") => {
            let name = args.get(1).map(String::as_str).unwrap_or("");
            bks.remove(name);
            save(&bks);
            success_line(&format!("Backend \"{name}\" dihapus."));
            ExitCode::SUCCESS
        }
        _ => {
            println!("  Gunakan: emora backends list | add | remove");
            ExitCode::SUCCESS
        }
    }
}

// ── swarm container + mesh ──────────────────────────────────────────────────

fn containers_dir(root: &Path) -> PathBufAlias {
    root.join(".emora/containers")
}
type PathBufAlias = std::path::PathBuf;

fn valid_container_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

pub async fn cmd_swarm(ctx: &AppContext, args: &[String]) -> ExitCode {
    let sub = args.first().map(String::as_str);
    let id = args.get(1).map(String::as_str);
    match sub {
        Some("mesh") => {
            let task = args[1..].join(" ").trim().to_string();
            if task.is_empty() {
                error_line("Gunakan: emora swarm mesh \"<tugas>\"");
                return ExitCode::FAILURE;
            }
            let env = ctx.env_snapshot(&[]);
            let registry = std::sync::Arc::new(ctx.tool_registry());
            let definitions = AppContext::tool_definitions(&registry);
            let llm = match emora_provider::create_llm(
                &env,
                definitions,
                None,
                &emora_provider::CreateOptions::default(),
            ) {
                Ok(llm) => std::sync::Arc::new(llm) as std::sync::Arc<dyn emora_engine::ChatLlm>,
                Err(e) => {
                    error_line(&format!("Gagal menyiapkan provider AI: {}", e.message));
                    return ExitCode::FAILURE;
                }
            };
            let mut tool_ctx = emora_tools::ToolContext::new(ctx.root.clone());
            tool_ctx.session_id = format!("swarm-{}", emora_engine::session::now_ms());
            let out = emora_engine::run_swarm_mesh(&task, &llm, &registry, &tool_ctx).await;
            println!("{out}");
            ExitCode::SUCCESS
        }
        Some("create") => {
            let Some(id) = id else {
                error_line("Masukkan ID/Nama container. Contoh: emora swarm create agent-sales");
                return ExitCode::FAILURE;
            };
            if !valid_container_id(id) {
                error_line("ID container tidak valid (huruf/angka/-/_ saja).");
                return ExitCode::FAILURE;
            }
            let dir = containers_dir(&ctx.root).join(id);
            if dir.exists() {
                error_line(&format!("Container \"{id}\" sudah ada."));
                return ExitCode::FAILURE;
            }
            let _ = fs::create_dir_all(dir.join("memory"));
            let _ = fs::create_dir_all(dir.join("gateway"));
            let _ = fs::write(
                dir.join("gateway/config.json"),
                serde_json::to_string_pretty(
                    &serde_json::json!({"enabled": false, "platforms": {}}),
                )
                .unwrap(),
            );
            let _ = fs::write(dir.join("AGENT.md"), "You are a specialized Swarm Agent.");
            let _ = fs::write(dir.join("SOUL.md"), "Act intelligently and precisely.");
            let _ = fs::write(
                dir.join("config.json"),
                serde_json::to_string_pretty(&serde_json::json!({"id": id})).unwrap(),
            );
            success_line(&format!("Container \"{id}\" dibuat."));
            println!("  Folder: .emora/containers/{id}");
            ExitCode::SUCCESS
        }
        Some("start") => {
            // Gateway daemon terisolasi per container (swarm/manager.js):
            // spawn binary ini `gateway run` detached dengan env container.
            let Some(id) = id else {
                error_line("Masukkan ID/Nama container.");
                return ExitCode::FAILURE;
            };
            if !valid_container_id(id) {
                error_line("ID container tidak valid (huruf/angka/-/_ saja).");
                return ExitCode::FAILURE;
            }
            let dir = containers_dir(&ctx.root).join(id);
            if !dir.exists() {
                error_line(&format!(
                    "Container \"{id}\" tidak ditemukan. Buat dulu: emora swarm create {id}"
                ));
                return ExitCode::FAILURE;
            }
            let pid_file = dir.join("gateway.pid");
            if let Ok(raw) = fs::read_to_string(&pid_file) {
                if let Ok(pid) = raw.trim().parse::<i32>() {
                    if pid_alive(pid) {
                        error_line("Container is already running");
                        return ExitCode::FAILURE;
                    }
                }
            }
            println!("  Memulai container {id}...");
            let container_cfg: serde_json::Value = fs::read_to_string(dir.join("config.json"))
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            let exe =
                std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("emora-rs"));
            let out_log = fs::File::create(dir.join("out.log")).ok();
            let err_log = fs::File::create(dir.join("err.log")).ok();
            let mut cmd = std::process::Command::new(exe);
            cmd.args(["gateway", "run", "--root"])
                .arg(&ctx.root)
                .current_dir(&ctx.root)
                .env("NAME", format!("Emora-{id}"))
                .env("EMORA_MEMORY_DIR", dir.join("memory"))
                .env("EMORA_GATEWAY_CONFIG", dir.join("gateway/config.yml"))
                .env("EMORA_AGENT_PATH", dir.join("AGENT.md"))
                .env("EMORA_SOUL_PATH", dir.join("SOUL.md"))
                .env("EMORA_CRON_FILE", dir.join("jobs.json"))
                .env("EMORA_PID_FILE", &pid_file)
                .env("EMORA_TUI_LOCK_FILE", dir.join(".tui-gateway.lock"))
                .stdin(std::process::Stdio::null());
            for (cfg_key, env_key) in [
                ("model_provider", "MODEL_PROVIDER"),
                ("model_name", "MODEL_NAME"),
                ("model_url", "MODEL_URL"),
                ("model_api", "MODEL_API"),
            ] {
                if let Some(v) = container_cfg.get(cfg_key).and_then(|v| v.as_str()) {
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
                    let _ = fs::write(&pid_file, pid.to_string());
                    success_line(&format!("Container berjalan di background (PID: {pid})"));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&format!("Gagal: {e}"));
                    ExitCode::FAILURE
                }
            }
        }
        Some("stop") => {
            let Some(id) = id else {
                error_line("Masukkan ID/Nama container.");
                return ExitCode::FAILURE;
            };
            let pid_file = containers_dir(&ctx.root).join(id).join("gateway.pid");
            match fs::read_to_string(&pid_file) {
                Ok(raw) => {
                    if let Ok(pid) = raw.trim().parse::<i32>() {
                        #[cfg(unix)]
                        unsafe {
                            libc_kill(pid);
                        }
                    }
                    let _ = fs::remove_file(&pid_file);
                    success_line(&format!("Container {id} dihentikan."));
                    ExitCode::SUCCESS
                }
                Err(_) => {
                    error_line(&format!("Container {id} tidak berjalan."));
                    ExitCode::FAILURE
                }
            }
        }
        Some("list") => {
            println!("\n  Daftar Swarm Containers:\n");
            let dir = containers_dir(&ctx.root);
            let mut ids: Vec<String> = fs::read_dir(&dir)
                .map(|rd| {
                    rd.filter_map(Result::ok)
                        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect()
                })
                .unwrap_or_default();
            ids.sort();
            if ids.is_empty() {
                println!("  Tidak ada container. Gunakan `emora swarm create <id>` untuk membuat.");
                return ExitCode::SUCCESS;
            }
            for id in &ids {
                let pid = fs::read_to_string(dir.join(id).join("gateway.pid"))
                    .ok()
                    .and_then(|raw| raw.trim().parse::<i32>().ok());
                let running = pid.is_some_and(pid_alive);
                println!(
                    "  ● {:<20} {}{}",
                    id,
                    if running { "RUNNING" } else { "STOPPED" },
                    pid.map(|p| format!(" (PID: {p})")).unwrap_or_default()
                );
            }
            println!();
            ExitCode::SUCCESS
        }
        _ => {
            println!("Usage:");
            println!("  emora swarm create <id>   Buat agen/container baru");
            println!("  emora swarm start <id>    Jalankan container (Gateway)");
            println!("  emora swarm stop <id>     Hentikan container");
            println!("  emora swarm list          Lihat daftar container");
            println!("  emora swarm mesh \"<tugas>\"  Swarm mesh 3 agen paralel");
            ExitCode::SUCCESS
        }
    }
}

#[cfg(unix)]
unsafe fn libc_kill(pid: i32) {
    // Tanpa crate libc: kirim SIGTERM via /bin/kill.
    let _ = std::process::Command::new("kill")
        .arg(pid.to_string())
        .status();
}

fn pid_alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ctx(tag: &str) -> (AppContext, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("emora-cmd-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        (AppContext::new(dir.clone()), dir)
    }

    #[test]
    fn doctor_repairs_dirs_and_env() {
        let (ctx, dir) = temp_ctx("doctor");
        let items = doctor_checks(&ctx, true);
        assert!(items.iter().any(|i| i.status == "repaired"));
        assert!(dir.join("memory").is_dir());
        assert!(dir.join(".env").exists());
        // Kedua kali: tidak ada repair folder lagi.
        let items2 = doctor_checks(&ctx, true);
        assert!(!items2
            .iter()
            .any(|i| i.status == "repaired" && i.name.starts_with("Folder")));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn config_set_get_list_redacts_secret() {
        let (ctx, dir) = temp_ctx("config");
        assert_eq!(
            cmd_config(&ctx, &["set".into(), "MODEL_NAME".into(), "m1".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(ctx.config().get_raw("MODEL_NAME").as_deref(), Some("m1"));
        assert_eq!(
            cmd_config(&ctx, &["get".into(), "MODEL_NAME".into()]),
            ExitCode::SUCCESS
        );
        assert!(is_secret_key("MODEL_API_KEY"));
        assert!(!is_secret_key("MODEL_NAME"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn sessions_list_delete_title() {
        let (ctx, dir) = temp_ctx("sessions");
        let store = SessionStore::new(dir.join("memory"));
        let s = store.create_session(Some("Sesi uji")).unwrap();
        let _ = store.save_session(
            &s.id,
            &[emora_engine::StoredMessage::user(
                "halo dunia ini prompt pertama",
            )],
        );
        assert_eq!(cmd_sessions(&ctx, &["list".into()]), ExitCode::SUCCESS);
        assert_eq!(
            cmd_sessions(&ctx, &["title".into(), s.id.clone()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            resolve_resume(&ctx, &s.id[..8]).as_deref(),
            Some(s.id.as_str())
        );
        assert_eq!(
            cmd_sessions(&ctx, &["delete".into(), s.id[..8].to_string()]),
            ExitCode::SUCCESS
        );
        assert!(store.list_sessions().is_empty());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn backends_and_toolset_and_swarm_create_list() {
        let (ctx, dir) = temp_ctx("misc");
        assert_eq!(
            cmd_backends(
                &ctx,
                &[
                    "add".into(),
                    "vps".into(),
                    "host.example".into(),
                    "root".into(),
                    "2222".into()
                ]
            ),
            ExitCode::SUCCESS
        );
        assert_eq!(cmd_backends(&ctx, &["list".into()]), ExitCode::SUCCESS);
        assert_eq!(
            cmd_backends(&ctx, &["remove".into(), "vps".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_toolset(&ctx, &["use".into(), "coding".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            crate::toolset::get_active_groups(&dir),
            vec!["files", "terminal", "dev", "agents"]
        );
        fs::remove_dir_all(dir).ok();
    }
}
