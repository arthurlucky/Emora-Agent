//! `emora setup` — setup wizard penuh (setup.js): pilih provider →
//! API key → URL (custom/ollama) → model (live scan) → konfirmasi →
//! tulis config.yml + simpan profile. Logika langkah memakai state
//! machine `emora_tui::wizard` (tui/wizard.js) supaya CLI dan TUI
//! /setup konsisten; IO terminal di sini via select/input stdin.
//!
//! Bagian gateway setup.js (Telegram/WhatsApp/Discord) = Fase 7:
//! dilewati dengan catatan jelas, bukan diam-diam.

use std::process::ExitCode;

use emora_core::model_profiles::{ModelProfiles, ProfileEnv};
use emora_tui::wizard::{model_choices_for, provider_choices, WizardState, WizardStep};

use crate::runtime::{apply_config_pairs, AppContext};
use crate::select::{
    confirm, error_line, input, section_footer, section_header, select, success_line, Choice,
};

pub async fn run_setup(ctx: &AppContext) -> ExitCode {
    section_header("EMORA SETUP", "Setup wizard — provider, API key, model");
    let mut wizard = WizardState::new();

    // 1. Provider
    let choices: Vec<Choice> = provider_choices()
        .into_iter()
        .map(|c| Choice::new(c.label, c.value).hint(c.hint))
        .collect();
    let provider = match select("Pilih provider AI:", &choices) {
        Ok(v) if v != "__back__" => v,
        _ => {
            section_footer();
            return ExitCode::FAILURE;
        }
    };
    wizard.choose_provider(&provider);

    // Langkah berikutnya sesuai sequence wizard.
    while wizard.advance() {
        match wizard.current_step() {
            WizardStep::ApiKey => {
                if let Some(url) = &wizard.key_url {
                    println!("  ℹ Dapatkan API Key di: {url}");
                }
                match input("API Key:", "", true) {
                    Ok(v) => wizard.api_key = v.trim().to_string(),
                    Err(_) => {
                        section_footer();
                        return ExitCode::FAILURE;
                    }
                }
            }
            WizardStep::Url => {
                let default = if provider == "ollama" {
                    "http://127.0.0.1:11434"
                } else {
                    ""
                };
                match input("URL endpoint:", default, false) {
                    Ok(v) => wizard.url = v.trim().to_string(),
                    Err(_) => {
                        section_footer();
                        return ExitCode::FAILURE;
                    }
                }
            }
            WizardStep::Model => {
                let env = ctx.env_snapshot(&[("MODEL_API".to_string(), wizard.api_key.clone())]);
                println!("  Scanning models dari {provider}...");
                let (choices, default_model) =
                    model_choices_for(&env, &provider, &ctx.root.join(".emora")).await;
                let select_choices: Vec<Choice> = choices
                    .into_iter()
                    .map(|c| Choice::new(c.label, c.value))
                    .collect();
                match select("Pilih model:", &select_choices) {
                    Ok(v) if v == "__custom__" => {
                        match input("Nama model:", &default_model, false) {
                            Ok(m) => wizard.model = m.trim().to_string(),
                            Err(_) => {
                                section_footer();
                                return ExitCode::FAILURE;
                            }
                        }
                    }
                    Ok(v) if v == "__back__" => {
                        section_footer();
                        return ExitCode::SUCCESS;
                    }
                    Ok(v) => wizard.model = v,
                    Err(_) => {
                        section_footer();
                        return ExitCode::FAILURE;
                    }
                }
            }
            WizardStep::Confirm => {
                println!("  Ringkasan:");
                println!("    Provider : {provider}");
                if !wizard.api_key.is_empty() {
                    println!("    API Key  : {}", emora_core::redact_key(&wizard.api_key));
                }
                if !wizard.url.is_empty() {
                    println!("    URL      : {}", wizard.url);
                }
                println!("    Model    : {}", wizard.model);
                match confirm("Simpan konfigurasi ini?", true) {
                    Ok(true) => {}
                    _ => {
                        println!("  Setup dibatalkan.");
                        section_footer();
                        return ExitCode::SUCCESS;
                    }
                }
            }
            WizardStep::Provider => unreachable!(),
        }
    }

    let agent_mode_set = ctx.config().get_raw("AGENT_MODE").is_some()
        || std::env::var("AGENT_MODE").is_ok_and(|v| !v.is_empty());
    let pairs = wizard.config_pairs(agent_mode_set);
    if let Err(e) = apply_config_pairs(&ctx.root, &pairs) {
        error_line(&e);
        section_footer();
        return ExitCode::FAILURE;
    }
    // Simpan sebagai profile juga (seperti cmd-model auto-save).
    let store = ModelProfiles::new(&ctx.root);
    let alias = format!("{provider}({})", wizard.model);
    let _ = store.save_profile(
        &alias,
        &ProfileEnv {
            provider: provider.clone(),
            api_key: wizard.api_key.clone(),
            url: wizard.url.clone(),
            model: wizard.model.clone(),
            compat: String::new(),
        },
    );
    success_line(&format!(
        "Konfigurasi tersimpan ke config.yml — {provider} / {} (profile \"{alias}\")",
        wizard.model
    ));
    println!("  ℹ Setup gateway (Telegram/WhatsApp/Discord) belum diport ke Rust (Fase 7), pakai versi Node.js: node bin/emora.js setup");
    println!("  Jalankan `emora` untuk mulai chat, atau `emora doctor` untuk cek kesehatan.");
    section_footer();
    ExitCode::SUCCESS
}

