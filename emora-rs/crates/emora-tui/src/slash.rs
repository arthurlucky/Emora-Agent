//! Parsing slash command TUI — padanan entry `runSlashCommand`
//! tui/slashCommands.js. Eksekusi ada di app.rs (butuh engine/sesi);
//! di sini parsing murni + teks help + tabel stub fase berikutnya.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// Nama tanpa `/`, lowercase.
    pub name: String,
    pub args: Vec<String>,
    pub arg_str: String,
}

pub fn parse_slash(raw: &str) -> Option<SlashCommand> {
    let t = raw.trim();
    let rest = t.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    let mut parts = rest.splitn(2, char::is_whitespace);
    let name = parts.next()?.to_lowercase();
    let arg_str = parts.next().unwrap_or("").trim().to_string();
    let args = arg_str.split_whitespace().map(str::to_string).collect();
    Some(SlashCommand {
        name,
        args,
        arg_str,
    })
}

/// Perintah yang backend-nya fase berikutnya → notice stub jujur.
pub fn stub_phase(name: &str) -> Option<(u8, &'static str)> {
    Some(match name {
        "gateway" => (7, "gateway messaging"),
        "bot" => (7, "bot registry/gateway"),
        _ => return None,
    })
}

pub fn stub_notice(name: &str) -> Option<String> {
    stub_phase(name).map(|(phase, what)| {
        format!("ℹ /{name} ({what}) belum diport ke Rust (Fase {phase}), pakai versi Node.js.")
    })
}

pub const HELP_TEXT: &str = "Perintah utama yang tersedia:
  /help            daftar perintah ini
  /clear           bersihkan layar (riwayat tetap tersimpan)
  /reset           sesi baru
  /mode <m>        autonomous | safe | plan
  /model [nama]    lihat/ganti model & profile tersimpan
  /setup           setup wizard provider/model
  /history         daftar sesi tersimpan
  /resume [n|id]   lanjutkan sesi lain
  /compact         ringkas memori sesi + simpan fakta
  /context [facts] dashboard konteks / fakta sesi
  /tokens          statistik pesan & link budget
  /thinking <m>    on | off | auto | status
  /toolset ...     preset grup tool (list|<preset>|on|off <grup>)
  /undo /redo      undo/redo edit file terakhir
  /swarm <tugas>   swarm mesh 3 agen paralel
  /subagent <tgs>  delegasi tugas ke subagent background
  /btw <tanya>     pertanyaan sampingan ke subagent
  /copy            salin jawaban terakhir ke clipboard
  /stream          toggle efek typewriter jawaban
  /failover [set]  lihat/set provider failover
  /doctor          diagnosa sistem (ringkas; penuh: emora doctor)
  /refresh         restart TUI resume sesi ini
  /exit            keluar
  /skills [toggle <nama>] daftar & toggle skill
  /plugin list|disable|enable|reload
  /records status     status records vault
  /artifact list|get|history|export|delete
  /learn <nama>       buat skill dari transkrip sesi
  /evolve             audit mandiri
Belum diport (Fase 7): /gateway /bot";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_stubs() {
        let c = parse_slash("/mode safe").unwrap();
        assert_eq!(c.name, "mode");
        assert_eq!(c.args, vec!["safe"]);
        let c = parse_slash("/swarm buatkan API auth").unwrap();
        assert_eq!(c.arg_str, "buatkan API auth");
        assert!(parse_slash("halo").is_none());
        assert!(parse_slash("/").is_none());
        assert!(stub_notice("gateway").unwrap().contains("Fase 7"));
        assert!(stub_notice("skills").is_none());
        assert!(stub_notice("plugin").is_none());
        assert!(stub_notice("help").is_none());
        assert!(HELP_TEXT.contains("/swarm"));
    }
}
