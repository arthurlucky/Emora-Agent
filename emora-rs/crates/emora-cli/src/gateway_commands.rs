//! `emora gateway|bot|send` — port cli/cmd-gateway.js, cmd-bot.js,
//! cmd-send.js di atas crate emora-gateway (Fase 7).

use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::sync::Arc;

use serde_json::json;

use emora_gateway::config as gw_config;
use emora_gateway::{daemon, BotRegistry, Hub, Manager};

use crate::runtime::AppContext;
use crate::select::{
    confirm, error_line, info_line, input, section_footer, section_header, select, success_line,
    warn_line, Choice,
};

fn env_get(ctx: &AppContext) -> emora_gateway::EnvGet {
    let env = ctx.env_snapshot(&[]);
    Arc::new(move |key: &str| {
        env.get(key)
            .map(str::to_string)
            .or_else(|| std::env::var(key).ok())
    })
}

fn build_manager(ctx: &AppContext) -> Result<Arc<Manager>, String> {
    let hub = Hub::new();
    let deps = ctx.gateway_deps(hub.clone())?;
    Ok(Manager::new(deps, hub))
}

async fn wait_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => println!("\nMenerima SIGINT, menghentikan gateway..."),
            _ = async {
                match &mut term {
                    Some(s) => { s.recv().await; }
                    None => std::future::pending::<()>().await,
                }
            } => println!("\nMenerima SIGTERM, menghentikan gateway..."),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        println!("\nMenerima SIGINT, menghentikan gateway...");
    }
}

