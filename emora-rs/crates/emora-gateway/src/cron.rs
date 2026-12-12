//! Cron — port `gateway/cron/{schedule,store,commands,scheduler}.js`.
//! Parser jadwal sendiri (every/daily/cron 5-field) persis JS; evaluator
//! cron expression ditulis sendiri (pengganti node-cron) dengan semantik
//! standar: field menit jam tanggal bulan hari (0=Minggu, 7=Minggu),
//! 6-field = detik di depan, waktu lokal server, tanpa catch-up.
//!
//! Perbaikan bug JS yang dicatat: jalur bahasa natural kini ikut reload
//! scheduler; `list` difilter platform+chat; delete/enable/disable/run
//! mengecek kepemilikan chat; nama job default anti-tabrakan.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Datelike, Local, Timelike};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// `normalizeSchedule(spec)` persis JS.
pub fn normalize_schedule(spec: &str) -> Result<String, String> {
    let raw = spec;
    let s = spec.trim().to_lowercase();
    if s.is_empty() {
        return Err("Jadwal tidak boleh kosong.".into());
    }
    let every =
        Regex::new(r"^every\s+(\d+)\s*(m|min|minute|minutes|h|hour|hours|s|sec|second|seconds)?$")
            .unwrap();
    if let Some(c) = every.captures(&s) {
        let n: i64 = c[1].parse().unwrap_or(0);
        if n <= 0 {
            return Err("Interval harus lebih besar dari 0.".into());
        }
        let unit = c
            .get(2)
            .map(|m| m.as_str().chars().next().unwrap())
            .unwrap_or('m');
        return match unit {
            'h' => {
                if n >= 24 {
                    Err(
                        "Interval jam maksimal 23 (pakai 'daily at ...' untuk siklus harian)."
                            .into(),
                    )
                } else {
                    Ok(format!("0 */{n} * * *"))
                }
            }
            's' => {
                if n >= 60 {
                    Err("Interval detik maksimal 59.".into())
                } else {
                    Ok(format!("*/{n} * * * * *"))
                }
            }
            _ => {
                if n >= 60 {
                    Err("Interval menit maksimal 59 (pakai 'every Nh' untuk siklus jam).".into())
                } else {
                    Ok(format!("*/{n} * * * *"))
                }
            }
        };
    }
    let daily = Regex::new(r"^daily\s+at\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)?$").unwrap();
    if let Some(c) = daily.captures(&s) {
        let mut hour: i64 = c[1].parse().unwrap_or(0);
        let minute: i64 = c
            .get(2)
            .map(|m| m.as_str().parse().unwrap_or(0))
            .unwrap_or(0);
        match c.get(3).map(|m| m.as_str()) {
            Some("pm") if hour < 12 => hour += 12,
            Some("am") if hour == 12 => hour = 0,
            _ => {}
        }
        if !(0..=23).contains(&hour) {
            return Err("Jam tidak valid (0-23).".into());
        }
        if minute > 59 {
            return Err("Menit tidak valid (0-59).".into());
        }
        return Ok(format!("{minute} {hour} * * *"));
    }
    let fields: Vec<&str> = s.split_whitespace().collect();
    let field_re = Regex::new(r"^[\d*/,\-]+$").unwrap();
    if fields.len() == 5 && fields.iter().all(|f| field_re.is_match(f)) {
        // JS menerima tanpa validasi range; node-cron menolak belakangan.
        // Di sini divalidasi sekalian supaya error muncul saat create.
        parse_expr(&s)?;
        return Ok(s);
    }
    Err(format!(
        "Format jadwal tidak dikenali: \"{raw}\". Contoh valid: \"every 30m\", \"every 2h\", \"daily at 9am\", \"daily at 17:30\", atau cron expression 5-field (\"*/15 * * * *\")."
    ))
}

// ── Cron expression evaluator (pengganti node-cron) ─────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct CronExpr {
    pub second: Vec<bool>, // 60
    pub minute: Vec<bool>,
    pub hour: Vec<bool>,  // 24
    pub dom: Vec<bool>,   // 32 (1-31)
    pub month: Vec<bool>, // 13 (1-12)
    pub dow: Vec<bool>,   // 7 (0=Minggu)
    dom_restricted: bool,
    dow_restricted: bool,
}