// ── Menu setup lengkap (setup.js runSetup) ──────────────────────────────────

fn stub_section(title: &str, phase: u8, what: &str) {
    section_header(title, what);
    println!(
        "  ℹ Bagian ini belum diport ke Rust (Fase {phase}), pakai versi Node.js: node bin/emora.js setup"
    );
    section_footer();
}

fn setup_advanced(ctx: &AppContext) {
    section_header(
        "ADVANCED BEHAVIOR",
        "Nilai default perilaku agent — bisa diganti kapan saja per-sesi lewat /mode, /stream",
    );
    let mode = select(
        "Mode approval default:",
        &[
            Choice::new(
                "Autonomous — jalankan tool tanpa nanya dulu (direkomendasikan)",
                "autonomous",
            ),
            Choice::new(
                "Safe — minta konfirmasi sebelum tiap tool dijalankan",
                "safe",
            ),
        ],
    )
    .unwrap_or_else(|_| "autonomous".into());
    if mode != "__back__" {
        let _ = apply_config_pairs(ctx.root.as_path(), &[("DEFAULT_MODE".into(), mode)]);
    }
    let agent_mode = select(
        "Gaya respons default:",
        &[
            Choice::new("Chat — natural, gaya obrolan biasa", "chat"),
            Choice::new("Simple — jawaban singkat & langsung ke poin", "simple"),
            Choice::new("Planned — susun rencana dulu sebelum eksekusi", "planned"),
            Choice::new("Deep — analisis mendalam, cocok tugas kompleks", "deep"),
        ],
    )
    .unwrap_or_else(|_| "chat".into());
    if agent_mode != "__back__" {
        let _ = apply_config_pairs(
            ctx.root.as_path(),
            &[("DEFAULT_AGENTMODE".into(), agent_mode)],
        );
    }
    if let Ok(stream) = confirm("Aktifkan efek ketik (streaming) secara default?", false) {
        let _ = apply_config_pairs(
            ctx.root.as_path(),
            &[(
                "DEFAULT_STREAM".into(),
                if stream { "true" } else { "false" }.into(),
            )],
        );
    }
    section_header(
        "CONTEXT WINDOW",
        "Berapa banyak riwayat percakapan yang dikirim ke model tiap turn",
    );
    let ctx_choice = select(
        "Ukuran context window:",
        &[
            Choice::new(
                "Kecil    — 8 pesan   · hemat token, model kecil (0.5–1B)",
                "8",
            ),
            Choice::new("Normal   — 24 pesan  · seimbang (direkomendasikan)", "24"),
            Choice::new("Besar    — 48 pesan  · sesi panjang, konteks luas", "48"),
            Choice::new("Maksimal — 100 pesan · butuh model context besar", "100"),
            Choice::new("Ketik manual...", "__manual__"),
        ],
    )
    .unwrap_or_else(|_| "24".into());
    let ctx_val = if ctx_choice == "__manual__" {
        input("Jumlah pesan (angka):", "24", false).unwrap_or_else(|_| "24".into())
    } else {
        ctx_choice
    };
    if let Ok(n) = ctx_val.trim().parse::<u64>() {
        let _ = apply_config_pairs(
            ctx.root.as_path(),
            &[("MAX_CONTEXT_MESSAGES".into(), n.to_string())],
        );
    }
    let env = ctx.env_snapshot(&[]);
    let cur_budget = env.get("LINK_BUDGET").unwrap_or("200000").to_string();
    if let Ok(budget) = input("Link budget karakter (default 200000):", &cur_budget, false) {
        let n: i64 = budget.trim().parse().unwrap_or(200_000);
        let _ = apply_config_pairs(
            ctx.root.as_path(),
            &[("LINK_BUDGET".into(), n.max(10_000).to_string())],
        );
    }
    section_footer();
}

