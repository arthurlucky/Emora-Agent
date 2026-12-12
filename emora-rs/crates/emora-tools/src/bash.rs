//! Port of `tools/bash.js` — real shell execution with risk tiers.
//!
//! HIGH hard-blocked, MEDIUM refused unless `confirm_risky: true`,
//! LOW runs. SSH backends from `.emora/backends.json` supported.
//! `sendFile` interception routes through the gateway `file_sender`
//! callback in ToolContext (Fase 7); without a gateway it reports that.
//!
//! This is an application-level filter, NOT a sandbox (same as JS).

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Value};

use emora_core::risk::{classify_risk, RiskLevel};

use crate::{arg_bool, arg_str, arg_u64, BashJob, Tool, ToolContext};

const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const MAX_OUTPUT: usize = 8000;

fn truncate(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > MAX_OUTPUT {
        let head: String = chars[..MAX_OUTPUT].iter().collect();
        format!("{head}\n…(dipotong)")
    } else {
        s.to_string()
    }
}

struct RunResult {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
    error: Option<String>,
}

fn run_shell(ctx: &ToolContext, command: &str, work_dir: &PathBuf, timeout_ms: u64) -> RunResult {
    let (shell, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd.exe", vec!["/c", command])
    } else {
        ("bash", vec!["-c", command])
    };
    let mut child = match Command::new(shell)
        .args(&args)
        .current_dir(work_dir)
        .env("FORCE_COLOR", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return RunResult {
                stdout: String::new(),
                stderr: String::new(),
                code: -1,
                timed_out: false,
                error: Some(e.to_string()),
            }
        }
    };

    let job_id = format!(
        "{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    if let Ok(mut jobs) = ctx.bash_jobs.lock() {
        jobs.insert(
            job_id.clone(),
            BashJob {
                command: command.to_string(),
                pid: Some(child.id()),
                start_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
            },
        );
    }

    // Drain pipes on threads so a chatty command cannot deadlock on a
    // full pipe buffer; cap retained output like the JS (2× MAX_OUTPUT).
    fn drain<R: Read + Send + 'static>(mut pipe: R) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < MAX_OUTPUT * 2 {
                            buf.extend_from_slice(&chunk[..n]);
                        }
                    }
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    }
    let out_thread = child.stdout.take().map(drain);
    let err_thread = child.stderr.take().map(drain);

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break -1;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                if let Ok(mut jobs) = ctx.bash_jobs.lock() {
                    jobs.remove(&job_id);
                }
                return RunResult {
                    stdout: String::new(),
                    stderr: String::new(),
                    code: -1,
                    timed_out: false,
                    error: Some(e.to_string()),
                };
            }
        }
    };
    if let Ok(mut jobs) = ctx.bash_jobs.lock() {
        jobs.remove(&job_id);
    }
    RunResult {
        stdout: out_thread.and_then(|t| t.join().ok()).unwrap_or_default(),
        stderr: err_thread.and_then(|t| t.join().ok()).unwrap_or_default(),
        code,
        timed_out,
        error: None,
    }
}

pub struct Bash;

