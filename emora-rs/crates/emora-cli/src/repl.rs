//! Port `cli/repl.js` — REPL ringan prompt `> `, multiline backslash,
//! slash /help /new /mode /sessions /exit. Jawaban tidak di-stream
//! (tunggu selesai), sama seperti JS default (EMORA_STREAM=1 di JS
//! melewati tool loop; di sini tidak diport — ask() penuh selalu).
//!
//! Ini jalur pertama Emora Rust chat beneran: engine Fase 4 +
//! provider Fase 3 + tools Fase 2.

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::time::Instant;

use emora_engine::{get_mode, random_uuid, set_mode, AskOptions, Mode, SessionStore};

use crate::runtime::{print_event, stdin_approval, AppContext};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplAction {
    Empty,
    Exit,
    Help,
    New,
    Mode(Option<String>),
    Sessions,
    Chat(String),
}

/// Klasifikasi satu input REPL (murni, untuk test).
pub fn classify_repl_input(input: &str) -> ReplAction {
    let t = input.trim();
    if t.is_empty() {
        return ReplAction::Empty;
    }
    match t {
        "/exit" | "/quit" => ReplAction::Exit,
        "/help" => ReplAction::Help,
        "/new" => ReplAction::New,
        "/sessions" => ReplAction::Sessions,
        _ if t == "/mode" || t.starts_with("/mode ") => {
            ReplAction::Mode(t.split_whitespace().nth(1).map(str::to_string))
        }
        _ => ReplAction::Chat(t.to_string()),
    }
}

pub const REPL_HELP: &str = "
  /help            daftar perintah
  /new             sesi baru
  /mode <m>        autonomous | safe | plan
  /sessions        lihat sesi tersimpan
  /exit            keluar";

pub async fn run_repl(ctx: &AppContext, resume_session: Option<String>) -> ExitCode {
    let env = ctx.env_snapshot(&[]);
    let mut session_id = resume_session.unwrap_or_else(random_uuid);
    let engine = match ctx.build_engine(&env, &session_id) {
        Ok(e) => e,
        Err(msg) => {
            eprintln!("\n  ✗ Gagal menyiapkan provider AI: {msg}");
            eprintln!("  Jalankan emora setup buat konfigurasi provider dulu.\n");
            return ExitCode::FAILURE;
        }
    };
    let (provider, model) = ctx.provider_model(&env);
    let mut mode = get_mode(&ctx.root);
    println!("\n EMORA · {provider}/{model} · sesi {}", &session_id[..8]);
    println!(" /help perintah · \\ di akhir baris = lanjut · Ctrl+D keluar\n");

    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut pending = String::new();
    loop {
        print!("{}", if pending.is_empty() { "> " } else { "… " });
        let _ = std::io::stdout().flush();
        let Some(line) = lines.next() else {
            break; // EOF / Ctrl+D
        };
        let Ok(line) = line else { break };
        if let Some(stripped) = line.strip_suffix('\\') {
            pending.push_str(stripped);
            pending.push('\n');
            continue;
        }
        let input = format!("{pending}{line}");
        pending.clear();
        match classify_repl_input(&input) {
            ReplAction::Empty => continue,
            ReplAction::Exit => break,
            ReplAction::Help => println!("{REPL_HELP}"),
            ReplAction::New => {
                session_id = random_uuid();
                println!("  → sesi baru: {}", &session_id[..8]);
            }
            ReplAction::Mode(arg) => match arg.as_deref() {
                Some(m @ ("autonomous" | "safe" | "plan")) => match set_mode(&ctx.root, m) {
                    Ok(parsed) => {
                        mode = parsed;
                        println!("  ✓ mode: {m}");
                    }
                    Err(e) => eprintln!("  ✗ {e}"),
                },
                _ => println!(
                    "  mode: autonomous | safe | plan (aktif: {})",
                    mode.as_str()
                ),
            },
            ReplAction::Sessions => {
                let store = SessionStore::new(ctx.memory_dir(&env));
                let all = store.list_sessions();
                if all.is_empty() {
                    println!("  (kosong)");
                } else {
                    for s in all.iter().take(10) {
                        println!(
                            "  {}  {}",
                            &s.id[..s.id.len().min(8)],
                            if s.name.is_empty() {
                                "(tanpa judul)"
                            } else {
                                &s.name
                            }
                        );
                    }
                }
            }
            ReplAction::Chat(text) => {
                let t0 = Instant::now();
                let mut on_event = print_event;
                let mut on_approval = stdin_approval;
                let opts = AskOptions {
                    on_event: Some(&mut on_event),
                    on_approval: Some(&mut on_approval),
                    mode,
                    ..Default::default()
                };
                match engine.ask(&session_id, &text, opts).await {
                    Ok(answer) => {
                        println!("\n{answer}\n");
                        println!("  ✓ {:.1}s\n", t0.elapsed().as_secs_f64());
                    }
                    Err(e) if e.aborted => println!("  (dibatalkan)"),
                    Err(e) => {
                        eprintln!("  ✗ {}", e.message.lines().next().unwrap_or(""))
                    }
                }
            }
        }
    }
    println!("\n  sampai jumpa.");
    ExitCode::SUCCESS
}

/// `emora run "<prompt>"` — one-shot tanpa TUI/REPL.
pub async fn run_oneshot(ctx: &AppContext, prompt: &str) -> ExitCode {
    if prompt.trim().is_empty() {
        eprintln!("  ✗ Prompt wajib. Contoh: emora run \"jelaskan struktur folder ini\"");
        return ExitCode::FAILURE;
    }
    let env = ctx.env_snapshot(&[]);
    let session_id = format!("cli-{}", emora_engine::session::now_ms());
    let engine = match ctx.build_engine(&env, &session_id) {
        Ok(e) => e,
        Err(msg) => {
            eprintln!("  ✗ Gagal menyiapkan provider AI: {msg}");
            return ExitCode::FAILURE;
        }
    };
    let mut on_event = print_event;
    let mut on_approval = stdin_approval;
    let opts = AskOptions {
        on_event: Some(&mut on_event),
        on_approval: Some(&mut on_approval),
        mode: Mode::Autonomous,
        ..Default::default()
    };
    match engine.ask(&session_id, prompt, opts).await {
        Ok(answer) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("  ✗ {}", e.message);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_inputs() {
        assert_eq!(classify_repl_input("  "), ReplAction::Empty);
        assert_eq!(classify_repl_input("/exit"), ReplAction::Exit);
        assert_eq!(classify_repl_input("/quit"), ReplAction::Exit);
        assert_eq!(classify_repl_input("/help"), ReplAction::Help);
        assert_eq!(classify_repl_input("/new"), ReplAction::New);
        assert_eq!(classify_repl_input("/sessions"), ReplAction::Sessions);
        assert_eq!(
            classify_repl_input("/mode safe"),
            ReplAction::Mode(Some("safe".into()))
        );
        assert_eq!(classify_repl_input("/mode"), ReplAction::Mode(None));
        assert_eq!(
            classify_repl_input("halo apa kabar"),
            ReplAction::Chat("halo apa kabar".into())
        );
        // slash skill diteruskan ke ask() seperti JS
        assert_eq!(
            classify_repl_input("/namaskill arg"),
            ReplAction::Chat("/namaskill arg".into())
        );
    }
}
