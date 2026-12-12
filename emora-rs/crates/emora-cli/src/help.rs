//! Port `printHelp()` bin/emora.js (tanpa warna chalk — output polos
//! supaya aman di-pipe; struktur + teks sama). Perintah stub ditandai
//! fase port-nya supaya jujur soal status Rust.

pub fn help_text(version: &str) -> String {
    let groups: &[(&str, &[(&str, &str)])] = &[
        (
            "SESSION",
            &[
                ("emora", "TUI interaktif (default)"),
                ("emora repl", "REPL ringan (prompt > )"),
                ("emora -r <uuid>", "Resume sesi tertentu"),
                (
                    "emora -s list|delete|title",
                    "Kelola sesi: delete <id|all>, regen judul",
                ),
                (
                    "emora run \"<prompt>\"",
                    "Chat sekali jalan, keluar setelah jawab",
                ),
            ],
        ),
        (
            "CONFIG",
            &[
                ("emora setup", "Setup wizard penuh"),
                (
                    "emora model ...",
                    "Ganti model/provider/profile (set, save, use)",
                ),
                (
                    "emora config ...",
                    "Baca/tulis config.yml langsung (list, get, set)",
                ),
            ],
        ),
        (
            "CAPABILITIES",
            &[
                (
                    "emora skills",
                    "Browse & kelola skill [belum diport: Fase 6]",
                ),
                (
                    "emora toolset ...",
                    "Preset grup tool aktif (list, use, on, off)",
                ),
                (
                    "emora plugin ...",
                    "Kelola plugin (install, enable, disable) [Fase 6]",
                ),
                ("emora mcp ...", "MCP server manager [Fase 6]"),
                ("emora obsidian ...", "Integrasi vault Obsidian [Fase 6]"),
                (
                    "emora backends ...",
                    "Backend SSH untuk shell_exec (list, add, rm)",
                ),
                ("emora kl ...", "Integrasi knowledge library [Fase 6]"),
            ],
        ),
        (
            "KNOWLEDGE LIBRARY (kl) [Fase 6]",
            &[
                (
                    "emora kl vault",
                    "Atur lokasi penyimpanan (default/obsidian/custom)",
                ),
                ("emora kl install <url>", "Tambah knowledge dari URL"),
                ("emora kl list", "Daftar topik & subtopik"),
                ("emora kl search <query>", "Cari knowledge"),
                ("emora kl info <relPath>", "Lihat metadata & backlink file"),
            ],
        ),
        (
            "COMMUNITY & PUBLISH [Fase 6]",
            &[
                ("emora install:skill <name>", "Install skill dari komunitas"),
                ("emora install:tool <name>", "Install tool dari komunitas"),
                (
                    "emora publish:skill",
                    "Publish skill (--namaskill, --desc, --tags)",
                ),
                (
                    "emora publish:tool",
                    "Publish tool (--namatool, --desc, --tags)",
                ),
                (
                    "emora community --setkey=K",
                    "Set API key untuk fitur komunitas",
                ),
            ],
        ),
        (
            "OPS & STATUS",
            &[
                (
                    "emora gateway ...",
                    "Jalankan gateway messaging (Telegram, WA, dll) [Fase 7]",
                ),
                ("emora bot ...", "Kelola fitur bot [Fase 7]"),
                (
                    "emora send \"<msg>\"",
                    "Kirim pesan one-shot ke webhook/platform [Fase 7]",
                ),
                (
                    "emora swarm ...",
                    "Container subagent persistent (create/list/stop; start Fase 7)",
                ),
                (
                    "emora swarm mesh \"<tugas>\"",
                    "Swarm mesh 3 agen paralel (tambahan Rust)",
                ),
                ("emora status", "Status semua komponen sistem"),
                ("emora records", "Vault kepribadian terenkripsi [Fase 6]"),
                (
                    "emora --web",
                    "Jalankan CLI + dashboard browser (WebUI) [Fase 8]",
                ),
                ("emora doctor", "Mendiagnosa dan memulihkan masalah sistem"),
                ("emora migrate", "Migrasi konfigurasi lawas (deprecated)"),
            ],
        ),
    ];

    let mut out = String::new();
    out.push_str(&format!("\n  ╭─ EMORA CLI {}\n", "─".repeat(60)));
    out.push_str(&format!(
        "  │  Version {version}  ·  Autonomous AI Agent (Rust port)\n"
    ));
    out.push_str("  │\n  │  USAGE\n");
    out.push_str(&format!("  │  {}\n", "─".repeat(60)));
    for (title, cmds) in groups {
        out.push_str(&format!("  │  {title}\n"));
        for (cmd, desc) in *cmds {
            out.push_str(&format!("  │    {:<36}{desc}\n", cmd));
        }
        out.push_str("  │\n");
    }
    out.push_str("  │  SEND EXAMPLES [Fase 7]\n");
    out.push_str(&format!("  │  {}\n", "─".repeat(60)));
    for (ex, desc) in [
        (
            "emora send \"Deploy berhasil ✅\"",
            "Kirim ke platform aktif",
        ),
        (
            "emora send --to=telegram \"Hei dari cron job\"",
            "Kirim ke Telegram",
        ),
        (
            "emora send --to=whatsapp --number=6281x \"Hello\"",
            "Kirim ke nomor WA tertentu",
        ),
        (
            "echo \"$(df -h)\" | emora send --to=telegram",
            "Pipe stdout ke Telegram",
        ),
    ] {
        out.push_str(&format!("  │  $ {ex}\n  │    {desc}\n"));
    }
    out.push_str("  │\n");
    out.push_str("  │  Opsi Rust: --root DIR  folder EMORA (default $EMORA_ROOT atau cwd)\n");
    out.push_str(&format!("  ╰{}\n\n", "─".repeat(72)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_groups_and_stub_phases() {
        let h = help_text("1.2.0");
        assert!(h.contains("EMORA CLI"));
        assert!(h.contains("Version 1.2.0"));
        for g in ["SESSION", "CONFIG", "CAPABILITIES", "OPS & STATUS"] {
            assert!(h.contains(g), "{g}");
        }
        assert!(h.contains("emora run"));
        assert!(h.contains("Fase 7"));
        assert!(h.contains("--root"));
    }
}
