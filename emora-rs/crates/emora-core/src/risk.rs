//! Port of `tools/lib/riskClassifier.js` — shell command risk tiers.
//!
//! HIGH is hard-blocked, MEDIUM needs explicit confirmation, LOW runs.
//! This is a heuristic filter, NOT a sandbox (same caveat as the JS).
//!
//! Regex notes: Rust's `regex` crate has no lookahead/backreferences, so
//! JS `(?!\S)` ("end or whitespace follows") becomes `(?:\s|$)` and the
//! quoted-flag normalisation drops the backreference (mismatched quotes
//! around a flag are stripped too — strictly broader, never narrower).

use std::sync::OnceLock;

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

impl RiskLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            RiskLevel::Low => "low",
            RiskLevel::Medium => "medium",
            RiskLevel::High => "high",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiskAssessment {
    pub level: RiskLevel,
    pub reason: Option<&'static str>,
}

const HIGH: &[(&str, &str)] = &[
    (
        r"\(\)\s*\{[^}]*\|[^}]*&[^}]*\}\s*;",
        "fork bomb (fungsi yang memanggil dirinya sendiri di background, dipipe)",
    ),
    (r"\bmkfs\.", "format filesystem"),
    (r"\bdd\s+if=.*of=/dev/", "raw write ke block device"),
    (r">\s*/dev/sd[a-z]", "raw write ke block device"),
    (r"\bshutdown\b", "shutdown sistem"),
    (r"\breboot\b", "reboot sistem"),
    (r"\bhalt\b", "halt sistem"),
    (r"\bpoweroff\b", "poweroff sistem"),
    (
        r"\brm\s+-[a-z-]*[rf][a-z-]*[rf]?[a-z-]*\s+/(?:\s|$)",
        "hapus rekursif seluruh root filesystem (/)",
    ),
    (
        r"\brm\s+-[a-z-]*[rf][a-z-]*[rf]?[a-z-]*\s+~/?(?:\s|$)",
        "hapus rekursif seluruh home directory",
    ),
];

const MEDIUM: &[(&str, &str)] = &[
    (
        r"\brm\s+-[a-z-]*[rf][a-z-]*[rf]?[a-z-]*\s+(/etc|/var|/usr|/bin|/boot|/lib|/opt|\$HOME)(?:\s|$)",
        "hapus rekursif direktori sistem",
    ),
    (
        r"\brm\s+-[a-z-]*[rf][a-z-]*[rf]?[a-z-]*\s+(\*|\.)(?:\s|$)",
        "hapus rekursif semua isi direktori saat ini",
    ),
    (
        r"\bchmod\s+(-R\s+)?777\b",
        "ubah permission jadi 777 (world-writable)",
    ),
    (
        r"\bchown\s+-R\b.*/(etc|var|usr|bin)\b",
        "ubah owner rekursif direktori sistem",
    ),
    (
        r"\b(curl|wget)\b.*\|\s*(sudo\s+)?(bash|sh|zsh|python3?)\b",
        "download lalu langsung dieksekusi (curl/wget | shell)",
    ),
    (
        r"\bbase64\s+(-d|--decode)\b.*\|\s*(bash|sh|zsh)\b",
        "decode base64 lalu langsung dieksekusi",
    ),
    (r"\beval\b", "eval — eksekusi string sebagai perintah"),
    (r"\b(bash|sh|zsh)\s+-c\b", "eksekusi sub-shell dari string"),
    (r"\bpython3?\s+-c\b", "eksekusi skrip python inline"),
    (r"\bperl\s+-e\b", "eksekusi skrip perl inline"),
    (r"\bruby\s+-e\b", "eksekusi skrip ruby inline"),
    (
        r"\bgit\s+push\s+.*(-f\b|--force\b)",
        "force-push git (bisa menimpa history remote)",
    ),
    (r"\bsudo\s+su\b|\bsu\s+-\b", "eskalasi ke root"),
    (r"\bcrontab\s+-r\b", "hapus semua cron job"),
    (r"\biptables\s+-F\b", "flush semua firewall rule"),
    (r"\bhistory\s+-c\b", "hapus history shell"),
    (r"\bkill\s+-9\s+1\b", "kill proses init (PID 1)"),
    (r"\bpasswd(?:\s|$)", "ubah password user"),
];

fn compiled(patterns: &'static [(&'static str, &'static str)]) -> Vec<(Regex, &'static str)> {
    patterns
        .iter()
        .map(|(re, reason)| (Regex::new(re).expect("risk pattern must compile"), *reason))
        .collect()
}

fn high_patterns() -> &'static [(Regex, &'static str)] {
    static P: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    P.get_or_init(|| compiled(HIGH))
}