fn parse_field(field: &str, min: u32, max: u32, size: usize) -> Result<Vec<bool>, String> {
    let mut out = vec![false; size];
    for part in field.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (
                r,
                s.parse::<u32>()
                    .map_err(|_| format!("step cron tidak valid: '{part}'"))?,
            ),
            None => (part, 1),
        };
        if step == 0 {
            return Err(format!("step cron tidak valid: '{part}'"));
        }
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (
                a.parse()
                    .map_err(|_| format!("field cron tidak valid: '{part}'"))?,
                b.parse()
                    .map_err(|_| format!("field cron tidak valid: '{part}'"))?,
            )
        } else {
            let v: u32 = range
                .parse()
                .map_err(|_| format!("field cron tidak valid: '{part}'"))?;
            // "*/n" sudah ditangani; "5/2" = 5..max step 2 (node-cron).
            if part.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };
        if lo < min || hi > max || lo > hi {
            return Err(format!("nilai cron di luar range {min}-{max}: '{part}'"));
        }
        let mut v = lo;
        while v <= hi {
            out[v as usize % size] = true;
            v += step;
        }
    }
    Ok(out)
}

pub fn parse_expr(expr: &str) -> Result<CronExpr, String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    let (sec, rest) = match fields.len() {
        5 => ("0", &fields[..]),
        6 => (fields[0], &fields[1..]),
        _ => return Err(format!("cron expression harus 5/6 field: '{expr}'")),
    };
    let mut dow = parse_field(rest[4], 0, 7, 7)?;
    if dow.len() == 7 {
        // 7 = Minggu juga; parse_field memetakan 7%7=0.
        dow[0] = dow[0] || false;
    }
    Ok(CronExpr {
        second: parse_field(sec, 0, 59, 60)?,
        minute: parse_field(rest[0], 0, 59, 60)?,
        hour: parse_field(rest[1], 0, 23, 24)?,
        dom: parse_field(rest[2], 1, 31, 32)?,
        month: parse_field(rest[3], 1, 12, 13)?,
        dow,
        dom_restricted: rest[2] != "*",
        dow_restricted: rest[4] != "*",
    })
}

impl CronExpr {
    pub fn matches(&self, t: &DateTime<Local>) -> bool {
        if !self.second[t.second() as usize]
            || !self.minute[t.minute() as usize]
            || !self.hour[t.hour() as usize]
            || !self.month[t.month() as usize]
        {
            return false;
        }
        let dom_ok = self.dom[t.day() as usize];
        let dow_ok = self.dow[t.weekday().num_days_from_sunday() as usize];
        // Semantik cron standar: bila keduanya dibatasi → OR.
        if self.dom_restricted && self.dow_restricted {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }
}

pub fn validate(expr: &str) -> bool {
    parse_expr(expr).is_ok()
}

// ── Store ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CronJob {
    pub name: String,
    pub schedule: String,
    pub prompt: String,
    pub platform: String,
    #[serde(rename = "chatId")]
    pub chat_id: String,
    #[serde(rename = "guildId", default)]
    pub guild_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(rename = "lastRun", default)]
    pub last_run: Option<String>,
    #[serde(rename = "runCount", default)]
    pub run_count: u64,
}

fn default_true() -> bool {
    true
}

pub struct CronStore {
    path: PathBuf,
}