fn setup_security(ctx: &AppContext) {
    section_header(
        "SECURITY & PRIVACY",
        "Kunci EMORA dengan seedphrase untuk melindungi privasi sesi.",
    );
    let env = ctx.env_snapshot(&[]);
    if env.get("SEED_HASH").is_some() {
        println!("  Status: EMORA saat ini TERKUNCI oleh seedphrase.");
        if confirm("Hapus kunci (unlock) EMORA?", false).unwrap_or(false) {
            let _ = apply_config_pairs(ctx.root.as_path(), &[("SEED_HASH".into(), String::new())]);
            success_line("Kunci dihapus. EMORA tidak terkunci lagi.");
        }
        if crate::security::has_encrypted_backup(ctx)
            && confirm(
                "Ditemukan backup terenkripsi. Pulihkan sesi sekarang?",
                false,
            )
            .unwrap_or(false)
        {
            let sp =
                input("Masukkan seedphrase lama untuk memulihkan: ", "", true).unwrap_or_default();
            if crate::security::restore_memory(ctx, &sp) {
                success_line("Sesi berhasil dipulihkan dari backup terenkripsi.");
            } else {
                error_line("Gagal memulihkan (seedphrase salah / backup rusak).");
            }
        }
    } else if confirm("Setel seedphrase untuk mengunci EMORA?", true).unwrap_or(false) {
        println!("  Masukkan seedphrase. Bebas, bisa 12 kata, PIN, atau password.");
        let seed1 = input("Seedphrase: ", "", true).unwrap_or_default();
        let seed2 = input("Konfirmasi seedphrase: ", "", true).unwrap_or_default();
        if seed1.is_empty() || seed1 != seed2 {
            error_line("Seedphrase kosong / konfirmasi tidak cocok. Kunci tidak disetel.");
        } else {
            let hash = crate::security::sha256_hex(seed1.trim());
            let _ = apply_config_pairs(ctx.root.as_path(), &[("SEED_HASH".into(), hash)]);
            success_line("EMORA terkunci. Seedphrase diminta tiap perintah dijalankan.");
        }
    }
    section_footer();
}

fn setup_toolset(ctx: &AppContext) {
    section_header("TOOLSET MANAGER", "Preset grup tool aktif");
    println!("{}", emora_core::toolset::status_summary(&ctx.root));
    let action = select(
        "Pilih opsi pengaturan toolset:",
        &[
            Choice::new(
                "📦  Pilih Preset Toolset (coding, chat, full, minimal)",
                "preset",
            ),
            Choice::new("←   Kembali ke Menu utama", "back"),
        ],
    )
    .unwrap_or_else(|_| "back".into());
    if action == "preset" {
        let choices: Vec<Choice> = emora_core::tool_manifest::PRESET_GROUPS
            .iter()
            .map(|(name, groups)| {
                Choice::new(format!("{:<12} — grup: {}", name, groups.join(", ")), *name)
            })
            .collect();
        if let Ok(chosen) = select("Pilih Preset Toolset:", &choices) {
            match emora_core::toolset::apply_preset(&ctx.root, &chosen) {
                Ok(_) => success_line(&format!("Preset \"{chosen}\" aktif.")),
                Err(e) => error_line(&e),
            }
        }
    }
    section_footer();
}