pub async fn cmd_gateway(ctx: &AppContext, args: &[String]) -> ExitCode {
    let sub = args
        .first()
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "status".into());
    let rest = &args[args.len().min(1)..];
    match sub.as_str() {
        "status" => gateway_status(ctx),
        "setup" => gateway_setup(ctx),
        "start" => gateway_start(ctx, rest.first().map(String::as_str), false).await,
        "run" => gateway_start(ctx, None, true).await,
        "stop" => gateway_stop(ctx, rest.first().map(String::as_str)),
        "users" => gateway_users(ctx),
        "cron" => gateway_cron(ctx, rest),
        "install-service" => match daemon::install_service(&ctx.root) {
            Ok(result) => {
                success_line("Service ter-install & dijalankan.");
                if let Some(path) = result.path {
                    info_line("File", &path);
                }
                if let Some(note) = result.note {
                    info_line("Catatan", &note);
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                error_line(&e);
                ExitCode::FAILURE
            }
        },
        "uninstall-service" => match daemon::uninstall_service() {
            Ok(_) => {
                success_line("Service dicopot.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                error_line(&e);
                ExitCode::FAILURE
            }
        },
        "restart-service" => match daemon::restart_service(&ctx.root) {
            Ok(_) => {
                success_line("Service di-restart.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                error_line(&e);
                ExitCode::FAILURE
            }
        },
        "service-status" => {
            let status = daemon::service_status();
            info_line("Terinstall", if status.installed { "ya" } else { "tidak" });
            info_line(
                "Status",
                if status.active {
                    "aktif"
                } else {
                    "tidak aktif"
                },
            );
            ExitCode::SUCCESS
        }
        other => {
            error_line(&format!("Sub-command '{other}' tidak dikenal."));
            println!("  Pakai: status | setup | start [platform] | stop [platform] | run | users | cron | install-service | uninstall-service | service-status | restart-service");
            ExitCode::FAILURE
        }
    }
}

fn gateway_status(ctx: &AppContext) -> ExitCode {
    section_header("EMORA Gateway", "Status platform & daemon");
    let (running, pid) = daemon::daemon_status(&ctx.root);
    info_line(
        "Daemon",
        &if running {
            format!("berjalan (PID {})", pid.unwrap_or(0))
        } else {
            "tidak berjalan".into()
        },
    );
    let cfg = gw_config::load(&ctx.root, &|k| env_get(ctx)(k));
    if cfg.platforms.is_empty() {
        warn_line("belum ada yang dikonfigurasi — jalankan 'emora gateway setup'");
    }
    for (name, platform) in &cfg.platforms {
        info_line(
            name,
            if platform.enabled {
                "aktif di config"
            } else {
                "nonaktif"
            },
        );
    }
    println!("  Catatan: sesi live hanya terlihat dari proses yang menjalankan gateway.");
    section_footer();
    ExitCode::SUCCESS
}

fn gateway_setup(ctx: &AppContext) -> ExitCode {
    section_header("EMORA Gateway", "Setup platform");
    let choices = vec![
        Choice::new("Telegram", "telegram"),
        Choice::new("WhatsApp", "whatsapp"),
        Choice::new("Discord", "discord"),
        Choice::new("Slack", "slack"),
        Choice::new("Matrix", "matrix"),
    ];
    let platform = match select("Pilih platform:", &choices) {
        Ok(p) => p,
        Err(_) => return ExitCode::SUCCESS,
    };
    let get = env_get(ctx);
    let cfg = gw_config::load(&ctx.root, &|k| get(k));
    let existing = cfg.get(&platform).cloned();
    let ask = |prompt: &str, default: &str, secret: bool| -> Option<String> {
        input(prompt, default, secret).ok()
    };
    let mut patch = json!({});
    match platform.as_str() {
        "telegram" => {
            let token = ask(
                "Token bot Telegram (dari @BotFather): ",
                existing.as_ref().map(|p| p.token.as_str()).unwrap_or(""),
                true,
            );
            let Some(token) = token else {
                return ExitCode::SUCCESS;
            };
            let allowed = ask(
                "Allowed chat/user ID (pisah koma, kosongkan = owner saja): ",
                &existing
                    .as_ref()
                    .map(|p| p.allowed_users().join(","))
                    .unwrap_or_default(),
                false,
            );
            let Some(allowed) = allowed else {
                return ExitCode::SUCCESS;
            };
            patch = json!({"token": token, "allowedUsers": split_csv(&allowed)});
        }
        "whatsapp" => {
            let phone = ask(
                "Nomor WhatsApp (mis. 62812xxxx): ",
                existing
                    .as_ref()
                    .and_then(|p| p.extra_str("phoneNumber"))
                    .unwrap_or(""),
                false,
            );
            let Some(phone) = phone else {
                return ExitCode::SUCCESS;
            };
            let allowed = ask(
                "Allowed numbers (pisah koma, kosongkan = tidak ada yang boleh): ",
                &existing
                    .as_ref()
                    .map(|p| p.allowed_users().join(","))
                    .unwrap_or_default(),
                false,
            );
            let Some(allowed) = allowed else {
                return ExitCode::SUCCESS;
            };
            patch = json!({
                "allowedUsers": split_csv(&allowed),
                "extra": {"phoneNumber": phone}
            });
            warn_line("WhatsApp butuh Node.js + @whiskeysockets/baileys (npm install) dan pairing code saat pertama jalan.");
        }
        "discord" => {
            let token = ask(
                "Token bot Discord: ",
                existing.as_ref().map(|p| p.token.as_str()).unwrap_or(""),
                true,
            );
            let Some(token) = token else {
                return ExitCode::SUCCESS;
            };
            let guild = ask(
                "Guild ID (kosongkan = semua guild): ",
                existing
                    .as_ref()
                    .and_then(|p| p.extra_str("guildId"))
                    .unwrap_or(""),
                false,
            );
            let Some(guild) = guild else {
                return ExitCode::SUCCESS;
            };
            let allowed = ask(
                "Allowed user ID (pisah koma, kosongkan = semua): ",
                &existing
                    .as_ref()
                    .map(|p| p.allowed_users().join(","))
                    .unwrap_or_default(),
                false,
            );
            let Some(allowed) = allowed else {
                return ExitCode::SUCCESS;
            };
            let max_users = ask("Maks user aktif (0 = tanpa batas): ", "0", false);
            let Some(max_users) = max_users else {
                return ExitCode::SUCCESS;
            };
            patch = json!({
                "token": token,
                "allowedUsers": split_csv(&allowed),
                "maxUsers": max_users.parse::<i64>().unwrap_or(0),
                "extra": {"guildId": guild}
            });
        }
        "slack" => {
            let bot = ask(
                "Slack Bot Token (xoxb-...): ",
                existing
                    .as_ref()
                    .and_then(|p| p.field("botToken"))
                    .unwrap_or(""),
                true,
            );
            let Some(bot) = bot else {
                return ExitCode::SUCCESS;
            };
            let app = ask(
                "Slack App Token (xapp-...): ",
                existing
                    .as_ref()
                    .and_then(|p| p.field("appToken"))
                    .unwrap_or(""),
                true,
            );
            let Some(app) = app else {
                return ExitCode::SUCCESS;
            };
            let allowed = ask(
                "Allowed user ID (pisah koma, kosongkan = semua): ",
                &existing
                    .as_ref()
                    .map(|p| p.allowed_users().join(","))
                    .unwrap_or_default(),
                false,
            );
            let Some(allowed) = allowed else {
                return ExitCode::SUCCESS;
            };
            patch = json!({"botToken": bot, "appToken": app, "allowedUsers": split_csv(&allowed)});
        }
        "matrix" => {
            let base = ask(
                "Homeserver URL: ",
                existing
                    .as_ref()
                    .and_then(|p| p.field("baseUrl"))
                    .unwrap_or("https://matrix.org"),
                false,
            );
            let Some(base) = base else {
                return ExitCode::SUCCESS;
            };
            let token = ask(
                "Access token: ",
                existing
                    .as_ref()
                    .and_then(|p| p.field("accessToken"))
                    .unwrap_or(""),
                true,
            );
            let Some(token) = token else {
                return ExitCode::SUCCESS;
            };
            let user = ask(
                "User ID (@bot:server): ",
                existing
                    .as_ref()
                    .and_then(|p| p.field("userId"))
                    .unwrap_or(""),
                false,
            );
            let Some(user) = user else {
                return ExitCode::SUCCESS;
            };
            let allowed = ask(
                "Allowed user ID (pisah koma, kosongkan = semua): ",
                &existing
                    .as_ref()
                    .map(|p| p.allowed_users().join(","))
                    .unwrap_or_default(),
                false,
            );
            let Some(allowed) = allowed else {
                return ExitCode::SUCCESS;
            };
            patch = json!({
                "baseUrl": base, "accessToken": token, "userId": user,
                "allowedUsers": split_csv(&allowed)
            });
        }
        _ => {}
    }
    let enabled = confirm(&format!("Aktifkan gateway {platform} sekarang?"), true).unwrap_or(false);
    patch["enabled"] = json!(enabled);
    match gw_config::set_platform(&ctx.root, &|k| get(k), &platform, &patch) {
        Ok(_) => {
            success_line(&format!("Konfigurasi {platform} tersimpan."));
            println!("  Jalankan: emora gateway start {platform}");
            println!("  Setup platform lain: emora gateway setup");
            section_footer();
            ExitCode::SUCCESS
        }
        Err(e) => {
            error_line(&e);
            ExitCode::FAILURE
        }
    }
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

async fn gateway_start(ctx: &AppContext, platform: Option<&str>, daemon_mode: bool) -> ExitCode {
    let get = env_get(ctx);
    if let Some(platform) = platform {
        let cfg = gw_config::load(&ctx.root, &|k| get(k));
        if cfg.get(platform).is_none() {
            error_line(&format!(
                "Platform '{platform}' belum dikonfigurasi. Jalankan 'emora gateway setup' dulu."
            ));
            return ExitCode::FAILURE;
        }
        let _ =
            gw_config::set_platform(&ctx.root, &|k| get(k), platform, &json!({"enabled": true}));
    }
    if daemon_mode {
        if daemon::is_running(&ctx.root) {
            error_line("Gateway sudah berjalan di proses lain.");
            return ExitCode::FAILURE;
        }
        daemon::write_pid(&ctx.root);
    } else if !daemon::try_acquire_tui_lock(&ctx.root) {
        error_line(
            "Gateway sudah dijalankan proses lain (daemon atau TUI). Cek 'emora gateway status'.",
        );
        return ExitCode::FAILURE;
    }
    let manager = match build_manager(ctx) {
        Ok(m) => m,
        Err(e) => {
            error_line(&format!("Gagal menyiapkan gateway: {e}"));
            if daemon_mode {
                daemon::remove_pid(&ctx.root);
            } else {
                daemon::release_tui_lock(&ctx.root);
            }
            return ExitCode::FAILURE;
        }
    };
    let results = match platform {
        Some(platform) => {
            manager.start_cron();
            vec![(platform.to_string(), manager.start(platform).await)]
        }
        None => manager.start_all_enabled().await,
    };
    let mut any_ok = false;
    for (name, result) in &results {
        match result {
            Ok(()) => {
                any_ok = true;
                success_line(&format!("{name}: aktif"));
            }
            Err(e) => error_line(&format!("{name}: {e}")),
        }
    }
    if !any_ok && !daemon_mode {
        warn_line("Gak ada gateway yang berhasil jalan. Proses dihentikan.");
        manager.stop_all().await;
        daemon::release_tui_lock(&ctx.root);
        return ExitCode::FAILURE;
    }
    if results.is_empty() {
        warn_line(
            "Tidak ada platform gateway yang aktif di config. Jalankan 'emora gateway setup'.",
        );
    }
    println!("  Tekan Ctrl+C untuk berhenti.");
    wait_signal().await;
    manager.stop_all().await;
    if daemon_mode {
        daemon::remove_pid(&ctx.root);
    } else {
        daemon::release_tui_lock(&ctx.root);
    }
    ExitCode::SUCCESS
}

fn gateway_stop(ctx: &AppContext, platform: Option<&str>) -> ExitCode {
    match platform {
        Some(platform) => {
            let get = env_get(ctx);
            let cfg = gw_config::load(&ctx.root, &|k| get(k));
            if cfg.get(platform).is_none() {
                error_line(&format!("Platform '{platform}' tidak dikenal."));
                return ExitCode::FAILURE;
            }
            let _ = gw_config::set_platform(
                &ctx.root,
                &|k| get(k),
                platform,
                &json!({"enabled": false}),
            );
            success_line(&format!("'{platform}' dinonaktifkan di config."));
            warn_line("Restart daemon agar perubahan berlaku: emora gateway restart-service");
            ExitCode::SUCCESS
        }
        None => match daemon::stop_daemon(&ctx.root) {
            Ok(pid) => {
                success_line(&format!("Daemon (PID {pid}) dihentikan."));
                ExitCode::SUCCESS
            }
            Err(e) => {
                error_line(&e);
                ExitCode::FAILURE
            }
        },
    }
}

fn gateway_users(ctx: &AppContext) -> ExitCode {
    section_header("EMORA Gateway", "Allowlist per platform");
    let cfg = gw_config::load(&ctx.root, &|k| env_get(ctx)(k));
    if cfg.platforms.is_empty() {
        warn_line("belum ada yang dikonfigurasi — jalankan 'emora gateway setup'");
    }
    for (name, platform) in &cfg.platforms {
        let users = platform.allowed_users();
        info_line(
            name,
            &if users.is_empty() {
                "(semua diizinkan)".into()
            } else {
                users.join(", ")
            },
        );
    }
    println!("  Sesi live: /gateway status di TUI.");
    section_footer();
    ExitCode::SUCCESS
}

fn gateway_cron(ctx: &AppContext, args: &[String]) -> ExitCode {
    let store = emora_gateway::CronStore::new(&ctx.root);
    let sub = args
        .first()
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "list".into());
    match sub.as_str() {
        "list" => {
            let jobs = store.list_jobs();
            if jobs.is_empty() {
                warn_line("belum ada. Buat lewat '/cron create' dari chat platform.");
                return ExitCode::SUCCESS;
            }
            for job in &jobs {
                println!(
                    "  {}: {} · {} · \"{}\"",
                    job.name,
                    if job.enabled { "aktif" } else { "nonaktif" },
                    job.schedule,
                    job.prompt
                );
            }
            ExitCode::SUCCESS
        }
        "enable" | "disable" | "delete" => {
            let Some(name) = args.get(1) else {
                error_line("Sebutkan nama job.");
                return ExitCode::FAILURE;
            };
            let result = match sub.as_str() {
                "enable" => store.set_enabled(name, true).map(|_| ()),
                "disable" => store.set_enabled(name, false).map(|_| ()),
                _ => store.delete_job(name),
            };
            match result {
                Ok(()) => {
                    success_line(&format!(
                        "'{name}' {}.",
                        match sub.as_str() {
                            "enable" => "diaktifkan",
                            "disable" => "dinonaktifkan",
                            _ => "dihapus",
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
        other => {
            warn_line(&format!(
                "Sub-command '{other}' tidak dikenal. Pakai: list | enable <n> | disable <n> | delete <n>"
            ));
            info_line("Buat job", "'/cron create' dari chat platform");
            ExitCode::FAILURE
        }
    }
}

// ── emora bot ───────────────────────────────────────────────────────────────

pub async fn cmd_bot(ctx: &AppContext, args: &[String]) -> ExitCode {
    let registry = BotRegistry::new(&ctx.root);
    let sub = args
        .first()
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "list".into());
    match sub.as_str() {
        "list" => {
            section_header("BOT ORGANISASI PERUSAHAAN", "Bot mesh EMORA");
            let bots = registry.list_bots();
            if bots.is_empty() {
                warn_line("Belum ada bot terdaftar. Ketik 'emora bot add' untuk membuat bot baru.");
            }
            for bot in &bots {
                println!("  [🤖 {}] {} (ID: {})", bot.name, bot.name, bot.id);
                println!("    Peran: {}", bot.role);
                println!(
                    "    Tools: {}",
                    if bot.tools.is_empty() {
                        "semua tool".into()
                    } else {
                        bot.tools.join(", ")
                    }
                );
            }
            let groups = registry.list_groups();
            if !groups.is_empty() {
                println!("\n  🏢 Departemen / Grup Bot:");
                for group in &groups {
                    println!(
                        "    • {} (Leader: {}) — {} bot",
                        group.name,
                        group.leader_bot_id.as_deref().unwrap_or("-"),
                        group.bot_ids.len()
                    );
                    println!("      {}", group.description);
                }
            }
            section_footer();
            ExitCode::SUCCESS
        }
        "add" | "create" => {
            let Ok(name) = input("Nama Bot (mis. SecurityBot, DesignBot): ", "", false) else {
                return ExitCode::SUCCESS;
            };
            if name.trim().is_empty() {
                error_line("Nama bot tidak boleh kosong.");
                return ExitCode::FAILURE;
            }
            let Ok(role) = input(
                "Peran / Persona (mis. Expert Security Auditor & Penetration Tester): ",
                "",
                false,
            ) else {
                return ExitCode::SUCCESS;
            };
            if role.trim().is_empty() {
                error_line("Peran bot tidak boleh kosong.");
                return ExitCode::FAILURE;
            }
            let colors = vec![
                Choice::new("Cyan #58a6ff", "#58a6ff"),
                Choice::new("Hijau #3fb950", "#3fb950"),
                Choice::new("Ungu #a371f7", "#a371f7"),
                Choice::new("Emas #d29922", "#d29922"),
                Choice::new("Merah #f85149", "#f85149"),
                Choice::new("Custom Hex", "custom"),
            ];
            let color = match select("Pilih warna bot:", &colors) {
                Ok(c) if c == "custom" => {
                    input("Masukkan Kode Hex Warna (mis. #ff5722): ", "#58a6ff", false)
                        .unwrap_or_else(|_| "#58a6ff".into())
                }
                Ok(c) => c,
                Err(_) => "#58a6ff".into(),
            };
            match registry.register_bot(&name, &role, &color, vec![], vec![]) {
                Ok(bot) => {
                    success_line(&format!(
                        "Bot \"{}\" (ID: {}) berhasil dibuat dengan warna {}!",
                        bot.name, bot.id, bot.color
                    ));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e);
                    ExitCode::FAILURE
                }
            }
        }
        "rm" | "remove" | "delete" => {
            let Some(target) = args.get(1) else {
                error_line("Gunakan: emora bot rm <id_bot_atau_nama>");
                return ExitCode::FAILURE;
            };
            match registry.remove_bot(target) {
                Ok(()) => {
                    success_line(&format!("Bot \"{target}\" berhasil dihapus."));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e);
                    ExitCode::FAILURE
                }
            }
        }
        "run" | "delegate" => {
            let (Some(bot_id), true) = (args.get(1), args.len() > 2) else {
                error_line("Gunakan: emora bot run <bot_id> <deskripsi_tugas>");
                return ExitCode::FAILURE;
            };
            let task = args[2..].join(" ");
            let Some(bot) = registry.get_bot(bot_id) else {
                error_line(&format!(
                    "Bot \"{bot_id}\" tidak ditemukan. Cek: emora bot list"
                ));
                return ExitCode::FAILURE;
            };
            section_header(
                &format!("DELEGASI TUGAS KE {}", bot.name.to_uppercase()),
                "Bot mesh",
            );
            println!("  [🤖 {}] Menerima tugas: \"{task}\"", bot.name);
            let env = ctx.env_snapshot(&[]);
            let llm = emora_provider::create_llm(
                &env,
                vec![],
                None,
                &emora_provider::CreateOptions::default(),
            )
            .ok()
            .map(|llm| Arc::new(llm) as Arc<dyn emora_engine::ChatLlm>);
            let out = emora_gateway::bot_mesh_action(
                &registry,
                llm,
                &json!({"action": "delegate_task", "bot_id": bot.id, "task": task}),
            )
            .await;
            println!("{out}");
            section_footer();
            ExitCode::SUCCESS
        }
        _ => {
            warn_line(
                "Sub-command tidak dikenal. Gunakan: list | add | rm <id> | run <bot_id> <tugas>",
            );
            ExitCode::FAILURE
        }
    }
}

// ── emora send ──────────────────────────────────────────────────────────────

pub async fn cmd_send(ctx: &AppContext, args: &[String]) -> ExitCode {
    let mut parsed = emora_gateway::send::parse_send_args(args);
    if !std::io::stdin().is_terminal() {
        let mut buf = String::new();
        if std::io::stdin().read_to_string(&mut buf).is_ok() {
            let trimmed = buf.trim();
            if !trimmed.is_empty() {
                parsed.message = trimmed.to_string();
            }
        }
    }
    if parsed.message.trim().is_empty() {
        eprintln!("✗ Tidak ada pesan. Gunakan: emora send \"pesan\" atau pipe ke stdin");
        eprintln!("  Contoh: emora send --to=telegram \"halo\"");
        return ExitCode::FAILURE;
    }
    match emora_gateway::send::send_one_shot(&ctx.root, &env_get(ctx), &parsed).await {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("✗ Gagal mengirim: {e}");
            ExitCode::FAILURE
        }
    }
}
