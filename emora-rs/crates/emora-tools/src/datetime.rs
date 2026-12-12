//! Port of `tools/datetime.js` — now/format/diff with IANA timezones.
//! Indonesian long format rendered manually (JS uses `Intl` id-ID);
//! other locales fall back to the same layout.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use serde_json::{json, Value};

use crate::{arg_str, Tool, ToolContext};

const WEEKDAYS_ID: [&str; 7] = [
    "Senin", "Selasa", "Rabu", "Kamis", "Jumat", "Sabtu", "Minggu",
];
const MONTHS_ID: [&str; 12] = [
    "Januari",
    "Februari",
    "Maret",
    "April",
    "Mei",
    "Juni",
    "Juli",
    "Agustus",
    "September",
    "Oktober",
    "November",
    "Desember",
];

fn format_id(dt: &DateTime<chrono_tz::Tz>) -> String {
    let weekday = WEEKDAYS_ID[dt.weekday().num_days_from_monday() as usize];
    let month = MONTHS_ID[(dt.month() - 1) as usize];
    format!(
        "{weekday}, {} {month} {} pukul {:02}.{:02}.{:02} {}",
        dt.day(),
        dt.year(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.format("%Z")
    )
}

/// Parse ISO dates like JS `new Date(...)`: date-only and naive
/// datetimes are taken as UTC, offsets honoured.
fn parse_date(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(Utc.from_utc_datetime(&ndt));
        }
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|ndt| Utc.from_utc_datetime(&ndt))
}

/// id-ID thousand grouping (JS `toLocaleString()` default in id locale).
fn group_thousands(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

pub struct Datetime;

impl Tool for Datetime {
    fn name(&self) -> &'static str {
        "datetime"
    }
    fn description(&self) -> &'static str {
        "Ambil tanggal dan waktu saat ini, format sebuah tanggal, atau hitung selisih hari antara dua tanggal. Gunakan saat user bertanya tentang waktu, hari, bulan, atau tahun sekarang."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["now", "format", "diff"], "description": "'now' = tanggal & waktu sekarang. 'format' = format ulang sebuah tanggal ke bentuk lain. 'diff' = selisih hari antara dua tanggal."},
                "timezone": {"type": "string", "default": "Asia/Jakarta", "description": "IANA timezone atau nama kota. Default: Asia/Jakarta (WIB)."},
                "date_a": {"type": "string", "description": "Tanggal pertama ISO 8601 (YYYY-MM-DD atau YYYY-MM-DDTHH:mm:ss)."},
                "date_b": {"type": "string", "description": "Tanggal kedua ISO 8601 (untuk action diff)."},
                "locale": {"type": "string", "default": "id-ID", "description": "Locale format output. Default: id-ID."}
            },
            "required": ["action"]
        })
    }
    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        let action = arg_str(args, "action").unwrap_or("");
        let tz_name = arg_str(args, "timezone").unwrap_or("Asia/Jakarta");
        let tz: chrono_tz::Tz = match tz_name.parse() {
            Ok(t) => t,
            Err(_) => return format!("❌ datetime error: timezone tidak dikenal: {tz_name}"),
        };
        match action {
            "now" => {
                let now = Utc::now().with_timezone(&tz);
                format!("📅 Sekarang:\n{}", format_id(&now))
            }
            "format" => {
                let Some(date_a) = arg_str(args, "date_a") else {
                    return "❌ Sertakan date_a untuk action format.".to_string();
                };
                match parse_date(date_a) {
                    Some(d) => format!("📅 {}", format_id(&d.with_timezone(&tz))),
                    None => format!("❌ Format tanggal tidak valid: \"{date_a}\""),
                }
            }
            "diff" => {
                let (Some(a), Some(b)) = (arg_str(args, "date_a"), arg_str(args, "date_b")) else {
                    return "❌ Sertakan date_a dan date_b untuk action diff.".to_string();
                };
                match (parse_date(a), parse_date(b)) {
                    (Some(da), Some(db)) => {
                        let diff_ms = (db - da).num_milliseconds().abs();
                        let days = diff_ms / 86_400_000;
                        let hrs = (diff_ms % 86_400_000) / 3_600_000;
                        format!(
                            "⏳ Selisih antara {a} dan {b}:\n{days} hari {hrs} jam ({} ms)",
                            group_thousands(diff_ms)
                        )
                    }
                    _ => "❌ Salah satu format tanggal tidak valid.".to_string(),
                }
            }
            _ => "❌ action tidak dikenal.".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext::with_dirs(PathBuf::from("/tmp"), PathBuf::from("/tmp"))
    }

    #[test]
    fn now_format_diff() {
        let tool = Datetime;
        let now = tool.execute(
            &ctx(),
            &json!({"action": "now", "timezone": "Asia/Makassar"}),
        );
        assert!(now.starts_with("📅 Sekarang:"), "{now}");

        // 2026-12-12 adalah hari Sabtu.
        let f = tool.execute(
            &ctx(),
            &json!({"action": "format", "date_a": "2026-12-12", "timezone": "Asia/Jakarta"}),
        );
        assert!(f.contains("Sabtu, 12 Desember 2026"), "{f}");

        let d = tool.execute(
            &ctx(),
            &json!({"action": "diff", "date_a": "2026-12-01", "date_b": "2026-12-12"}),
        );
        assert!(d.contains("11 hari 0 jam"), "{d}");
        assert!(d.contains("950.400.000 ms"), "{d}");

        assert!(tool
            .execute(&ctx(), &json!({"action": "format"}))
            .contains("Sertakan date_a"));
        assert!(tool
            .execute(
                &ctx(),
                &json!({"action": "format", "date_a": "bukan-tanggal"})
            )
            .contains("tidak valid"));
    }

    #[test]
    fn weekday_table_sanity() {
        assert_eq!(WEEKDAYS_ID[5], "Sabtu");
        assert_eq!(WEEKDAYS_ID[0], "Senin");
    }
}