fn setup_name(ctx: &AppContext) {
    section_header("IDENTITAS AGENT", "Nama yang dipakai EMORA saat mengobrol");
    let env = ctx.env_snapshot(&[]);
    let cur = env.get("NAME").unwrap_or("Emora").to_string();
    if let Ok(name) = input("Nama agent:", &cur, false) {
        let _ = apply_config_pairs(ctx.root.as_path(), &[("NAME".into(), name)]);
    }
    section_footer();
}

fn setup_tavily(ctx: &AppContext) {
    section_header(
        "TAVILY WEB SEARCH",
        "Aktifkan kemampuan EMORA mencari berita/info di internet",
    );
    let env = ctx.env_snapshot(&[]);
    if env.get("TAVILY_API_KEY").is_some()
        && !confirm("Ingin mengubah API Key Tavily?", false).unwrap_or(false)
    {
        section_footer();
        return;
    }
    if let Ok(key) = input("TAVILY_API_KEY (kosongkan untuk nonaktif): ", "", true) {
        let _ = apply_config_pairs(
            ctx.root.as_path(),
            &[("TAVILY_API_KEY".into(), key.trim().to_string())],
        );
        success_line(if key.trim().is_empty() {
            "Tavily nonaktif."
        } else {
            "Tavily aktif."
        });
    }
    section_footer();
}

fn setup_context_files(ctx: &AppContext) {
    section_header("CONTEXT FILES", "AGENT.md / AGENT_LITE.md / SOUL.md");
    let choice = select(
        "Pilih aksi:",
        &[
            Choice::new("🔄  Pilih Mode Aktif (Auto | Lite | Full)", "switch_mode"),
            Choice::new("📋  Ganti AGENT.md dengan AGENT_LITE.md", "copy_lite"),
            Choice::new("📋  Ganti AGENT_LITE.md dengan AGENT.md", "copy_full"),
            Choice::new("←   Kembali", "back"),
        ],
    )
    .unwrap_or_else(|_| "back".into());
    match choice.as_str() {
        "switch_mode" => {
            let mode = select(
                "Mode AGENT:",
                &[
                    Choice::new("Auto (berdasarkan ukuran model)", "auto"),
                    Choice::new("Lite (AGENT_LITE.md)", "lite"),
                    Choice::new("Full (AGENT.md)", "full"),
                ],
            )
            .unwrap_or_else(|_| "auto".into());
            if mode != "__back__" {
                let _ = apply_config_pairs(ctx.root.as_path(), &[("AGENT_MODE".into(), mode)]);
            }
        }
        "copy_lite" => {
            let _ = std::fs::copy(ctx.root.join("AGENT_LITE.md"), ctx.root.join("AGENT.md"));
            success_line("AGENT.md diganti dengan AGENT_LITE.md.");
        }
        "copy_full" => {
            let _ = std::fs::copy(ctx.root.join("AGENT.md"), ctx.root.join("AGENT_LITE.md"));
            success_line("AGENT_LITE.md diganti dengan AGENT.md.");
        }
        _ => {}
    }
    section_footer();
}

fn setup_webui(ctx: &AppContext) {
    section_header("WEB UI", "Panel kontrol browser (server axum, Fase 8)");
    let env = ctx.env_snapshot(&[]);
    let host = env.get("WEBUI_HOST").unwrap_or("0.0.0.0");
    let port = env.get("WEBUI_PORT").unwrap_or("3000");
    println!("  Jalankan:        emora --web   (atau: emora webui --port {port} --host {host})");
    println!("  Alamat:          http://{host}:{port}");
    println!(
        "  Auth token:      {}",
        if env.get("WEBUI_TOKEN").is_some() {
            "aktif (WEBUI_TOKEN terisi; /api wajib Bearer/?token=)"
        } else {
            "nonaktif (parity JS) — set WEBUI_TOKEN di config.yml untuk mengaktifkan"
        }
    );
    println!("  ⚠ Bind non-loopback tanpa token membuka chat + terminal ke jaringan.");
    section_footer();
}