impl CronStore {
    pub fn new(root: &Path) -> Self {
        let path = std::env::var("EMORA_CRON_FILE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("gateway/cron/jobs.json"));
        CronStore { path }
    }

    pub fn with_path(path: PathBuf) -> Self {
        CronStore { path }
    }

    pub fn list_jobs(&self) -> Vec<CronJob> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<CronJob>>(&raw).ok())
            .unwrap_or_default()
    }

    fn write(&self, jobs: &[CronJob]) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let raw = serde_json::to_string_pretty(jobs).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, raw).map_err(|e| e.to_string())
    }

    pub fn list_for_chat(&self, platform: &str, chat_id: &str) -> Vec<CronJob> {
        self.list_jobs()
            .into_iter()
            .filter(|j| j.platform == platform && j.chat_id == chat_id)
            .collect()
    }

    pub fn get_job(&self, name: &str) -> Result<CronJob, String> {
        self.list_jobs()
            .into_iter()
            .find(|j| j.name == name)
            .ok_or_else(|| format!("Job '{name}' tidak ditemukan."))
    }

    /// saveJob: nama sama = merge timpa (JS).
    pub fn save_job(&self, job: CronJob) -> Result<CronJob, String> {
        if job.name.is_empty() {
            return Err("Job harus punya 'name'.".into());
        }
        let mut jobs = self.list_jobs();
        if let Some(existing) = jobs.iter_mut().find(|j| j.name == job.name) {
            let last_run = existing.last_run.clone();
            let run_count = existing.run_count;
            *existing = job.clone();
            if existing.last_run.is_none() {
                existing.last_run = last_run;
            }
            if existing.run_count == 0 {
                existing.run_count = run_count;
            }
            let saved = existing.clone();
            self.write(&jobs)?;
            Ok(saved)
        } else {
            jobs.push(job.clone());
            self.write(&jobs)?;
            Ok(job)
        }
    }

    pub fn delete_job(&self, name: &str) -> Result<(), String> {
        let mut jobs = self.list_jobs();
        let before = jobs.len();
        jobs.retain(|j| j.name != name);
        if jobs.len() == before {
            return Err(format!("Job '{name}' tidak ditemukan."));
        }
        self.write(&jobs)
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<CronJob, String> {
        let mut job = self.get_job(name)?;
        job.enabled = enabled;
        self.save_job(job)
    }

    pub fn record_run(&self, name: &str) {
        let mut jobs = self.list_jobs();
        if let Some(job) = jobs.iter_mut().find(|j| j.name == name) {
            job.last_run =
                Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            job.run_count += 1;
            let _ = self.write(&jobs);
        }
    }
}

// ── Commands (/cron dari chat) ──────────────────────────────────────────────

pub struct CronHooks {
    pub run_now: Option<Arc<dyn Fn(CronJob) + Send + Sync>>,
    pub reload: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl CronHooks {
    pub fn none() -> Self {
        CronHooks {
            run_now: None,
            reload: None,
        }
    }
    fn reload(&self) {
        if let Some(r) = &self.reload {
            r();
        }
    }
}

const HELP: &str = "⎔ *Perintah Cron Scheduler*\n`/cron create \"<jadwal>\" \"<prompt>\" [--name <nama>]`\nContoh: `/cron create \"every 30m\" \"cek server\"`, `/cron create \"daily at 9am\" \"ringkas berita\"`\n`/cron list` — lihat semua job kamu\n`/cron enable <nama>` / `/cron disable <nama>`\n`/cron delete <nama>`\n`/cron run <nama>` — jalankan sekarang juga\n_Bisa juga pakai bahasa natural:_\n\"jadwalin setiap jam 9 pagi cek website\"\n\"jadwalin tiap 30 menit cek email baru\"";

/// parseQuotedArgs JS: kutip ganda, backslash escape, pemisah spasi.
pub fn parse_quoted_args(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut has = false;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    has = true;
                }
            }
            '"' => {
                in_quote = !in_quote;
                has = true;
            }
            ' ' if !in_quote => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            _ => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn default_job_name(store: &CronStore) -> String {
    // JS: job-<Date.now()%100000> rawan tabrakan; tambahkan suffix bila perlu.
    let base = format!("job-{}", crate::session::now_ms() % 100_000);
    if store.get_job(&base).is_err() {
        return base;
    }
    for i in 2..100 {
        let name = format!("{base}-{i}");
        if store.get_job(&name).is_err() {
            return name;
        }
    }
    base
}

