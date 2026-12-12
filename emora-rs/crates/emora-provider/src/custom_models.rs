//! Port `fetchCustomModels` dari `core/modelProfiles.js` — daftar model
//! LIVE dari custom endpoint (GET /models, OpenAI-compat + Ollama).
//! Tinggal di crate ini (bukan emora-core) karena butuh reqwest;
//! penyimpanan profile-nya di `emora_core::model_profiles`.
//!
//! Kandidat endpoint diprobe paralel, timeout 5 dtk/kandidat, key via
//! header (tidak pernah di URL), anti-SSRF via `assert_probe_allowed`.

use std::time::Duration;

use emora_core::model_profiles::assert_probe_allowed;
use serde_json::Value;

use crate::client::default_http_client;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomModel {
    pub id: String,
    pub name: String,
}

/// Parse satu respons probe (3 format JS). Murni, terpisah dari HTTP.
pub fn parse_custom_models(json: &Value) -> Vec<CustomModel> {
    // Format 1: OpenAI / Groq / Anthropic ({ data: [{id, name}] })
    if let Some(data) = json.get("data").and_then(Value::as_array) {
        let found: Vec<CustomModel> = data
            .iter()
            .filter_map(|m| {
                let id = m
                    .get("id")
                    .or_else(|| m.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let name = m
                    .get("name")
                    .or_else(|| m.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                valid(id).then(|| CustomModel {
                    id: id.to_string(),
                    name: name.to_string(),
                })
            })
            .take(200)
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    // Format 2: Ollama native ({ models: [{name|displayName|id|model}] })
    if let Some(models) = json.get("models").and_then(Value::as_array) {
        let found: Vec<CustomModel> = models
            .iter()
            .filter_map(|m| {
                let raw = ["name", "displayName", "id", "model"]
                    .iter()
                    .find_map(|k| m.get(k).and_then(Value::as_str))
                    .unwrap_or("");
                let clean = raw.strip_prefix("models/").unwrap_or(raw);
                valid(clean).then(|| CustomModel {
                    id: clean.to_string(),
                    name: clean.to_string(),
                })
            })
            .take(200)
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    // Format 3: array langsung (["llama3", ...] / [{id|name|model}])
    if let Some(arr) = json.as_array() {
        return arr
            .iter()
            .filter_map(|m| {
                let (id, name) = match m.as_str() {
                    Some(s) => (s, s),
                    None => {
                        let id = ["id", "name", "model"]
                            .iter()
                            .find_map(|k| m.get(k).and_then(Value::as_str))
                            .unwrap_or("");
                        let name = ["name", "id", "model"]
                            .iter()
                            .find_map(|k| m.get(k).and_then(Value::as_str))
                            .unwrap_or("");
                        (id, name)
                    }
                };
                valid(id).then(|| CustomModel {
                    id: id.to_string(),
                    name: name.to_string(),
                })
            })
            .take(200)
            .collect();
    }
    Vec::new()
}

fn valid(id: &str) -> bool {
    !id.is_empty() && id.chars().count() <= 200
}

/// Kandidat URL probe untuk sebuah base URL (urutan = prioritas JS).
pub fn probe_candidates(url: &str) -> Vec<String> {
    let clean = url.trim().trim_end_matches('/');
    let base = clean
        .strip_suffix("/v1")
        .or_else(|| clean.strip_suffix("/api"))
        .unwrap_or(clean)
        .trim_end_matches('/');
    vec![
        format!("{clean}/models"),
        format!("{base}/v1/models"),
        format!("{base}/api/tags"),
        format!("{base}/api/models"),
    ]
}

/// `fetchCustomModels(url, apiKey, compat)` — hasil kandidat pertama yang
/// non-kosong (urutan kandidat, bukan tercepat, seperti JS). URL kosong /
/// probe diblokir anti-SSRF → `[]`.
pub async fn fetch_custom_models(url: &str, api_key: &str, allow_lan: bool) -> Vec<CustomModel> {
    if url.is_empty() {
        return Vec::new();
    }
    let clean = url.trim().trim_end_matches('/');
    if assert_probe_allowed(clean, allow_lan).is_err() {
        return Vec::new();
    }
    let http = default_http_client();
    let candidates = probe_candidates(url);
    let mut handles = Vec::new();
    for (i, ep) in candidates.into_iter().enumerate() {
        let http = http.clone();
        let key = api_key.to_string();
        handles.push(tokio::spawn(async move {
            let mut req = http.get(&ep).timeout(Duration::from_secs(5));
            // Dua kandidat pertama bawa auth; /api/tags & /api/models tidak.
            if i < 2 && !key.is_empty() {
                req = req
                    .header("Authorization", format!("Bearer {key}"))
                    .header("x-api-key", &key)
                    .header("anthropic-version", "2023-06-01");
            }
            let Ok(res) = req.send().await else {
                return Vec::new();
            };
            if !res.status().is_success() {
                return Vec::new();
            }
            match res.json::<Value>().await {
                Ok(json) => parse_custom_models(&json),
                Err(_) => Vec::new(),
            }
        }));
    }
    for h in handles {
        if let Ok(found) = h.await {
            if !found.is_empty() {
                return found;
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_three_formats() {
        let openai =
            parse_custom_models(&json!({"data":[{"id":"gpt-4","name":"GPT 4"},{"id":""}]}));
        assert_eq!(openai.len(), 1);
        assert_eq!(openai[0].name, "GPT 4");
        let ollama =
            parse_custom_models(&json!({"models":[{"name":"models/llama3"},{"model":"qwen"}]}));
        assert_eq!(ollama[0].id, "llama3");
        assert_eq!(ollama[1].id, "qwen");
        let arr = parse_custom_models(&json!(["a", {"id":"b"}]));
        assert_eq!(arr.len(), 2);
        assert!(parse_custom_models(&json!({"lain":1})).is_empty());
    }

    #[test]
    fn candidates_strip_v1_and_api() {
        assert_eq!(
            probe_candidates("http://host:1234/v1/"),
            vec![
                "http://host:1234/v1/models",
                "http://host:1234/v1/models",
                "http://host:1234/api/tags",
                "http://host:1234/api/models",
            ]
        );
    }

    #[tokio::test]
    async fn blocked_lan_returns_empty_without_network() {
        assert!(fetch_custom_models("http://127.0.0.1:9/v1", "", false)
            .await
            .is_empty());
        assert!(fetch_custom_models("", "", false).await.is_empty());
    }
}