fn review_config(ctx: &AppContext) {
    section_header("REVIEW KONFIGURASI", "Ringkasan konfigurasi aktif");
    let env = ctx.env_snapshot(&[]);
    let rows: Vec<(&str, String)> = vec![
        ("Nama Agent", env.get("NAME").unwrap_or("Emora").into()),
        (
            "Provider AI",
            env.get("MODEL_PROVIDER").unwrap_or("belum diatur").into(),
        ),
        ("Model", env.get("MODEL_NAME").unwrap_or("—").into()),
        (
            "Web Search (Tavily)",
            if env.get("TAVILY_API_KEY").is_some() {
                "aktif"
            } else {
                "nonaktif"
            }
            .into(),
        ),
        (
            "Web UI",
            if env.get("WEBUI") == Some("true") {
                format!("aktif (port {})", env.get("WEBUI_PORT").unwrap_or("5090"))
            } else {
                "nonaktif".into()
            },
        ),
        (
            "Mode default",
            env.get("DEFAULT_MODE").unwrap_or("autonomous").into(),
        ),
        (
            "Gaya respons default",
            env.get("DEFAULT_AGENTMODE").unwrap_or("chat").into(),
        ),
        (
            "App Lock",
            if env.get("SEED_HASH").is_some() {
                "locked"
            } else {
                "unlocked"
            }
            .into(),
        ),
    ];
    for (label, value) in rows {
        println!("  {:<24}{value}", label);
    }
    section_footer();
}

/// Menu setup lengkap. Dipanggil `run_setup` bila stdin TTY interaktif
/// penuh; jalur non-TTY memakai wizard provider langsung (testable).
pub async fn run_setup_menu(ctx: &AppContext) -> ExitCode {
    loop {
        let env = ctx.env_snapshot(&[]);
        section_header(
            "SETUP MENU",
            &format!(
                "Provider: {}  •  Model: {}",
                env.get("MODEL_PROVIDER").unwrap_or("belum diatur"),
                env.get("MODEL_NAME").unwrap_or("belum diatur")
            ),
        );
        let choice = match select(
            "Apa yang ingin dikonfigurasi?",
            &[
                Choice::new("🤖  AI Provider & Model", "provider"),
                Choice::new("📡  Messaging Gateway", "gateway"),
                Choice::new("🗒️   Obsidian (via MCP)", "obsidian"),
                Choice::new("🔌  MCP Servers", "mcp"),
                Choice::new("🧩  Plugin Manager", "plugins"),
                Choice::new("🧰  Toolset Manager (Aktifkan/Nonaktifkan Tool)", "toolset"),
                Choice::new("⚙️   Advanced Behavior", "advanced"),
                Choice::new("🌐  Web UI", "webui"),
                Choice::new("🔍  Tavily Web Search", "tavily"),
                Choice::new("✏️   Nama & Identitas Agent", "name"),
                Choice::new("🔒  Security & Privacy (App Lock)", "security"),
                Choice::new("🔐  EMORA RECORDS Vault", "records"),
                Choice::new("📄  Context Files (AGENT.md/SOUL.md)", "context"),
                Choice::new("📋  Review Semua Konfigurasi", "review"),
                Choice::new("🚀  Selesai & Keluar", "exit"),
            ],
        ) {
            Ok(v) => v,
            Err(_) => return ExitCode::FAILURE,
        };
        match choice.as_str() {
            "provider" => {
                let _ = run_setup(ctx).await;
            }
            "gateway" => stub_section(
                "MESSAGING GATEWAY",
                7,
                "Telegram/WhatsApp/Discord/Slack/Matrix",
            ),
            "obsidian" => {
                let _ = crate::ext_commands::cmd_obsidian(ctx, &["setup".to_string()]);
            }
            "mcp" => {
                let _ = crate::ext_commands::cmd_mcp(ctx, &["list".to_string()]);
                let _ = crate::ext_commands::cmd_mcp(ctx, &["add".to_string()]);
            }
            "plugins" => {
                let _ = crate::ext_commands::cmd_plugin(ctx, &["list".to_string()]);
            }
            "webui" => setup_webui(ctx),
            "records" => {
                let _ = crate::ext_commands::cmd_records(ctx, &["setup".to_string()]);
            }
            "toolset" => setup_toolset(ctx),
            "advanced" => setup_advanced(ctx),
            "tavily" => setup_tavily(ctx),
            "name" => setup_name(ctx),
            "security" => setup_security(ctx),
            "context" => setup_context_files(ctx),
            "review" => review_config(ctx),
            _ => {
                section_header("SETUP SELESAI", "Konfigurasi berhasil disimpan");
                section_footer();
                return ExitCode::SUCCESS;
            }
        }
    }
}