fn create_job(
    store: &CronStore,
    platform: &str,
    chat_id: &str,
    guild_id: &str,
    spec: &str,
    prompt: &str,
    name: Option<String>,
) -> Result<CronJob, String> {
    let schedule =
        normalize_schedule(spec).map_err(|e| format!("✘ Jadwal \"{spec}\" tidak valid: {e}"))?;
    let job = CronJob {
        name: name.unwrap_or_else(|| default_job_name(store)),
        schedule,
        prompt: prompt.to_string(),
        platform: platform.to_string(),
        chat_id: chat_id.to_string(),
        guild_id: guild_id.to_string(),
        enabled: true,
        last_run: None,
        run_count: 0,
    };
    store
        .save_job(job)
        .map_err(|e| format!("✘ Gagal simpan job: {e}"))
}

/// Bahasa natural Indonesia (commands.js) → (spec, prompt).
fn parse_natural(text: &str) -> Option<(String, String)> {
    let mut t = text.trim().to_string();
    for prefix in [
        "tolong jadwalin ",
        "jadwalin ",
        "buat cron ",
        "buat jadwal ",
        "tambahkan cron ",
        "schedule ",
    ] {
        if let Some(rest) = t.to_lowercase().strip_prefix(prefix) {
            t = t[t.len() - rest.len()..].to_string();
            break;
        }
    }
    let lower = t.to_lowercase();
    let words: Vec<&str> = t.split_whitespace().collect();
    let lower_words: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let digits_of = |w: &str| -> String { w.chars().filter(|c| c.is_ascii_digit()).collect() };

    if let Some(idx) = lower_words.iter().position(|w| w == "menit") {
        if idx == 0 {
            return None;
        }
        let n = digits_of(words[idx - 1]);
        if n.is_empty() {
            return None;
        }
        let prompt = words[idx + 1..].join(" ");
        if prompt.is_empty() {
            return None;
        }
        return Some((format!("every {n}m"), prompt));
    }
    if let Some(idx) = lower_words.iter().position(|w| w == "jam") {
        // "tiap 2 jam <prompt>" → every 2h
        if idx > 0 {
            let n = digits_of(words[idx - 1]);
            if !n.is_empty() {
                let prompt = words[idx + 1..].join(" ");
                if !prompt.is_empty() {
                    return Some((format!("every {n}h"), prompt));
                }
            }
        }
        // "jam 9 pagi <prompt>" / "jam 17:30 <prompt>"
        let time_word = words.get(idx + 1)?;
        let mut spec = format!("daily at {time_word}");
        let mut prompt_start = idx + 2;
        if let Some(marker) = lower_words.get(idx + 2) {
            match marker.as_str() {
                "pagi" => {
                    spec += "am";
                    prompt_start = idx + 3;
                }
                "sore" | "malam" => {
                    spec += "pm";
                    prompt_start = idx + 3;
                }
                _ => {}
            }
        }
        let prompt = words[prompt_start.min(words.len())..].join(" ");
        if prompt.is_empty() {
            return None;
        }
        return Some((spec, prompt));
    }
    if lower.contains("tiap hari") || lower.contains("setiap hari") {
        // Tanpa kata jam/menit: cari token waktu HH:MM / angka.
        for (i, w) in words.iter().enumerate() {
            if w.contains(':') && digits_of(w).len() >= 3 {
                let prompt = words[i + 1..].join(" ");
                if !prompt.is_empty() {
                    return Some((format!("daily at {w}"), prompt));
                }
            }
        }
        return None;
    }
    None
}

