//! Live model listing — port of `getProviderModels()` (provider/index.js),
//! Ollama `scanModels()`, and OpenRouter `fetchModels()` with its 24h
//! `.emora/or_models.json` cache.
//!
//! JS fallback behaviour is preserved: any live-scan failure (network,
//! non-2xx, empty list) falls back to the hardcoded MODELS; an unknown
//! provider yields an empty list. Labels keep the JS padding + tag format
//! (`[LOKAL]`, `[FREE]`/`[PAID]`, `[LIVE]`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::client::default_http_client;
use crate::env::Env;
use crate::error::{ProviderError, Result};
use crate::registry::provider_meta;
use crate::resolve::ollama_host;

/// One row of `getProviderModels()` output (`{id, label}` in JS; the
/// hardcoded fallback rows also carry context/tier when defined).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderModel {
    pub id: String,
    pub label: String,
    pub context: Option<u64>,
    pub tier: Option<String>,
}

fn hardcoded(key: &str) -> Vec<ProviderModel> {
    match provider_meta(key) {
        Some(meta) => meta
            .models
            .iter()
            .map(|m| ProviderModel {
                id: m.id.to_string(),
                label: m.label.to_string(),
                context: m.context,
                tier: m.tier.map(str::to_string),
            })
            .collect(),
        None => Vec::new(),
    }
}

fn pad(s: &str, width: usize) -> String {
    // JS String.padEnd counts UTF-16 units; model ids are ASCII in practice.
    if s.len() >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - s.len()))
    }
}

/// Ollama `scanModels()`: GET {host}/api/tags (3s timeout), model names.
/// Any failure → empty vec.
pub async fn scan_ollama_models(env: &Env, http: &reqwest::Client) -> Vec<String> {
    let url = format!("{}/api/tags", ollama_host(env));
    let Ok(res) = http
        .get(&url)
        .timeout(Duration::from_millis(3000))
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(v) = res.json::<Value>().await else {
        return Vec::new();
    };
    v.get("models")
        .and_then(|m| m.as_array())
        .map(|models| {
            models
                .iter()
                .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// One OpenRouter live model (`fetchModels` row shape).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenRouterModel {
    pub id: String,
    pub name: String,
    pub context: u64,
    pub free: bool,
    /// Parameter size parsed from the id ("8b", "1.5"), JS `params`.
    pub params: Option<String>,
}

fn parse_openrouter_models(v: &Value) -> Vec<OpenRouterModel> {
    let Some(data) = v.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_string();
            Some(OpenRouterModel {
                name: m
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or(&id)
                    .to_string(),
                context: m
                    .get("context_length")
                    .and_then(|c| c.as_u64())
                    .unwrap_or(0),
                // pricing.prompt is a string USD/token; "0" = free.
                free: m
                    .get("pricing")
                    .and_then(|p| p.get("prompt"))
                    .map(|p| match p {
                        Value::String(s) => s == "0",
                        Value::Number(n) => n.as_f64() == Some(0.0),
                        _ => false,
                    })
                    .unwrap_or(false),
                params: parse_params(&id),
                id,
            })
        })
        .collect()
}

/// JS `m.id.match(/[-_](\d+(?:\.\d+)?)b\b/i)?.[1]`.
fn parse_params(id: &str) -> Option<String> {
    let lower = id.to_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' || bytes[i] == b'_' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                j += 1;
            }
            if j > start
                && j < bytes.len()
                && bytes[j] == b'b'
                && bytes
                    .get(j + 1)
                    .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
            {
                let num = &lower[start..j];
                // \d+(\.\d+)? — reject trailing/leading dot forms.
                if num.chars().next().is_some_and(|c| c.is_ascii_digit())
                    && num.chars().last().is_some_and(|c| c.is_ascii_digit())
                {
                    return Some(num.to_string());
                }
            }
        }
        i += 1;
    }
    None
}

