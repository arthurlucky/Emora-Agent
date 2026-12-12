//! `emora send` — kirim pesan one-shot langsung API (bukan via daemon),
//! port `cli/cmd-send.js`. Perbaikan: WhatsApp memakai auth dir gateway
//! yang sama dan tidak logout setelah kirim (JS menginvalidasi sesi).

use std::path::Path;

use serde_json::json;

use crate::discord::DiscordRest;
use crate::hub::EnvGet;
use crate::telegram::BotApi;

pub struct SendArgs {
    pub to: Option<String>,
    pub chat_id: Option<String>,
    pub number: Option<String>,
    pub channel: Option<String>,
    pub message: String,
}

/// Parse `--to=x --chat-id=x --number=x --channel=x` (bentuk `=` saja,
/// seperti JS); sisa argumen = pesan.
pub fn parse_send_args(args: &[String]) -> SendArgs {
    let mut out = SendArgs {
        to: None,
        chat_id: None,
        number: None,
        channel: None,
        message: String::new(),
    };
    let mut words = Vec::new();
    for arg in args {
        if let Some(v) = arg.strip_prefix("--to=") {
            out.to = Some(v.to_lowercase());
        } else if let Some(v) = arg.strip_prefix("--chat-id=") {
            out.chat_id = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("--number=") {
            out.number = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("--channel=") {
            out.channel = Some(v.to_string());
        } else if arg.starts_with("--") {
            // Flag tak dikenal dibuang diam-diam (JS).
        } else {
            words.push(arg.clone());
        }
    }
    out.message = words.join(" ");
    out
}

fn split_ids(raw: Option<String>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub async fn send_one_shot(root: &Path, env: &EnvGet, args: &SendArgs) -> Result<String, String> {
    let get = |k: &str| env(k).filter(|s| !s.is_empty());
    let platform = match &args.to {
        Some(p) => p.clone(),
        None => {
            let mut active = Vec::new();
            if get("TELEGRAM_GATEWAY").as_deref() == Some("true")
                && get("TELEGRAM_TOKEN_BOT").is_some()
            {
                active.push("telegram");
            }
            if get("WA_GATEWAY").as_deref() == Some("true") && get("WA_PHONE_NUMBER").is_some() {
                active.push("whatsapp");
            }
            if get("DISCORD_GATEWAY").as_deref() == Some("true")
                && get("DISCORD_TOKEN_BOT").is_some()
            {
                active.push("discord");
            }
            match active.len() {
                1 => active[0].to_string(),
                0 => {
                    return Err(
                        "Tidak ada gateway aktif. Jalankan emora setup / emora gateway setup dulu."
                            .into(),
                    )
                }
                _ => {
                    return Err(
                        "Lebih dari satu gateway aktif. Tentukan dengan --to=telegram, --to=whatsapp, atau --to=discord"
                            .into(),
                    )
                }
            }
        }
    };
    match platform.as_str() {
        "telegram" => {
            let token =
                get("TELEGRAM_TOKEN_BOT").ok_or("TELEGRAM_TOKEN_BOT tidak di-set di .env")?;
            let targets = match &args.chat_id {
                Some(id) => vec![id.clone()],
                None => split_ids(get("TELEGRAM_ALLOWED_IDS")),
            };
            if targets.is_empty() {
                return Err(
                    "Tidak ada chat ID target. Gunakan --chat-id=xxx atau isi TELEGRAM_ALLOWED_IDS di .env"
                        .into(),
                );
            }
            let api = BotApi::new(&token);
            for target in &targets {
                api.call(
                    "sendMessage",
                    json!({
                        "chat_id": target.parse::<i64>().map(serde_json::Value::from)
                            .unwrap_or_else(|_| json!(target)),
                        "text": args.message,
                        "parse_mode": "Markdown"
                    }),
                )
                .await
                .map_err(|e| format!("Telegram API error: {e}"))?;
            }
            Ok(format!("✓ Terkirim ke {} chat Telegram", targets.len()))
        }
        "discord" => {
            let token = get("DISCORD_TOKEN_BOT").ok_or("DISCORD_TOKEN_BOT tidak di-set di .env")?;
            let targets = match &args.channel {
                Some(id) => vec![id.clone()],
                None => split_ids(get("DISCORD_ALLOWED_IDS")),
            };
            if targets.is_empty() {
                return Err(
                    "Tidak ada channel target. Gunakan --channel=xxx atau isi DISCORD_ALLOWED_IDS di .env"
                        .into(),
                );
            }
            let rest = DiscordRest::new(&token);
            let content: String = args.message.chars().take(2000).collect();
            for target in &targets {
                rest.send_message(target, &content, None, None)
                    .await
                    .map_err(|e| format!("Discord API error: {e}"))?;
            }
            Ok(format!("✓ Terkirim ke {} channel Discord", targets.len()))
        }
        "whatsapp" => {
            let number = match &args.number {
                Some(n) => n.chars().filter(|c| c.is_ascii_digit()).collect::<String>(),
                None => split_ids(get("WA_ALLOWED_NUMBERS"))
                    .first()
                    .cloned()
                    .unwrap_or_default(),
            };
            if number.is_empty() {
                return Err(
                    "Tidak ada nomor target. Gunakan --number=628xxx atau isi WA_ALLOWED_NUMBERS di .env"
                        .into(),
                );
            }
            crate::whatsapp::send_oneshot(root, env, &number, &args.message).await?;
            Ok("✓ Terkirim via WhatsApp".into())
        }
        other => Err(format!(
            "Platform tidak dikenal: {other}. Gunakan telegram, whatsapp, atau discord."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_js_style() {
        let args: Vec<String> = ["--to=telegram", "--chat-id=123", "halo", "dunia"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_send_args(&args);
        assert_eq!(parsed.to.as_deref(), Some("telegram"));
        assert_eq!(parsed.chat_id.as_deref(), Some("123"));
        assert_eq!(parsed.message, "halo dunia");
    }
}