/// `handleCronCommand(store, platform, chatId, guildId, args, hooks)`.
pub fn handle_cron_command(
    store: &CronStore,
    platform: &str,
    chat_id: &str,
    guild_id: &str,
    args: &[String],
    hooks: &CronHooks,
) -> String {
    let sub = args.first().map(|s| s.to_lowercase());
    match sub.as_deref() {
        None | Some("help") => HELP.to_string(),
        Some("create") => {
            let joined = args[1..].join(" ");
            let parts = parse_quoted_args(&joined);
            if parts.len() < 2 {
                hooks.reload();
                return "✘ Syntax salah. Pakai: `/cron create \"<jadwal>\" \"<prompt>\" [--name <nama>]`".into();
            }
            let spec = parts[0].clone();
            let prompt = parts[1].clone();
            let mut name = None;
            let mut i = 2;
            while i < parts.len() {
                if parts[i] == "--name" {
                    name = parts.get(i + 1).cloned();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let result = create_job(store, platform, chat_id, guild_id, &spec, &prompt, name);
            hooks.reload();
            match result {
                Ok(job) => format!(
                    "✔ Cron job *{}* berhasil dibuat.\n• Jadwal: \"{spec}\" (→ `{}`)\n• Prompt: \"{prompt}\"",
                    job.name, job.schedule
                ),
                Err(e) => e,
            }
        }
        Some("list") => {
            let jobs = store.list_for_chat(platform, chat_id);
            if jobs.is_empty() {
                return "ℹ Belum ada cron job. Buat dengan `/cron create \"...\" \"...\"`.".into();
            }
            let mut out = "⎔ *Cron Job Kamu:*".to_string();
            for j in &jobs {
                let last = j
                    .last_run
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| {
                        d.with_timezone(&Local)
                            .format("%d/%m/%Y %H.%M.%S")
                            .to_string()
                    })
                    .unwrap_or_else(|| "belum pernah".into());
                out +=
                    &format!(
                    "\n• *{}* ({})\n  Jadwal: `{}`\n  Prompt: \"{}\"\n  Terakhir jalan: {} · {}x",
                    j.name,
                    if j.enabled { "✔ aktif" } else { "✘ nonaktif" },
                    j.schedule,
                    j.prompt,
                    last,
                    j.run_count
                );
            }
            out
        }
        Some(action @ ("delete" | "enable" | "disable" | "run")) => {
            let Some(name) = args.get(1) else {
                return format!("✘ Sebutkan nama job. Contoh: `/cron {action} job-123`");
            };
            // Kepemilikan: hanya job chat ini (JS tidak mengecek — diperbaiki).
            let job = match store.get_job(name) {
                Ok(j) if j.platform == platform && j.chat_id == chat_id => j,
                Ok(_) => return format!("✘ Job '{name}' bukan milik chat ini."),
                Err(e) => return format!("✘ {e}"),
            };
            match action {
                "delete" => match store.delete_job(name) {
                    Ok(()) => {
                        hooks.reload();
                        format!("✔ Job *{name}* dihapus.")
                    }
                    Err(e) => format!("✘ {e}"),
                },
                "enable" | "disable" => {
                    let enabled = action == "enable";
                    match store.set_enabled(name, enabled) {
                        Ok(_) => {
                            hooks.reload();
                            format!(
                                "✔ Job *{name}* {}.",
                                if enabled {
                                    "diaktifkan"
                                } else {
                                    "dinonaktifkan"
                                }
                            )
                        }
                        Err(e) => format!("✘ {e}"),
                    }
                }
                _ => {
                    if let Some(run) = &hooks.run_now {
                        run(job);
                    }
                    format!("✦ Job *{name}* dipicu, hasilnya bakal dikirim ke sini sebentar lagi.")
                }
            }
        }
        Some(_) => {
            let text = args.join(" ");
            match parse_natural(&text) {
                Some((spec, prompt)) => {
                    match create_job(store, platform, chat_id, guild_id, &spec, &prompt, None) {
                        Ok(job) => {
                            hooks.reload();
                            format!(
                                "⎔ *Cron dibuat via bahasa natural!*\n• Nama: *{}*\n• Jadwal: \"{spec}\" (→ `{}`)\n• Prompt: \"{prompt}\"",
                                job.name, job.schedule
                            )
                        }
                        Err(e) => e,
                    }
                }
                None => "✘ Gak bisa parse itu sebagai perintah cron. Pakai format eksplisit:\n`/cron create \"<jadwal>\" \"<prompt>\"`\natau `/cron` buat lihat bantuan.".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn normalize_specs() {
        assert_eq!(normalize_schedule("every 30m").unwrap(), "*/30 * * * *");
        assert_eq!(normalize_schedule("every 2h").unwrap(), "0 */2 * * *");
        assert_eq!(normalize_schedule("every 45s").unwrap(), "*/45 * * * * *");
        assert_eq!(normalize_schedule("every 15").unwrap(), "*/15 * * * *");
        assert_eq!(normalize_schedule("daily at 9am").unwrap(), "0 9 * * *");
        assert_eq!(normalize_schedule("daily at 17:30").unwrap(), "30 17 * * *");
        assert_eq!(normalize_schedule("daily at 12am").unwrap(), "0 0 * * *");
        assert_eq!(normalize_schedule("daily at 12pm").unwrap(), "0 12 * * *");
        assert_eq!(normalize_schedule("*/15 * * * *").unwrap(), "*/15 * * * *");
        assert!(normalize_schedule("every 60m").is_err());
        assert!(normalize_schedule("every 24h").is_err());
        assert!(normalize_schedule("99 99 * * *").is_err());
        assert!(normalize_schedule("besok pagi").is_err());
        assert!(normalize_schedule("").is_err());
    }

    #[test]
    fn expr_matches() {
        let e = parse_expr("*/15 9-17 * * 1-5").unwrap();
        // Senin 2026-12-14 10:30 lokal.
        let t = Local.with_ymd_and_hms(2026, 12, 14, 10, 30, 0).unwrap();
        assert!(e.matches(&t));
        let t2 = Local.with_ymd_and_hms(2026, 12, 14, 10, 31, 0).unwrap();
        assert!(!e.matches(&t2));
        // Sabtu tidak match.
        let t3 = Local.with_ymd_and_hms(2026, 12, 12, 10, 30, 0).unwrap();
        assert!(!e.matches(&t3));
        let daily = parse_expr("0 9 * * *").unwrap();
        assert!(daily.matches(&Local.with_ymd_and_hms(2026, 12, 12, 9, 0, 0).unwrap()));
        let sec = parse_expr("*/20 * * * * *").unwrap();
        assert!(sec.matches(&Local.with_ymd_and_hms(2026, 12, 12, 9, 0, 40).unwrap()));
        assert!(!sec.matches(&Local.with_ymd_and_hms(2026, 12, 12, 9, 0, 41).unwrap()));
    }

    #[test]
    fn store_and_commands() {
        let dir = std::env::temp_dir().join(format!("emora-gw-cron-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = CronStore::with_path(dir.join("jobs.json"));
        let hooks = CronHooks::none();
        let out = handle_cron_command(
            &store,
            "telegram",
            "123",
            "",
            &[
                "create".into(),
                "\"every 30m\"".into(),
                "\"cek server\"".into(),
                "--name".into(),
                "cek".into(),
            ],
            &hooks,
        );
        assert!(out.contains("berhasil dibuat"), "{out}");
        let list = handle_cron_command(&store, "telegram", "123", "", &["list".into()], &hooks);
        assert!(list.contains("*cek*"), "{list}");
        // Chat lain tidak melihat / tidak bisa hapus.
        let other = handle_cron_command(&store, "telegram", "999", "", &["list".into()], &hooks);
        assert!(other.contains("Belum ada"));
        let del = handle_cron_command(
            &store,
            "telegram",
            "999",
            "",
            &["delete".into(), "cek".into()],
            &hooks,
        );
        assert!(del.contains("bukan milik"), "{del}");
        // Bahasa natural.
        let nat = handle_cron_command(
            &store,
            "telegram",
            "123",
            "",
            &[
                "jadwalin".into(),
                "tiap".into(),
                "30".into(),
                "menit".into(),
                "cek".into(),
                "email".into(),
            ],
            &hooks,
        );
        assert!(nat.contains("bahasa natural"), "{nat}");
        let nat2 = handle_cron_command(
            &store,
            "telegram",
            "123",
            "",
            "setiap jam 9 pagi cek website"
                .split(' ')
                .map(str::to_string)
                .collect::<Vec<_>>()
                .as_slice(),
            &hooks,
        );
        assert!(nat2.contains("bahasa natural"), "{nat2}");
        assert_eq!(store.list_jobs().len(), 3);
        store.record_run("cek");
        assert_eq!(store.get_job("cek").unwrap().run_count, 1);
    }
}
