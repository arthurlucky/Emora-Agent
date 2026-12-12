//! `emora-rs` — binary utama EMORA (Rust port), padanan `bin/emora.js`.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use emora_cli::args::{is_no_trust_command, parse_args, stub_message, Command};
use emora_cli::help::help_text;
use emora_cli::model_cmd::cmd_model;
use emora_cli::repl::{run_oneshot, run_repl};
use emora_cli::runtime::{
    load_trusted_workspaces, remember_trusted_workspace, trust_decision, AppContext, TrustDecision,
};
use emora_cli::select::{confirm, error_line};
use emora_cli::setup::run_setup_menu;
use emora_cli::{commands, ext_commands, gateway_commands};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn resolve_root(parsed_root: Option<PathBuf>) -> PathBuf {
    if let Some(r) = parsed_root {
        return r;
    }
    if let Ok(r) = std::env::var("EMORA_ROOT") {
        if !r.is_empty() {
            return PathBuf::from(r);
        }
    }
    PathBuf::from(".")
}

/// Trust-folder check bin/emora.js untuk perintah chat: cwd di luar root
/// EMORA harus dipercaya dulu (bounded workspace), kecuali perintah
/// no-trust. Non-TTY tidak bisa tanya: jalan tanpa bounded workspace.
/// Mengembalikan false bila operasi dibatalkan user.
fn trust_gate(argv: &[String], ctx: &AppContext) -> bool {
    if is_no_trust_command(argv) {
        return true;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match trust_decision(&cwd, &ctx.root, &load_trusted_workspaces()) {
        TrustDecision::SameAsRoot => true,
        TrustDecision::Trusted => {
            std::env::set_var("EMORA_BOUNDED_WORKSPACE", &cwd);
            true
        }
        TrustDecision::Ask => {
            if !std::io::stdin().is_terminal() {
                return true;
            }
            println!(
                "\n          ▄████▄\n         ███  ███\n         ████████\n         ██ ▀▀ ██\n          ▀▄  ▄▀\n"
            );
            match confirm(&format!("Trust this folder? ({})", cwd.display()), false) {
                Ok(true) => {
                    std::env::set_var("EMORA_BOUNDED_WORKSPACE", &cwd);
                    remember_trusted_workspace(&cwd);
                    true
                }
                _ => {
                    println!("  Operation cancelled. Emora requires trust to run in this folder.");
                    false
                }
            }
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    // Rust mengabaikan SIGPIPE secara default, sehingga println! panik
    // saat stdout ditutup lebih awal (mis. `emora-rs status | head`).
    // Kembalikan perilaku Unix standar: proses mati diam-diam oleh SIGPIPE.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let env_repl = std::env::var("EMORA_REPL").as_deref() == Ok("1");
    let parsed = match parse_args(&argv, env_repl) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("  ✗ {e}");
            return ExitCode::FAILURE;
        }
    };
    let ctx = AppContext::new(resolve_root(parsed.root));

    // App lock seedphrase (core/security.js authenticate) — JS
    // menjalankannya sebelum routing, setelah --help/--version.
    if !matches!(parsed.command, Command::Version | Command::Help)
        && !emora_cli::security::authenticate(&ctx)
    {
        return ExitCode::FAILURE;
    }

    let needs_trust = matches!(
        parsed.command,
        Command::Tui | Command::Repl | Command::Run(_) | Command::Resume(_)
    );
    if needs_trust && !trust_gate(&argv, &ctx) {
        return ExitCode::SUCCESS; // JS exit 0 saat dibatalkan
    }

    match parsed.command {
        Command::Version => {
            println!("EMORA v{VERSION}");
            ExitCode::SUCCESS
        }
        Command::Help => {
            print!("{}", help_text(VERSION));
            ExitCode::SUCCESS
        }
        Command::Tui => emora_tui::run_tui(&ctx.root, None).await,
        Command::Repl => run_repl(&ctx, None).await,
        Command::Resume(target) => {
            if target.is_empty() {
                error_line("Gunakan: emora -r <id | prefix-id | judul sesi>");
                return ExitCode::FAILURE;
            }
            match commands::resolve_resume(&ctx, &target) {
                Some(id) => {
                    println!("  → Sesi ditemukan: {}", &id[..id.len().min(8)]);
                    emora_tui::run_tui(&ctx.root, Some(id)).await
                }
                None => {
                    error_line(&format!("Sesi tidak ditemukan: \"{target}\""));
                    eprintln!("  Lihat daftar: emora -s list");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Sessions(args) => commands::cmd_sessions(&ctx, &args),
        Command::Setup => run_setup_menu(&ctx).await,
        Command::Model(args) => cmd_model(&ctx, &args).await,
        Command::Run(prompt) => run_oneshot(&ctx, &prompt).await,
        Command::Config(args) => commands::cmd_config(&ctx, &args),
        Command::Toolset(args) => commands::cmd_toolset(&ctx, &args),
        Command::Backends(args) => commands::cmd_backends(&ctx, &args),
        Command::Status => commands::cmd_status(&ctx).await,
        Command::Swarm(args) => commands::cmd_swarm(&ctx, &args).await,
        Command::Doctor => commands::cmd_doctor(&ctx).await,
        Command::Migrate => commands::cmd_migrate(&ctx),
        Command::Skills(args) => ext_commands::cmd_skills(&ctx, &args),
        Command::Plugin(args) => ext_commands::cmd_plugin(&ctx, &args),
        Command::Mcp(args) => ext_commands::cmd_mcp(&ctx, &args),
        Command::Kl(args) => ext_commands::cmd_kl(&ctx, &args),
        Command::Obsidian(args) => ext_commands::cmd_obsidian(&ctx, &args),
        Command::Records(args) => ext_commands::cmd_records(&ctx, &args),
        Command::InstallSkill(args) => ext_commands::cmd_install(&ctx, "skill", &args),
        Command::InstallTool(args) => ext_commands::cmd_install(&ctx, "tool", &args),
        Command::PublishSkill(args) => ext_commands::cmd_publish(&ctx, "skill", &args),
        Command::PublishTool(args) => ext_commands::cmd_publish(&ctx, "tool", &args),
        Command::Community(args) => ext_commands::cmd_community(&ctx, &args),
        Command::Gateway(args) => gateway_commands::cmd_gateway(&ctx, &args).await,
        Command::Bot(args) => gateway_commands::cmd_bot(&ctx, &args).await,
        Command::Send(args) => gateway_commands::cmd_send(&ctx, &args).await,
        Command::Stub(stub) => {
            eprintln!("{}", stub_message(stub));
            ExitCode::FAILURE
        }
        Command::Unknown(cmd) => {
            eprintln!("  ✗ Subcommand tidak dikenal: \"{cmd}\"");
            eprintln!("  Jalankan emora --help untuk melihat semua perintah yang tersedia.");
            ExitCode::FAILURE
        }
    }
}
