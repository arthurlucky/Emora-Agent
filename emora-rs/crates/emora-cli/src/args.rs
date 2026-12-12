//! Dispatch subcommand padanan `bin/emora.js` — parsing murni, terpisah
//! dari eksekusi supaya bisa di-test.
//!
//! Perilaku global JS yang dipertahankan:
//! - `--version`/`-v`/`--v` dan `--help`/`-h` dicek di mana pun di argv.
//! - Tanpa subcommand → TUI (`emora repl` / `EMORA_REPL=1` → REPL).
//! - Subcommand tak dikenal → error + exit 1.
//!
//! Tambahan Rust: `--root DIR` (dari Fase 0) untuk folder EMORA selain
//! cwd/`$EMORA_ROOT`, dan `emora swarm mesh <tugas>` (swarm mesh engine
//! Fase 4; di JS hanya ada sebagai slash `/swarm` di TUI).

use std::path::PathBuf;

/// Perintah yang backend-nya belum diport: stub jujur per fase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stub {
    pub command: &'static str,
    pub phase: u8,
    pub what: &'static str,
}

pub const STUBS: &[Stub] = &[
    Stub {
        command: "gateway",
        phase: 7,
        what: "gateway messaging (Telegram/WhatsApp/Discord/Slack/Matrix + cron)",
    },
    Stub {
        command: "bot",
        phase: 7,
        what: "kelola fitur bot gateway",
    },
    Stub {
        command: "send",
        phase: 7,
        what: "kirim pesan one-shot ke platform gateway",
    },
    Stub {
        command: "--web",
        phase: 8,
        what: "Web UI (server axum + dashboard browser)",
    },
    Stub {
        command: "webui",
        phase: 8,
        what: "Web UI (server axum + dashboard browser)",
    },
    Stub {
        command: "skills",
        phase: 6,
        what: "skill manager (skill registry)",
    },
    Stub {
        command: "skill",
        phase: 6,
        what: "skill manager (skill registry)",
    },
    Stub {
        command: "plugin",
        phase: 6,
        what: "plugin manager + hooks",
    },
    Stub {
        command: "plugins",
        phase: 6,
        what: "plugin manager + hooks",
    },
    Stub {
        command: "mcp",
        phase: 6,
        what: "MCP server manager",
    },
    Stub {
        command: "kl",
        phase: 6,
        what: "knowledge library",
    },
    Stub {
        command: "obsidian",
        phase: 6,
        what: "integrasi vault Obsidian (knowledge library)",
    },
    Stub {
        command: "install:skill",
        phase: 6,
        what: "install skill dari komunitas",
    },
    Stub {
        command: "install:tool",
        phase: 6,
        what: "install tool dari komunitas",
    },
    Stub {
        command: "publish:skill",
        phase: 6,
        what: "publish skill ke komunitas",
    },
    Stub {
        command: "publish:tool",
        phase: 6,
        what: "publish tool ke komunitas",
    },
    Stub {
        command: "community",
        phase: 6,
        what: "fitur komunitas",
    },
    Stub {
        command: "records",
        phase: 6,
        what: "vault kepribadian terenkripsi (recordsManager)",
    },
];

pub fn stub_for(command: &str) -> Option<&'static Stub> {
    STUBS.iter().find(|s| s.command == command)
}

pub fn stub_message(stub: &Stub) -> String {
    format!(
        "  ✗ 'emora {}' ({}) belum diport ke Rust (Fase {}), pakai versi Node.js: node bin/emora.js {}",
        stub.command, stub.what, stub.phase, stub.command
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Version,
    Help,
    Tui,
    Repl,
    Sessions(Vec<String>),
    Resume(String),
    Setup,
    Model(Vec<String>),
    Run(String),
    Config(Vec<String>),
    Toolset(Vec<String>),
    Backends(Vec<String>),
    Status,
    Swarm(Vec<String>),
    Doctor,
    Migrate,
    Stub(&'static Stub),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedArgs {
    pub root: Option<PathBuf>,
    pub command: Command,
}

/// `getArgValue(args, flag)` JS: `--flag=value` atau `--flag value`.
pub fn get_arg_value(args: &[String], flag: &str) -> Option<String> {
    for (i, arg) in args.iter().enumerate() {
        if let Some(v) = arg.strip_prefix(&format!("{flag}=")) {
            return Some(v.to_string());
        }
        if arg == flag {
            if let Some(v) = args.get(i + 1) {
                return Some(v.clone());
            }
        }
    }
    None
}

pub fn parse_args(argv: &[String], env_repl: bool) -> Result<ParsedArgs, String> {
    // --root diekstrak dulu (tambahan Rust), sisanya seperti JS.
    let mut root = None;
    let mut args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--root" {
            match argv.get(i + 1) {
                Some(dir) => {
                    root = Some(PathBuf::from(dir));
                    i += 2;
                }
                None => return Err("--root butuh argumen folder".to_string()),
            }
        } else if let Some(dir) = argv[i].strip_prefix("--root=") {
            root = Some(PathBuf::from(dir));
            i += 1;
        } else {
            args.push(argv[i].clone());
            i += 1;
        }
    }

    if args
        .iter()
        .any(|a| matches!(a.as_str(), "--version" | "-v" | "--v"))
    {
        return Ok(ParsedArgs {
            root,
            command: Command::Version,
        });
    }
    if args.iter().any(|a| matches!(a.as_str(), "--help" | "-h")) {
        return Ok(ParsedArgs {
            root,
            command: Command::Help,
        });
    }

    let sub = args.first().map(String::as_str);
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let command = match sub {
        None | Some("tui") | Some("--debug") => {
            if env_repl {
                Command::Repl
            } else {
                Command::Tui
            }
        }
        Some("repl") => Command::Repl,
        Some("-s") | Some("--sessions") => Command::Sessions(rest),
        Some("-r") | Some("--resume") => Command::Resume(rest.join(" ").trim().to_string()),
        Some("setup") => Command::Setup,
        Some("model") => Command::Model(rest),
        Some("run") => Command::Run(rest.join(" ").trim().to_string()),
        Some("config") => Command::Config(rest),
        Some("toolset") => Command::Toolset(rest),
        Some("backends") => Command::Backends(rest),
        Some("status") => Command::Status,
        Some("swarm") | Some("container") => Command::Swarm(rest),
        Some("doctor") => Command::Doctor,
        Some("migrate") => Command::Migrate,
        Some(other) => match stub_for(other) {
            Some(stub) => Command::Stub(stub),
            None => Command::Unknown(other.to_string()),
        },
    };
    Ok(ParsedArgs { root, command })
}

