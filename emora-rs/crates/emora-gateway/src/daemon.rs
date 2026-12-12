//! Daemon PID/lock — port `gateway/daemon.js` + `gateway/service/*`.
//! Path default di root EMORA (JS relatif cwd): `.gateway.pid`,
//! `.tui-gateway.lock`; override env `EMORA_PID_FILE`/`EMORA_TUI_LOCK_FILE`.
//! Service menjalankan binary Rust ini sendiri (`gateway run`) — unit
//! lama dari JS menunjuk `node bin/emora.js`, install ulang menimpanya.

use std::path::{Path, PathBuf};

pub fn pid_file(root: &Path) -> PathBuf {
    env_path("EMORA_PID_FILE").unwrap_or_else(|| root.join(".gateway.pid"))
}

pub fn tui_lock_file(root: &Path) -> PathBuf {
    env_path("EMORA_TUI_LOCK_FILE").unwrap_or_else(|| root.join(".tui-gateway.lock"))
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var(key)
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

pub fn process_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    unsafe {
        // kill(pid, 0): 0 = hidup; EPERM = hidup tapi bukan milik kita.
        if libc_kill(pid, 0) == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(1) // EPERM
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(unix)]
unsafe fn libc_kill(pid: i32, sig: i32) -> i32 {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    kill(pid, sig)
}

pub fn write_pid(root: &Path) {
    let _ = std::fs::write(pid_file(root), std::process::id().to_string());
}

pub fn read_pid(root: &Path) -> Option<i32> {
    std::fs::read_to_string(pid_file(root))
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
}

pub fn remove_pid(root: &Path) {
    let _ = std::fs::remove_file(pid_file(root));
}

pub fn is_running(root: &Path) -> bool {
    match read_pid(root) {
        Some(pid) if process_alive(pid) => true,
        Some(_) => {
            remove_pid(root);
            false
        }
        None => false,
    }
}

pub fn daemon_status(root: &Path) -> (bool, Option<i32>) {
    if is_running(root) {
        (true, read_pid(root))
    } else {
        (false, None)
    }
}

/// SIGTERM ke daemon; return pid.
pub fn stop_daemon(root: &Path) -> Result<i32, String> {
    let pid = match read_pid(root) {
        Some(pid) if process_alive(pid) => pid,
        _ => {
            remove_pid(root);
            return Err("Tidak ada gateway daemon yang sedang berjalan.".into());
        }
    };
    #[cfg(unix)]
    unsafe {
        if libc_kill(pid, 15) != 0 {
            return Err(format!(
                "Gagal menghentikan daemon (PID {pid}): {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    remove_pid(root);
    Ok(pid)
}

/// Lock supaya TUI & daemon tidak dobel-poll gateway yang sama.
pub fn try_acquire_tui_lock(root: &Path) -> bool {
    if is_running(root) {
        return false;
    }
    let lock = tui_lock_file(root);
    if let Ok(raw) = std::fs::read_to_string(&lock) {
        if let Ok(pid) = raw.trim().parse::<i32>() {
            if pid != std::process::id() as i32 && process_alive(pid) {
                return false;
            }
        }
    }
    std::fs::write(&lock, std::process::id().to_string()).is_ok()
}

pub fn release_tui_lock(root: &Path) {
    let lock = tui_lock_file(root);
    if let Ok(raw) = std::fs::read_to_string(&lock) {
        if raw.trim() == std::process::id().to_string() {
            let _ = std::fs::remove_file(&lock);
        }
    }
}

// ── Service (systemd user / launchd / schtasks) ─────────────────────────────

pub struct ServiceResult {
    pub ok: bool,
    pub path: Option<String>,
    pub note: Option<String>,
}

pub struct ServiceStatus {
    pub installed: bool,
    pub active: bool,
    pub raw: String,
}

/// Perintah daemon: binary ini + `gateway run`, cwd root.
fn daemon_command(root: &Path) -> (String, Vec<String>, PathBuf) {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "emora-rs".into());
    (
        exe,
        vec!["gateway".into(), "run".into()],
        root.to_path_buf(),
    )
}

fn run_cmd(program: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    pub fn unit_path() -> PathBuf {
        home().join(".config/systemd/user/emora-gateway.service")
    }

    pub fn install(root: &Path) -> Result<ServiceResult, String> {
        let (command, args, cwd) = daemon_command(root);
        let exec = std::iter::once(command)
            .chain(args.iter().map(|a| format!("\"{a}\"")))
            .collect::<Vec<_>>()
            .join(" ");
        let unit = format!(
            "[Unit]\nDescription=EMORA Gateway (Telegram/WhatsApp/Discord bridge)\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=simple\nWorkingDirectory={}\nExecStart={exec}\nRestart=on-failure\nRestartSec=5\nEnvironment=NODE_ENV=production\n\n[Install]\nWantedBy=default.target\n",
            cwd.display()
        );
        let path = unit_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, unit).map_err(|e| e.to_string())?;
        run_cmd("systemctl", &["--user", "daemon-reload"])?;
        run_cmd("systemctl", &["--user", "enable", "emora-gateway"])?;
        run_cmd("systemctl", &["--user", "start", "emora-gateway"])?;
        Ok(ServiceResult {
            ok: true,
            path: Some(path.to_string_lossy().to_string()),
            note: Some("Agar tetap jalan setelah logout: loginctl enable-linger $USER".into()),
        })
    }

    pub fn uninstall() -> Result<ServiceResult, String> {
        let _ = run_cmd("systemctl", &["--user", "stop", "emora-gateway"]);
        let _ = run_cmd("systemctl", &["--user", "disable", "emora-gateway"]);
        let _ = std::fs::remove_file(unit_path());
        let _ = run_cmd("systemctl", &["--user", "daemon-reload"]);
        Ok(ServiceResult {
            ok: true,
            path: None,
            note: None,
        })
    }

    pub fn status() -> ServiceStatus {
        let installed = unit_path().exists();
        match run_cmd("systemctl", &["--user", "is-active", "emora-gateway"]) {
            Ok(raw) => ServiceStatus {
                installed,
                active: raw == "active",
                raw,
            },
            Err(_) => ServiceStatus {
                installed,
                active: false,
                raw: "inactive".into(),
            },
        }
    }

    pub fn restart(root: &Path) -> Result<ServiceResult, String> {
        if !unit_path().exists() {
            return install(root);
        }
        run_cmd("systemctl", &["--user", "restart", "emora-gateway"])?;
        Ok(ServiceResult {
            ok: true,
            path: None,
            note: None,
        })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    fn plist_path() -> PathBuf {
        home().join("Library/LaunchAgents/com.emora.gateway.plist")
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    pub fn install(root: &Path) -> Result<ServiceResult, String> {
        let (command, args, cwd) = daemon_command(root);
        let log_dir = home().join(".emora/logs");
        std::fs::create_dir_all(&log_dir).map_err(|e| e.to_string())?;
        let program_args = std::iter::once(command)
            .chain(args)
            .map(|a| format!("    <string>{}</string>", xml_escape(&a)))
            .collect::<Vec<_>>()
            .join("\n");
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>com.emora.gateway</string>\n  <key>ProgramArguments</key>\n  <array>\n{program_args}\n  </array>\n  <key>WorkingDirectory</key>\n  <string>{}</string>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <true/>\n  <key>StandardOutPath</key>\n  <string>{}</string>\n  <key>StandardErrorPath</key>\n  <string>{}</string>\n</dict>\n</plist>\n",
            xml_escape(&cwd.to_string_lossy()),
            xml_escape(&log_dir.join("gateway.out.log").to_string_lossy()),
            xml_escape(&log_dir.join("gateway.err.log").to_string_lossy()),
        );
        let path = plist_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, plist).map_err(|e| e.to_string())?;
        let path_str = path.to_string_lossy().to_string();
        let _ = run_cmd("launchctl", &["unload", &path_str]);
        run_cmd("launchctl", &["load", "-w", &path_str])?;
        Ok(ServiceResult {
            ok: true,
            path: Some(path_str),
            note: None,
        })
    }

    pub fn uninstall() -> Result<ServiceResult, String> {
        let path = plist_path();
        let _ = run_cmd("launchctl", &["unload", &path.to_string_lossy()]);
        let _ = std::fs::remove_file(&path);
        Ok(ServiceResult {
            ok: true,
            path: None,
            note: None,
        })
    }

    pub fn status() -> ServiceStatus {
        let installed = plist_path().exists();
        match run_cmd("launchctl", &["list", "com.emora.gateway"]) {
            Ok(raw) => ServiceStatus {
                installed,
                active: true,
                raw,
            },
            Err(_) => ServiceStatus {
                installed,
                active: false,
                raw: "not loaded".into(),
            },
        }
    }

    pub fn restart(root: &Path) -> Result<ServiceResult, String> {
        if !plist_path().exists() {
            return install(root);
        }
        let path = plist_path().to_string_lossy().to_string();
        let _ = run_cmd("launchctl", &["unload", &path]);
        run_cmd("launchctl", &["load", "-w", &path])?;
        Ok(ServiceResult {
            ok: true,
            path: None,
            note: None,
        })
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;

    pub fn install(root: &Path) -> Result<ServiceResult, String> {
        let (command, args, _cwd) = daemon_command(root);
        let tr = std::iter::once(format!("\"{command}\""))
            .chain(args.iter().map(|a| format!("\"{a}\"")))
            .collect::<Vec<_>>()
            .join(" ");
        run_cmd(
            "schtasks.exe",
            &[
                "/Create",
                "/TN",
                "EmoraGateway",
                "/TR",
                &tr,
                "/SC",
                "ONLOGON",
                "/RL",
                "HIGHEST",
                "/F",
            ],
        )?;
        Ok(ServiceResult {
            ok: true,
            path: None,
            note: Some("Task jalan saat logon berikutnya.".into()),
        })
    }

    pub fn uninstall() -> Result<ServiceResult, String> {
        let _ = run_cmd("schtasks.exe", &["/Delete", "/TN", "EmoraGateway", "/F"]);
        Ok(ServiceResult {
            ok: true,
            path: None,
            note: None,
        })
    }

    pub fn status() -> ServiceStatus {
        match run_cmd(
            "schtasks.exe",
            &["/Query", "/TN", "EmoraGateway", "/FO", "LIST"],
        ) {
            Ok(raw) => {
                let active = raw
                    .lines()
                    .any(|l| l.to_lowercase().contains("status:") && l.contains("Running"));
                ServiceStatus {
                    installed: true,
                    active,
                    raw,
                }
            }
            Err(_) => ServiceStatus {
                installed: false,
                active: false,
                raw: "task not found".into(),
            },
        }
    }

    pub fn restart(root: &Path) -> Result<ServiceResult, String> {
        let _ = run_cmd("schtasks.exe", &["/End", "/TN", "EmoraGateway"]);
        match run_cmd("schtasks.exe", &["/Run", "/TN", "EmoraGateway"]) {
            Ok(_) => Ok(ServiceResult {
                ok: true,
                path: None,
                note: None,
            }),
            Err(_) => install(root),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod platform {
    use super::*;

    fn unsupported<T>() -> Result<T, String> {
        Err(format!(
            "Install service belum didukung di platform '{}'.",
            std::env::consts::OS
        ))
    }

    pub fn install(_root: &Path) -> Result<ServiceResult, String> {
        unsupported()
    }
    pub fn uninstall() -> Result<ServiceResult, String> {
        unsupported()
    }
    pub fn status() -> ServiceStatus {
        ServiceStatus {
            installed: false,
            active: false,
            raw: "unsupported".into(),
        }
    }
    pub fn restart(_root: &Path) -> Result<ServiceResult, String> {
        unsupported()
    }
}

pub fn install_service(root: &Path) -> Result<ServiceResult, String> {
    platform::install(root)
}

pub fn uninstall_service() -> Result<ServiceResult, String> {
    platform::uninstall()
}

pub fn service_status() -> ServiceStatus {
    platform::status()
}

pub fn restart_service(root: &Path) -> Result<ServiceResult, String> {
    platform::restart(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_and_lock() {
        let dir = std::env::temp_dir().join(format!("emora-gw-daemon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_running(&dir));
        write_pid(&dir);
        assert!(is_running(&dir));
        assert_eq!(read_pid(&dir), Some(std::process::id() as i32));
        remove_pid(&dir);
        assert!(!is_running(&dir));
        assert!(try_acquire_tui_lock(&dir));
        assert!(try_acquire_tui_lock(&dir)); // re-acquire proses sama
        release_tui_lock(&dir);
        assert!(!tui_lock_file(&dir).exists());
        assert!(stop_daemon(&dir).is_err());
    }
}
