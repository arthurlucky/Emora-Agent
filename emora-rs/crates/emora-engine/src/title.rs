//! Port `core/titleGenerator.js` — stage-2 title upgrade via satu
//! panggilan LLM kecil. Fire-and-forget, gagal = diam.

use std::sync::Arc;
use std::time::Duration;

use emora_provider::Message;

use crate::llm::ChatLlm;
use crate::session::SessionStore;

/// `upgradeTitle({sessionId, llm, userMessage})` — timeout 8 detik,
/// hanya menimpa judul "derived" (guard di `SessionStore::set_title_llm`).
pub async fn upgrade_title(
    store: &SessionStore,
    llm: &Arc<dyn ChatLlm>,
    session_id: &str,
    user_message: &str,
) {
    if session_id.is_empty() {
        return;
    }
    let trimmed = user_message.trim();
    if trimmed.chars().count() < 4 {
        return;
    }
    let messages = vec![
        Message::system(
            "You name chat sessions. Given the user's opening message, write a SHORT title (3-7 words) capturing what they want done. Reply with ONLY a JSON object: {\"title\": \"...\"}. No preamble.",
        ),
        Message::human(format!(
            "Opening message (max 1000 chars):\n{}",
            trimmed.chars().take(1000).collect::<String>()
        )),
    ];
    let invoke = llm.invoke(&messages, &[]);
    let Ok(Ok(res)) = tokio::time::timeout(Duration::from_secs(8), invoke).await else {
        return;
    };
    let txt = res.content.trim();
    // JS regex: /\{[\s\S]*?"title"\s*:\s*"([^"]+)"/i
    let Some(title) = extract_title(txt) else {
        return;
    };
    store.set_title_llm(session_id, title.trim());
}

fn extract_title(txt: &str) -> Option<String> {
    let lower = txt.to_lowercase();
    let brace = lower.find('{')?;
    let key = lower[brace..].find("\"title\"")? + brace;
    let after_key = &txt[key + 7..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    let inner = after_colon.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_title_from_json() {
        assert_eq!(
            extract_title(r#"{"title": "Backup Database"}"#).as_deref(),
            Some("Backup Database")
        );
        assert_eq!(
            extract_title("preamble { \"TITLE\" : \"Judul Saya\" }").as_deref(),
            Some("Judul Saya")
        );
        assert_eq!(extract_title("tidak ada json"), None);
    }
}