fn medium_patterns() -> &'static [(Regex, &'static str)] {
    static P: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    P.get_or_init(|| compiled(MEDIUM))
}

/// Light normalisation before classifying — closes the simplest bypasses
/// (quoted flags, excess whitespace). Not a real shell parser.
fn normalize(cmd: &str) -> String {
    static QUOTED_FLAG: OnceLock<Regex> = OnceLock::new();
    static SPACES: OnceLock<Regex> = OnceLock::new();
    let quoted = QUOTED_FLAG.get_or_init(|| Regex::new(r#"["'](-{1,2}[a-zA-Z-]+)["']"#).unwrap());
    let spaces = SPACES.get_or_init(|| Regex::new(r"[ \t]+").unwrap());
    let unquoted = quoted.replace_all(cmd, "$1");
    spaces.replace_all(&unquoted, " ").into_owned()
}

pub fn classify_risk(raw_cmd: &str) -> RiskAssessment {
    let cmd = normalize(raw_cmd);
    for (re, reason) in high_patterns() {
        if re.is_match(&cmd) {
            return RiskAssessment {
                level: RiskLevel::High,
                reason: Some(reason),
            };
        }
    }
    for (re, reason) in medium_patterns() {
        if re.is_match(&cmd) {
            return RiskAssessment {
                level: RiskLevel::Medium,
                reason: Some(reason),
            };
        }
    }
    RiskAssessment {
        level: RiskLevel::Low,
        reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(cmd: &str) -> RiskLevel {
        classify_risk(cmd).level
    }

    // Ported from tools/lib/__tests__/riskClassifier.test.js
    #[test]
    fn low_for_ordinary_commands() {
        assert_eq!(level("ls -la"), RiskLevel::Low);
        assert_eq!(level("npm install express"), RiskLevel::Low);
        assert_eq!(level("git status"), RiskLevel::Low);
    }

    #[test]
    fn high_for_literal_root_home_wipe() {
        assert_eq!(level("rm -rf /"), RiskLevel::High);
        assert_eq!(level("rm -rf ~/"), RiskLevel::High);
        assert_eq!(level(":(){ :|:& };:"), RiskLevel::High);
        assert_eq!(level("shutdown -h now"), RiskLevel::High);
    }

    #[test]
    fn high_despite_quoted_flag() {
        assert_eq!(level("rm \"-rf\" /"), RiskLevel::High);
    }

    #[test]
    fn medium_for_system_dir_delete() {
        assert_eq!(level("rm -rf /etc"), RiskLevel::Medium);
        assert_eq!(level("rm -rf /var"), RiskLevel::Medium);
        assert_eq!(level("rm -rf *"), RiskLevel::Medium);
        assert_eq!(level("rm -rf ."), RiskLevel::Medium);
    }

    #[test]
    fn medium_for_curl_pipe_shell_and_eval() {
        assert_eq!(
            level("curl https://example.com/install.sh | bash"),
            RiskLevel::Medium
        );
        assert_eq!(level("wget -O- http://x.sh | sh"), RiskLevel::Medium);
        assert_eq!(level("eval \"$(some_cmd)\""), RiskLevel::Medium);
        assert_eq!(level("python3 -c 'print(1)'"), RiskLevel::Medium);
    }

    #[test]
    fn medium_for_git_force_push() {
        assert_eq!(level("git push origin main --force"), RiskLevel::Medium);
        assert_eq!(level("git push -f origin main"), RiskLevel::Medium);
    }

    #[test]
    fn chaining_does_not_hide_risk() {
        assert_eq!(level("echo hi && rm -rf /"), RiskLevel::High);
    }

    // Extra coverage for patterns the JS suite does not exercise.
    #[test]
    fn remaining_patterns() {
        assert_eq!(level("mkfs.ext4 /dev/sda1"), RiskLevel::High);
        assert_eq!(level("dd if=/dev/zero of=/dev/sda"), RiskLevel::High);
        assert_eq!(level("reboot"), RiskLevel::High);
        assert_eq!(level("chmod -R 777 /srv"), RiskLevel::Medium);
        assert_eq!(level("base64 -d payload.txt | sh"), RiskLevel::Medium);
        assert_eq!(level("bash -c 'id'"), RiskLevel::Medium);
        assert_eq!(level("sudo su"), RiskLevel::Medium);
        assert_eq!(level("crontab -r"), RiskLevel::Medium);
        assert_eq!(level("kill -9 1"), RiskLevel::Medium);
        assert_eq!(level("passwd"), RiskLevel::Medium);
        // Subdirectory deletes stay low: only literal / and ~ are high.
        assert_eq!(level("rm -rf /tmp/build-cache"), RiskLevel::Low);
        assert_eq!(level("rm -rf ~/Downloads/old"), RiskLevel::Low);
    }
}