/// Perintah yang di JS bebas dari trust-folder check.
pub fn is_no_trust_command(argv: &[String]) -> bool {
    const NO_TRUST: &[&str] = &[
        "setup",
        "model",
        "plugin",
        "gateway",
        "update",
        "tokens",
        "help",
        "version",
        "-s",
        "--sessions",
        "obsidian",
        "doctor",
    ];
    match argv.first().map(String::as_str) {
        Some(cmd) => NO_TRUST.contains(&cmd),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn dispatch_table() {
        let p = |a: &[&str]| parse_args(&argv(a), false).unwrap().command;
        assert_eq!(p(&[]), Command::Tui);
        assert_eq!(p(&["tui"]), Command::Tui);
        assert_eq!(p(&["repl"]), Command::Repl);
        assert_eq!(parse_args(&argv(&[]), true).unwrap().command, Command::Repl);
        assert_eq!(p(&["--version"]), Command::Version);
        assert_eq!(p(&["status", "-v"]), Command::Version); // JS: di mana pun
        assert_eq!(p(&["--help"]), Command::Help);
        assert_eq!(p(&["-h"]), Command::Help);
        assert_eq!(p(&["status"]), Command::Status);
        assert_eq!(p(&["doctor"]), Command::Doctor);
        assert_eq!(p(&["migrate"]), Command::Migrate);
        assert_eq!(p(&["setup"]), Command::Setup);
        assert_eq!(
            p(&["run", "halo", "dunia"]),
            Command::Run("halo dunia".into())
        );
        assert_eq!(p(&["-r", "abc"]), Command::Resume("abc".into()));
        assert_eq!(p(&["-s", "list"]), Command::Sessions(vec!["list".into()]));
        assert_eq!(
            p(&["model", "set", "groq"]),
            Command::Model(vec!["set".into(), "groq".into()])
        );
        assert_eq!(p(&["ngawur"]), Command::Unknown("ngawur".into()));
    }

    #[test]
    fn stubs_have_phases() {
        let p = |a: &[&str]| parse_args(&argv(a), false).unwrap().command;
        match p(&["gateway", "run"]) {
            Command::Stub(s) => assert_eq!(s.phase, 7),
            other => panic!("{other:?}"),
        }
        match p(&["--web"]) {
            Command::Stub(s) => assert_eq!(s.phase, 8),
            other => panic!("{other:?}"),
        }
        match p(&["kl", "list"]) {
            Command::Stub(s) => assert_eq!(s.phase, 6),
            other => panic!("{other:?}"),
        }
        let msg = stub_message(stub_for("send").unwrap());
        assert!(msg.contains("belum diport ke Rust (Fase 7)"));
        assert!(msg.contains("pakai versi Node.js"));
    }

    #[test]
    fn root_extraction_and_arg_value() {
        let parsed = parse_args(&argv(&["status", "--root", "/tmp/x"]), false).unwrap();
        assert_eq!(parsed.root, Some(PathBuf::from("/tmp/x")));
        assert_eq!(parsed.command, Command::Status);
        let parsed = parse_args(&argv(&["--root=/tmp/y", "doctor"]), false).unwrap();
        assert_eq!(parsed.root, Some(PathBuf::from("/tmp/y")));
        assert!(parse_args(&argv(&["--root"]), false).is_err());
        assert_eq!(
            get_arg_value(&argv(&["--to=telegram", "halo"]), "--to").as_deref(),
            Some("telegram")
        );
        assert_eq!(
            get_arg_value(&argv(&["--to", "discord"]), "--to").as_deref(),
            Some("discord")
        );
        assert_eq!(get_arg_value(&argv(&["halo"]), "--to"), None);
    }
}