/// OpenRouter `fetchModels({force})`: 24h file cache at
/// `{cache_dir}/.emora/or_models.json` (JS: cwd-relative `.emora/…`),
/// else GET {base}/models with HTTP-Referer, 10s timeout. Throws on
/// HTTP failure so the caller falls back to hardcoded MODELS.
/// `base_url` is injectable for offline tests.
pub async fn fetch_openrouter_models(
    http: &reqwest::Client,
    base_url: &str,
    cache_dir: &Path,
    force: bool,
) -> Result<Vec<OpenRouterModel>> {
    let cache_file: PathBuf = cache_dir.join(".emora").join("or_models.json");
    if !force {
        if let Ok(raw) = std::fs::read_to_string(&cache_file) {
            if let Ok(cached) = serde_json::from_str::<Value>(&raw) {
                let ts = cached.get("ts").and_then(|t| t.as_i64()).unwrap_or(0);
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                if now_ms - ts < 24 * 60 * 60 * 1000 {
                    if let Some(models) = cached.get("models") {
                        // Cached rows are already in fetchModels shape.
                        return Ok(models
                            .as_array()
                            .map(|rows| {
                                rows.iter()
                                    .filter_map(|m| {
                                        Some(OpenRouterModel {
                                            id: m.get("id")?.as_str()?.to_string(),
                                            name: m
                                                .get("name")
                                                .and_then(|n| n.as_str())
                                                .unwrap_or("")
                                                .to_string(),
                                            context: m
                                                .get("context")
                                                .and_then(|c| c.as_u64())
                                                .unwrap_or(0),
                                            free: m
                                                .get("free")
                                                .and_then(|f| f.as_bool())
                                                .unwrap_or(false),
                                            params: m
                                                .get("params")
                                                .and_then(|p| p.as_str())
                                                .map(str::to_string),
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default());
                    }
                }
            }
        }
    }

    let res = http
        .get(format!("{}/models", base_url.trim_end_matches('/')))
        .header("HTTP-Referer", "https://github.com/arthurlucky/Emora-Agent")
        .timeout(Duration::from_millis(10_000))
        .send()
        .await?;
    let status = res.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(ProviderError::http(
            status,
            format!("OpenRouter API {status}"),
            None,
        ));
    }
    let v: Value = res.json().await?;
    let models = parse_openrouter_models(&v);

    // Best-effort cache write, like the JS (mkdir + write, errors ignored
    // there by virtue of being after the fetch; here explicitly).
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let cache = serde_json::json!({
        "ts": now_ms,
        "models": models.iter().map(|m| serde_json::json!({
            "id": m.id, "name": m.name, "context": m.context,
            "free": m.free, "params": m.params,
        })).collect::<Vec<_>>(),
    });
    if let Some(parent) = cache_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&cache_file, cache.to_string());
    Ok(models)
}

/// Port of `getProviderModels(providerKey, apiKeyOverride?)`.
/// `cache_dir` anchors the OpenRouter cache (JS: process cwd).
pub async fn get_provider_models(
    env: &Env,
    provider_key: &str,
    api_key_override: Option<&str>,
    cache_dir: &Path,
) -> Vec<ProviderModel> {
    let http = default_http_client();
    get_provider_models_with(env, provider_key, api_key_override, cache_dir, &http, None).await
}

/// Same, with injectable HTTP client and base-URL override for tests.
pub async fn get_provider_models_with(
    env: &Env,
    provider_key: &str,
    api_key_override: Option<&str>,
    cache_dir: &Path,
    http: &reqwest::Client,
    base_url_override: Option<&str>,
) -> Vec<ProviderModel> {
    let Some(meta) = provider_meta(provider_key) else {
        return Vec::new(); // JS: loadProviderModule throws → []
    };
    let api_key = api_key_override
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .or_else(|| {
            env.first_of(&[
                "MODEL_API",
                &format!("{}_API_KEY", provider_key.to_uppercase()),
            ])
            .map(str::to_string)
        })
        .unwrap_or_default();

    // 1. Ollama live scan (/api/tags)
    if provider_key == "ollama" {
        let live = scan_ollama_models(env, http).await;
        if !live.is_empty() {
            return live
                .into_iter()
                .map(|m| ProviderModel {
                    label: format!("{} [LOKAL]", pad(&m, 28)),
                    id: m,
                    context: None,
                    tier: None,
                })
                .collect();
        }
    }

    // 2. OpenRouter custom fetchModels (force: true, as JS calls it)
    if provider_key == "openrouter" {
        let base = base_url_override
            .map(str::to_string)
            .unwrap_or_else(|| meta.base_url.unwrap_or("").to_string());
        if let Ok(live) = fetch_openrouter_models(http, &base, cache_dir, true).await {
            if !live.is_empty() {
                return live
                    .into_iter()
                    .map(|m| ProviderModel {
                        label: format!(
                            "{} [{}]",
                            pad(&m.id, 38),
                            if m.free { "FREE" } else { "PAID" }
                        ),
                        id: m.id,
                        context: Some(m.context),
                        tier: None,
                    })
                    .collect();
            }
        }
    }

    // 3. Generic OpenAI-compatible /models scan. JS base is mod.BASE_URL
    // (absent for huggingface/ollama → skipped) or MODEL_URL for custom.
    let base_url = base_url_override.map(str::to_string).or_else(|| {
        if provider_key == "custom" {
            env.get("MODEL_URL").map(str::to_string)
        } else if meta.exports_base_url {
            meta.base_url.map(str::to_string)
        } else {
            None
        }
    });
    if let Some(base) = base_url {
        // JS: `${baseUrl.replace(/\/$/, "")}/models` — one trailing slash.
        let url = format!("{}/models", base.strip_suffix('/').unwrap_or(&base));
        let mut req = http.get(&url).timeout(Duration::from_millis(5000));
        if !api_key.is_empty() {
            req = req.header("authorization", format!("Bearer {api_key}"));
        }
        if provider_key == "openrouter" {
            req = req.header("HTTP-Referer", "https://github.com/arthurlucky/Emora-Agent");
        }
        if let Ok(res) = req.send().await {
            if res.status().is_success() {
                if let Ok(v) = res.json::<Value>().await {
                    let live_data = v
                        .get("data")
                        .or_else(|| v.get("models"))
                        .and_then(|d| d.as_array());
                    if let Some(rows) = live_data {
                        if !rows.is_empty() {
                            let models: Vec<ProviderModel> = rows
                                .iter()
                                .filter_map(|m| {
                                    let id = m
                                        .get("id")
                                        .or_else(|| m.get("name"))
                                        .and_then(|i| i.as_str())?;
                                    Some(ProviderModel {
                                        label: format!("{} [LIVE]", pad(id, 34)),
                                        id: id.to_string(),
                                        context: None,
                                        tier: None,
                                    })
                                })
                                .collect();
                            if !models.is_empty() {
                                return models;
                            }
                        }
                    }
                }
            }
        }
    }

    // Fallback: hardcoded MODELS / KNOWN_MODELS.
    hardcoded(provider_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openrouter_parse_and_params() {
        let v: Value = serde_json::from_str(
            r#"{"data":[
                {"id":"meta-llama/llama-3.3-70b-instruct:free","name":"Llama 3.3 70B","context_length":65536,"pricing":{"prompt":"0"}},
                {"id":"openai/gpt-4o","context_length":128000,"pricing":{"prompt":"0.0000025"}},
                {"id":"qwen/qwen2.5-1.5b-instruct","pricing":{}}
            ]}"#,
        )
        .unwrap();
        let models = parse_openrouter_models(&v);
        assert_eq!(models.len(), 3);
        assert!(models[0].free);
        assert_eq!(models[0].params.as_deref(), Some("70"));
        assert!(!models[1].free);
        assert_eq!(models[1].name, "openai/gpt-4o"); // name falls back to id
        assert_eq!(models[2].params.as_deref(), Some("1.5"));
        assert_eq!(parse_params("google/gemini-2.0-flash-exp:free"), None);
    }

    #[test]
    fn pad_matches_js_padend() {
        assert_eq!(pad("abc", 6), "abc   ");
        assert_eq!(pad("abcdefg", 6), "abcdefg");
    }
}