impl Tool for Bash {
    fn name(&self) -> &str {
        "bash"
    }
    fn description(&self) -> &str {
        "Jalankan perintah terminal/bash/shell nyata. Perintah diklasifikasikan 3 tingkat risiko: LOW (jalan normal), MEDIUM (ditolak default, perlu confirm_risky:true setelah konfirmasi user — mis. rm -rf direktori sistem, curl|bash, eval), HIGH (diblokir permanen, tidak bisa di-override — fork bomb, mkfs, wipe root/home, shutdown). BISA JUGA untuk kirim file ke user via Telegram ATAU WhatsApp (otomatis sesuai gateway aktif) menggunakan perintah khusus: sendFile --pathfile=\"...\" --text=\"...\""
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "session_id": {"type": "string", "description": "WAJIB DIISI dengan Session ID (dari [INFO SYSTEM]) HANYA JIKA menggunakan perintah sendFile!"},
                "cwd": {"type": "string", "description": "Working directory. Kosongkan untuk mengeksekusi di root project (Emora-Agent)."},
                "timeout": {"type": "integer", "minimum": 1000, "maximum": MAX_TIMEOUT_MS},
                "create_cwd": {"type": "boolean", "default": true},
                "backend": {"type": "string", "description": "Backend eksekusi: 'local' (default) atau nama backend SSH dari .emora/backends.json (mis. 'myvps')."},
                "confirm_risky": {"type": "boolean", "default": false, "description": "Wajib true untuk menjalankan perintah yang terdeteksi MEDIUM RISK (mis. rm -rf pada direktori sistem, curl|bash, eval, dll). Tanya konfirmasi user dulu sebelum mengirim ulang dengan flag ini."}
            },
            "required": ["command"]
        })
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        let command = arg_str(args, "command").unwrap_or("");
        let session_id = arg_str(args, "session_id");
        let cwd = arg_str(args, "cwd");
        let timeout = arg_u64(args, "timeout")
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1000, MAX_TIMEOUT_MS);
        let backend = arg_str(args, "backend").unwrap_or("local");
        let confirm_risky = arg_bool(args, "confirm_risky", false);

        // [INTERCEPTOR] sendFile (Telegram/WhatsApp) — dikirim via
        // callback gateway di ToolContext (Fase 7).
        if command.trim_start().starts_with("sendFile") {
            let Some(session_id) = session_id else {
                return "❌ Gagal: parameter session_id WAJIB diisi untuk sendFile.".to_string();
            };
            let path_re = Regex::new(r#"--pathfile=(?:"([^"]+)"|'([^']+)'|(\S+))"#).unwrap();
            let Some(caps) = path_re.captures(command) else {
                return "❌ Format salah. Gunakan: sendFile --pathfile=\"./namafile.txt\" --text=\"Caption\"".to_string();
            };
            let raw_path = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str())
                .unwrap_or("");
            let text_re = Regex::new(r#"--text=(?:"([^"]*)"|'([^']*)'|(\S+))"#).unwrap();
            let caption = text_re.captures(command).and_then(|c| {
                c.get(1)
                    .or_else(|| c.get(2))
                    .or_else(|| c.get(3))
                    .map(|m| m.as_str().to_string())
            });
            return match ctx.resolve_workspace_path(raw_path) {
                Ok(p) if p.exists() => match &ctx.file_sender {
                    Some(send) => send(session_id, &p, caption.as_deref()),
                    None => "❌ Gateway tidak aktif. File tidak bisa dikirim. Jalankan 'emora gateway start' terlebih dahulu.".to_string(),
                },
                _ => format!("❌ File tidak ditemukan: '{raw_path}'"),
            };
        }

        let risk = classify_risk(command);
        if risk.level == RiskLevel::High {
            return format!(
                "🚫 Perintah diblokir permanen (risiko TINGGI: {}): \"{command}\"",
                risk.reason.unwrap_or("")
            );
        }
        if risk.level == RiskLevel::Medium && !confirm_risky {
            return format!(
                "⚠️ Perintah ini terdeteksi berisiko ({}) dan TIDAK dijalankan.\nCommand: \"{command}\"\n\nKalau ini memang disengaja dan sudah dikonfirmasi user, panggil ulang tool bash dengan confirm_risky:true.",
                risk.reason.unwrap_or("")
            );
        }

        let base_dir = ctx.root.clone();
        let mut prefix_cmd = command.to_string();
        let mut work_dir = match cwd {
            None => base_dir.clone(),
            Some(c) if PathBuf::from(c).is_absolute() => PathBuf::from(c),
            Some(c) => base_dir.join(c),
        };
        if backend != "local" {
            let backends: Value = std::fs::read_to_string(ctx.root.join(".emora/backends.json"))
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or(Value::Null);
            let be = &backends[backend];
            if be.is_null() {
                return format!(
                    "❌ Backend SSH \"{backend}\" tidak ditemukan di .emora/backends.json. Format: {{ \"{backend}\": {{ \"host\": \"...\", \"user\": \"...\", \"port\": 22 }} }}"
                );
            }
            let port = be["port"].as_u64().unwrap_or(22);
            let target = format!(
                "{}@{}",
                be["user"].as_str().unwrap_or(""),
                be["host"].as_str().unwrap_or("")
            );
            let remote_cmd = match cwd {
                Some(c) => format!("cd '{c}' && {command}"),
                None => command.to_string(),
            };
            prefix_cmd = format!(
                "ssh -o StrictHostKeyChecking=accept-new -p {port} {target} {}",
                serde_json::to_string(&remote_cmd).unwrap()
            );
            work_dir = base_dir.clone();
        }

        let mut lines = vec![format!("💻 $ {command}"), format!("🖥️ Backend: {backend}")];
        if backend == "local" {
            let rel = work_dir
                .strip_prefix(&base_dir)
                .map(|p| {
                    if p.as_os_str().is_empty() {
                        ".".to_string()
                    } else {
                        p.display().to_string()
                    }
                })
                .unwrap_or_else(|_| work_dir.display().to_string());
            lines.push(format!("📁 CWD: {rel}"));
        }
        lines.push(String::new());

        let result = run_shell(ctx, &prefix_cmd, &work_dir, timeout);
        let stdout = result.stdout.trim();
        let stderr = result.stderr.trim();
        if !stdout.is_empty() {
            lines.push("📤 Output:".to_string());
            lines.push(truncate(stdout));
        }
        if !stderr.is_empty() {
            lines.push(if stdout.is_empty() {
                "⚠️ Stderr:".to_string()
            } else {
                "\n⚠️ Stderr:".to_string()
            });
            lines.push(truncate(stderr));
        }
        if result.timed_out {
            lines.push(format!("⏱️ Timeout setelah {} detik.", timeout / 1000));
            return lines.join("\n");
        }
        if let Some(err) = result.error {
            lines.push(format!("❌ Error: {err}"));
            return lines.join("\n");
        }
        lines.push(format!(
            "\n{} Exit code: {}",
            if result.code == 0 { "✅" } else { "⚠️" },
            result.code
        ));
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_ctx() -> (ToolContext, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-bash-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        (ToolContext::with_dirs(&dir, &dir), dir)
    }

    #[test]
    fn low_command_runs() {
        let (ctx, dir) = temp_ctx();
        let out = Bash.execute(&ctx, &json!({"command": "echo halo-emora"}));
        assert!(out.contains("halo-emora"), "{out}");
        assert!(out.contains("Exit code: 0"), "{out}");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn high_blocked_medium_needs_confirm() {
        let (ctx, dir) = temp_ctx();
        let high = Bash.execute(&ctx, &json!({"command": "rm -rf /"}));
        assert!(high.contains("diblokir permanen"), "{high}");
        let medium = Bash.execute(&ctx, &json!({"command": "eval 'echo x'"}));
        assert!(medium.contains("TIDAK dijalankan"), "{medium}");
        assert!(medium.contains("confirm_risky:true"), "{medium}");
        let confirmed = Bash.execute(
            &ctx,
            &json!({"command": "eval 'echo x'", "confirm_risky": true}),
        );
        assert!(confirmed.contains("Exit code: 0"), "{confirmed}");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn timeout_and_exit_code() {
        let (ctx, dir) = temp_ctx();
        let out = Bash.execute(&ctx, &json!({"command": "sleep 5", "timeout": 1000}));
        assert!(out.contains("Timeout setelah 1 detik"), "{out}");
        let fail = Bash.execute(&ctx, &json!({"command": "exit 3"}));
        assert!(fail.contains("Exit code: 3"), "{fail}");
        fs::remove_dir_all(dir).ok();
    }
}
