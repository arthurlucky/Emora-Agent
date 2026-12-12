//! Provider configuration resolution — port of `provider/factory.js`,
//! `core/capabilities.js`, and each adapter's `createLLM` option handling.
//!
//! Two families exist in the JS and the difference is observable, so it is
//! preserved exactly:
//! - **Factory** (groq, gemini, openrouter, custom) via `buildChatOpenAI`:
//!   temperature from MODEL_TEMPERATURE (default 0.2), maxTokens from
//!   MODEL_MAX_TOKENS or the capability default, streaming from
//!   MODEL_STREAMING or capability, `parallel_tool_calls:false` unless the
//!   capability allows parallel, missing key → placeholder "no-key".
//! - **Direct** ChatOpenAI/ChatAnthropic (openai, deepseek, nvidia,
//!   ollama, huggingface, anthropic): hardcoded temperature/maxTokens per
//!   adapter (openai/anthropic honour MODEL_MAX_TOKENS), no MODEL_STREAMING
//!   handling, adapter-specific parallel_tool_calls.
//!
//! API-key precedence also differs per adapter (see `key_chain`).

use crate::env::Env;
use crate::error::{ProviderError, Result};
use crate::registry::{provider_meta, PROVIDERS};

/// Wire protocol family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    OpenAiCompatible,
    AnthropicMessages,
}

/// Options mirroring the JS `createLLM(tools, provider, opts)` opts bag.
#[derive(Debug, Clone, Default)]
pub struct CreateOptions {
    pub api_key: Option<String>,
    pub model: Option<String>,
    /// Custom endpoint URL (JS `url`, only the custom adapter reads it).
    pub url: Option<String>,
    /// Ollama host override (JS `ollamaHost`).
    pub ollama_host: Option<String>,
    /// HuggingFace dedicated endpoint (JS `customEndpoint`).
    pub custom_endpoint: Option<String>,
    /// Test/embedding hook with no JS equivalent: overrides the resolved
    /// base URL after all JS rules run. Lets offline tests point any
    /// provider at a local mock server.
    pub base_url_override: Option<String>,
}

impl CreateOptions {
    fn truthy(v: &Option<String>) -> Option<&str> {
        v.as_deref().filter(|s| !s.is_empty())
    }
    pub fn api_key(&self) -> Option<&str> {
        Self::truthy(&self.api_key)
    }
    pub fn model(&self) -> Option<&str> {
        Self::truthy(&self.model)
    }
}

/// Fully resolved provider configuration, ready to build a client.
/// `api_key` is redacted in Debug output.
#[derive(Clone)]
pub struct ResolvedProvider {
    pub key: String,
    /// Display label (custom honours CUSTOM_PROVIDER_NAME like its module).
    pub label: String,
    pub protocol: Protocol,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f64,
    pub max_tokens: i64,
    pub streaming: bool,
    /// `Some(false)` → send `parallel_tool_calls:false`; `None` → omit
    /// (JS only ever sets it to false, never true).
    pub parallel_tool_calls: Option<bool>,
    /// Whether bindTools passed `{toolChoice:"auto"}` (all but ollama).
    pub tool_choice_auto: bool,
    pub extra_headers: Vec<(String, String)>,
    /// Extra top-level body fields (ollama `keep_alive`).
    pub extra_body: Vec<(String, serde_json::Value)>,
}

impl std::fmt::Debug for ResolvedProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedProvider")
            .field("key", &self.key)
            .field("label", &self.label)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("streaming", &self.streaming)
            .field("parallel_tool_calls", &self.parallel_tool_calls)
            .finish()
    }
}

/// core/capabilities.js PROVIDER_CAPABILITIES row.
#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    /// None = "auto" (custom: honour CUSTOM_NO_PARALLEL_TOOLS).
    pub parallel_tools: Option<bool>,
    pub streaming: bool,
    pub default_max_tokens: i64,
    pub thinking_tag: bool,
}

pub fn get_capabilities(provider_key: &str) -> Capabilities {
    // (parallel, streaming, defaultMaxTokens, thinkingTag)
    let row = match provider_key.to_lowercase().as_str() {
        "groq" => (Some(false), true, 2048, false),
        "gemini" => (Some(true), false, 8192, false),
        "openrouter" => (Some(true), true, 4096, false),
        "nvidia" => (Some(true), true, 4096, false),
        "openai" => (Some(true), true, 4096, false),
        "deepseek" => (Some(true), true, 4096, true),
        "ollama" => (Some(false), true, 4096, true),
        "anthropic" => (Some(true), true, 4096, false),
        "huggingface" => (Some(false), true, 2048, false),
        "custom" => (None, true, 4096, true),
        _ => (Some(true), true, 4096, false),
    };
    Capabilities {
        parallel_tools: row.0,
        streaming: row.1,
        default_max_tokens: row.2,
        thinking_tag: row.3,
    }
}

/// Port of `shouldUseParallel()`.
pub fn should_use_parallel(env: &Env, provider_key: &str) -> bool {
    match get_capabilities(provider_key).parallel_tools {
        None => env.raw("CUSTOM_NO_PARALLEL_TOOLS") != Some("true"),
        Some(b) => b,
    }
}

/// Env names tried for the API key, in JS order, after `opts.apiKey`.
/// (Ollama ignores keys entirely; custom falls back to "custom".)
fn key_chain(key: &str) -> &'static [&'static str] {
    match key {
        // opts > MODEL_API > provider-specific
        "groq" => &["MODEL_API", "GROQ_API_KEY"],
        "gemini" => &["MODEL_API", "GEMINI_API_KEY"],
        "openrouter" => &["MODEL_API", "OPENROUTER_API_KEY"],
        "nvidia" => &["MODEL_API", "NVIDIA_API_KEY"],
        "openai" => &["MODEL_API", "OPENAI_API_KEY"],
        // opts > provider-specific > MODEL_API
        "anthropic" => &["ANTHROPIC_API_KEY", "MODEL_API"],
        "deepseek" => &["DEEPSEEK_API_KEY", "MODEL_API"],
        "huggingface" => &["HUGGINGFACE_API_KEY", "MODEL_API"],
        "custom" => &["MODEL_API"],
        _ => &[],
    }
}

fn resolve_key(env: &Env, key: &str, opts: &CreateOptions) -> Option<String> {
    opts.api_key()
        .map(str::to_string)
        .or_else(|| env.first_of(key_chain(key)).map(str::to_string))
}

/// factory.js `numEnv`: finite and > 0, else fallback.
fn num_env(env: &Env, name: &str, fallback: i64) -> i64 {
    let n = env.js_number(name);
    if n.is_finite() && n > 0.0 {
        n as i64
    } else {
        fallback
    }
}

/// Direct adapters: `Number(process.env.MODEL_MAX_TOKENS) || 2048`
/// (0/NaN → 2048; a negative value passes through, as in JS).
fn max_tokens_or_2048(env: &Env) -> i64 {
    let n = env.js_number("MODEL_MAX_TOKENS");
    if n == 0.0 || n.is_nan() {
        2048
    } else {
        n as i64
    }
}

/// Ollama host: OLLAMA_HOST > MODEL_URL > default, `/v1` suffix stripped.
pub fn ollama_host(env: &Env) -> String {
    let raw = env
        .first_of(&["OLLAMA_HOST", "MODEL_URL"])
        .unwrap_or("http://127.0.0.1:11434");
    strip_v1_suffix(raw)
}

fn strip_v1_suffix(raw: &str) -> String {
    // JS: raw.replace(/\/v1\/?$/, "").replace(/\/$/, "")
    let s = raw
        .strip_suffix("/v1/")
        .or_else(|| raw.strip_suffix("/v1"))
        .unwrap_or(raw);
    s.strip_suffix('/').unwrap_or(s).to_string()
}

/// Ollama OpenAI-compatible base URL (`getBaseURL()`).
pub fn ollama_base_url(env: &Env) -> String {
    format!("{}/v1", ollama_host(env))
}

/// Custom-endpoint presets (provider/customEndpoint PRESETS).
#[derive(Debug, Clone, Copy)]
pub struct CustomPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub url: &'static str,
    pub api_key: &'static str,
    pub no_parallel: Option<bool>,
    pub key_url: Option<&'static str>,
}

pub const CUSTOM_PRESETS: &[CustomPreset] = &[
    CustomPreset {
        id: "lmstudio",
        label: "LM Studio              — localhost:1234",
        url: "http://localhost:1234/v1",
        api_key: "lm-studio",
        no_parallel: Some(true),
        key_url: None,
    },
    CustomPreset {
        id: "localai",
        label: "LocalAI                — localhost:8080",
        url: "http://localhost:8080/v1",
        api_key: "localai",
        no_parallel: Some(true),
        key_url: None,
    },
    CustomPreset {
        id: "vllm",
        label: "vLLM                   — localhost:8000",
        url: "http://localhost:8000/v1",
        api_key: "vllm",
        no_parallel: Some(false),
        key_url: None,
    },
    CustomPreset {
        id: "togetherai",
        label: "Together AI            — api.together.xyz",
        url: "https://api.together.xyz/v1",
        api_key: "",
        no_parallel: Some(false),
        key_url: Some("https://www.together.ai"),
    },
    CustomPreset {
        id: "fireworks",
        label: "Fireworks AI           — api.fireworks.ai",
        url: "https://api.fireworks.ai/inference/v1",
        api_key: "",
        no_parallel: Some(false),
        key_url: Some("https://fireworks.ai"),
    },
    CustomPreset {
        id: "perplexity",
        label: "Perplexity             — api.perplexity.ai",
        url: "https://api.perplexity.ai",
        api_key: "",
        no_parallel: Some(true),
        key_url: Some("https://www.perplexity.ai/settings/api"),
    },
    CustomPreset {
        id: "manual",
        label: "Manual                 — isi URL sendiri",
        url: "",
        api_key: "",
        no_parallel: None,
        key_url: None,
    },
];

/// Resolve provider configuration exactly as the JS `createLLM` chain does.
/// `key` must already be lowercased by the caller where JS lowercases
/// (`create_llm` does); unknown keys error like `loadProviderModule`.
pub fn resolve_provider(env: &Env, key: &str, opts: &CreateOptions) -> Result<ResolvedProvider> {
    let meta = provider_meta(key).ok_or_else(|| {
        ProviderError::new(format!(
            "[provider] Provider tidak dikenal: \"{key}\"\nProvider yang tersedia: {}",
            PROVIDERS
                .iter()
                .map(|p| p.key)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;

    let model_from = |default: &str| -> String {
        opts.model()
            .map(str::to_string)
            .or_else(|| env.get("MODEL_NAME").map(str::to_string))
            .unwrap_or_else(|| default.to_string())
    };

    let mut r = ResolvedProvider {
        key: key.to_string(),
        label: meta.label.to_string(),
        protocol: Protocol::OpenAiCompatible,
        base_url: meta.base_url.unwrap_or("").to_string(),
        api_key: String::new(),
        model: model_from(meta.default_model),
        temperature: 0.2,
        max_tokens: 4096,
        streaming: false,
        parallel_tool_calls: None,
        tool_choice_auto: true,
        extra_headers: Vec::new(),
        extra_body: Vec::new(),
    };

    match key {
        // ── Factory family ──────────────────────────────────────────────
        "groq" | "gemini" | "openrouter" | "custom" => {
            if key == "custom" {
                r.label = env
                    .get("CUSTOM_PROVIDER_NAME")
                    .unwrap_or("Custom Endpoint")
                    .to_string();
                r.base_url = CreateOptions::truthy(&opts.url)
                    .map(str::to_string)
                    .or_else(|| env.get("MODEL_URL").map(str::to_string))
                    .ok_or_else(|| {
                        ProviderError::new(
                            "[provider:custom] MODEL_URL belum di-set di .env\n\
                             Isi dengan URL endpoint OpenAI-compatible server kamu.\n\
                             Contoh: MODEL_URL=http://localhost:1234/v1",
                        )
                    })?;
                // DEFAULT_MODEL = MODEL_NAME || "default" (already in model_from
                // via MODEL_NAME; the stored default is "default").
                r.api_key = resolve_key(env, key, opts).unwrap_or_else(|| "custom".to_string());
            } else {
                r.api_key = resolve_key(env, key, opts).unwrap_or_default();
            }
            if key == "openrouter" {
                r.extra_headers = vec![
                    (
                        "HTTP-Referer".to_string(),
                        "https://github.com/arthurlucky/Emora-Agent".to_string(),
                    ),
                    ("X-Title".to_string(), "EMORA Agent".to_string()),
                ];
            }
            apply_factory(env, key, &mut r);
        }
        // ── Direct family ───────────────────────────────────────────────
        "openai" => {
            r.api_key = require_key(env, key, opts)?;
            r.max_tokens = max_tokens_or_2048(env);
        }
        "deepseek" => {
            r.api_key = require_key(env, key, opts)?;
            // Legacy scrape-mode suffix is stripped from the chosen model.
            if let Some(stripped) = r.model.strip_suffix("-scrape") {
                r.model = stripped.to_string();
            }
            r.max_tokens = 4096;
        }
        "nvidia" => {
            r.api_key = require_key(env, key, opts)?;
            r.max_tokens = 4096;
            r.parallel_tool_calls = Some(false);
        }
        "ollama" => {
            // JS hardcodes apiKey "ollama" and ignores opts/env keys.
            r.api_key = "ollama".to_string();
            let host = match CreateOptions::truthy(&opts.ollama_host) {
                Some(h) => h.strip_suffix('/').unwrap_or(h).to_string(),
                None => ollama_host(env),
            };
            r.base_url = format!("{host}/v1");
            r.temperature = 0.1;
            r.max_tokens = 4096;
            r.tool_choice_auto = false; // bindTools(tools) without toolChoice
            r.extra_headers = vec![("X-Keep-Alive".to_string(), "5m".to_string())];
            r.extra_body = vec![(
                "keep_alive".to_string(),
                serde_json::Value::String("5m".to_string()),
            )];
        }
        "huggingface" => {
            r.api_key = resolve_key(env, key, opts).ok_or_else(|| {
                ProviderError::new(format!(
                    "[provider:huggingface] HUGGINGFACE_API_KEY belum di-set di .env\n\
                     Dapatkan token gratis di: {}",
                    meta.key_url.unwrap_or("")
                ))
            })?;
            let dedicated = CreateOptions::truthy(&opts.custom_endpoint)
                .map(str::to_string)
                .or_else(|| env.get("HUGGINGFACE_ENDPOINT_URL").map(str::to_string));
            if let Some(d) = dedicated {
                r.base_url = if d.ends_with("/v1") {
                    d
                } else {
                    format!("{}/v1", d.strip_suffix('/').unwrap_or(&d))
                };
                r.model = "tgi".to_string();
            }
            r.max_tokens = 2048;
            r.parallel_tool_calls = Some(false);
        }
        "anthropic" => {
            r.protocol = Protocol::AnthropicMessages;
            r.api_key = require_key(env, key, opts)?;
            r.max_tokens = max_tokens_or_2048(env);
            r.streaming = false;
        }
        _ => unreachable!("provider_meta checked above"),
    }

    if r.model.is_empty() {
        // factory.js guard (only reachable via an explicitly empty model
        // chain; defaults make this rare).
        return Err(ProviderError::new(format!(
            "[factory:{key}] model kosong. Set MODEL_NAME dulu."
        )));
    }
    if let Some(over) = CreateOptions::truthy(&opts.base_url_override) {
        r.base_url = over.to_string();
    }
    Ok(r)
}

/// factory.js `buildChatOpenAI` env/capability handling.
fn apply_factory(env: &Env, key: &str, r: &mut ResolvedProvider) {
    let cap = get_capabilities(key);
    r.max_tokens = num_env(env, "MODEL_MAX_TOKENS", cap.default_max_tokens);
    let t = env.js_number("MODEL_TEMPERATURE");
    // JS: Number.isFinite(Number(env)) ? Number(env) : 0.2 — note
    // MODEL_TEMPERATURE="" gives Number("")=0, i.e. temperature 0.
    r.temperature = if t.is_finite() { t } else { 0.2 };
    r.streaming = match env.raw("MODEL_STREAMING") {
        Some("true") => true,
        Some("false") => false,
        _ => cap.streaming,
    };
    if !should_use_parallel(env, key) {
        r.parallel_tool_calls = Some(false);
    }
    if r.api_key.is_empty() {
        r.api_key = "no-key".to_string(); // factory placeholder
    }
}

/// Direct-family adapters hand the key to the OpenAI/Anthropic SDK, which
/// throws at construction when it is missing. Mirror that as an error
/// instead of sending an unauthenticated request.
fn require_key(env: &Env, key: &str, opts: &CreateOptions) -> Result<String> {
    resolve_key(env, key, opts).ok_or_else(|| {
        let specific = key_chain(key)
            .iter()
            .find(|n| **n != "MODEL_API")
            .copied()
            .unwrap_or("MODEL_API");
        ProviderError::new(format!(
            "[provider:{key}] API key belum di-set. Isi {specific} atau MODEL_API di .env"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        Env::from_pairs(pairs.iter().copied())
    }
    fn opts() -> CreateOptions {
        CreateOptions::default()
    }

    #[test]
    fn key_precedence_differs_per_adapter() {
        // groq: MODEL_API beats GROQ_API_KEY; opts beats both.
        let e = env(&[("MODEL_API", "generic"), ("GROQ_API_KEY", "specific")]);
        assert_eq!(
            resolve_provider(&e, "groq", &opts()).unwrap().api_key,
            "generic"
        );
        let o = CreateOptions {
            api_key: Some("opt".into()),
            ..Default::default()
        };
        assert_eq!(resolve_provider(&e, "groq", &o).unwrap().api_key, "opt");
        // anthropic/deepseek/huggingface: specific beats MODEL_API.
        for (key, var) in [
            ("anthropic", "ANTHROPIC_API_KEY"),
            ("deepseek", "DEEPSEEK_API_KEY"),
            ("huggingface", "HUGGINGFACE_API_KEY"),
        ] {
            let e = env(&[("MODEL_API", "generic"), (var, "specific")]);
            assert_eq!(
                resolve_provider(&e, key, &opts()).unwrap().api_key,
                "specific",
                "{key}"
            );
        }
        // openai: MODEL_API first.
        let e = env(&[("MODEL_API", "generic"), ("OPENAI_API_KEY", "specific")]);
        assert_eq!(
            resolve_provider(&e, "openai", &opts()).unwrap().api_key,
            "generic"
        );
        // Empty string is falsy and skipped.
        let e = env(&[("MODEL_API", ""), ("GROQ_API_KEY", "specific")]);
        assert_eq!(
            resolve_provider(&e, "groq", &opts()).unwrap().api_key,
            "specific"
        );
    }

    #[test]
    fn factory_family_env_handling() {
        // Groq defaults: cap maxTokens 2048, streaming true, parallel off.
        let r = resolve_provider(&env(&[]), "groq", &opts()).unwrap();
        assert_eq!(r.model, "llama-3.1-8b-instant");
        assert_eq!(r.max_tokens, 2048);
        assert!(r.streaming);
        assert_eq!(r.parallel_tool_calls, Some(false));
        assert_eq!(r.api_key, "no-key");
        assert_eq!(r.temperature, 0.2);
        // Gemini: streaming off by capability, parallel allowed, 8192.
        let r = resolve_provider(&env(&[]), "gemini", &opts()).unwrap();
        assert!(!r.streaming);
        assert_eq!(r.parallel_tool_calls, None);
        assert_eq!(r.max_tokens, 8192);
        // Env overrides.
        let e = env(&[
            ("MODEL_TEMPERATURE", "0.7"),
            ("MODEL_MAX_TOKENS", "123"),
            ("MODEL_STREAMING", "true"),
            ("MODEL_NAME", "custom-model"),
        ]);
        let r = resolve_provider(&e, "gemini", &opts()).unwrap();
        assert_eq!(r.temperature, 0.7);
        assert_eq!(r.max_tokens, 123);
        assert!(r.streaming);
        assert_eq!(r.model, "custom-model");
        // JS quirk: MODEL_TEMPERATURE="" → Number("")=0.
        let r = resolve_provider(&env(&[("MODEL_TEMPERATURE", "")]), "groq", &opts()).unwrap();
        assert_eq!(r.temperature, 0.0);
        // numEnv: non-positive max tokens falls back to capability default.
        let r = resolve_provider(&env(&[("MODEL_MAX_TOKENS", "0")]), "groq", &opts()).unwrap();
        assert_eq!(r.max_tokens, 2048);
        // OpenRouter extra headers.
        let r = resolve_provider(&env(&[]), "openrouter", &opts()).unwrap();
        assert!(r.extra_headers.iter().any(|(k, _)| k == "HTTP-Referer"));
        assert!(r
            .extra_headers
            .iter()
            .any(|(k, v)| k == "X-Title" && v == "EMORA Agent"));
    }

    #[test]
    fn direct_family_hardcoded_settings() {
        let e = env(&[
            ("MODEL_API", "k"),
            ("MODEL_TEMPERATURE", "0.9"),
            ("MODEL_STREAMING", "true"),
        ]);
        // Direct adapters ignore MODEL_TEMPERATURE / MODEL_STREAMING.
        let r = resolve_provider(&e, "nvidia", &opts()).unwrap();
        assert_eq!(r.temperature, 0.2);
        assert!(!r.streaming);
        assert_eq!(r.max_tokens, 4096);
        assert_eq!(r.parallel_tool_calls, Some(false));
        // OpenAI honours MODEL_MAX_TOKENS via Number(...)||2048.
        let e2 = env(&[("MODEL_API", "k"), ("MODEL_MAX_TOKENS", "999")]);
        assert_eq!(
            resolve_provider(&e2, "openai", &opts()).unwrap().max_tokens,
            999
        );
        assert_eq!(
            resolve_provider(&e, "openai", &opts()).unwrap().max_tokens,
            2048
        );
        // DeepSeek strips -scrape and fixes maxTokens 4096.
        let e3 = env(&[
            ("MODEL_API", "k"),
            ("MODEL_NAME", "deepseek-chat-scrape"),
            ("MODEL_MAX_TOKENS", "999"),
        ]);
        let r = resolve_provider(&e3, "deepseek", &opts()).unwrap();
        assert_eq!(r.model, "deepseek-chat");
        assert_eq!(r.max_tokens, 4096);
        // Missing key errors for direct family (SDK construction throw).
        assert!(resolve_provider(&env(&[]), "openai", &opts()).is_err());
        assert!(resolve_provider(&env(&[]), "anthropic", &opts()).is_err());
        let err = resolve_provider(&env(&[]), "huggingface", &opts()).unwrap_err();
        assert!(err.message.contains("HUGGINGFACE_API_KEY belum di-set"));
    }

    #[test]
    fn ollama_host_and_quirks() {
        let r = resolve_provider(&env(&[]), "ollama", &opts()).unwrap();
        assert_eq!(r.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(r.api_key, "ollama");
        assert_eq!(r.temperature, 0.1);
        assert!(!r.tool_choice_auto);
        assert_eq!(r.extra_body[0].0, "keep_alive");
        // OLLAMA_HOST beats MODEL_URL; /v1 suffix stripped.
        let e = env(&[
            ("OLLAMA_HOST", "http://host:11434/v1/"),
            ("MODEL_URL", "http://other:1/v1"),
        ]);
        assert_eq!(ollama_host(&e), "http://host:11434");
        let e = env(&[("MODEL_URL", "http://other:11434/v1")]);
        assert_eq!(ollama_base_url(&e), "http://other:11434/v1");
        // opts.ollamaHost wins, trailing slash stripped (but not /v1 — JS quirk).
        let o = CreateOptions {
            ollama_host: Some("http://x:11434/".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_provider(&env(&[]), "ollama", &o).unwrap().base_url,
            "http://x:11434/v1"
        );
    }

    #[test]
    fn custom_requires_model_url() {
        let err = resolve_provider(&env(&[]), "custom", &opts()).unwrap_err();
        assert!(err.message.contains("MODEL_URL belum di-set"));
        let e = env(&[("MODEL_URL", "http://localhost:1234/v1")]);
        let r = resolve_provider(&e, "custom", &opts()).unwrap();
        assert_eq!(r.api_key, "custom");
        assert_eq!(r.model, "default");
        assert_eq!(r.parallel_tool_calls, None); // auto → parallel allowed
        let e = env(&[
            ("MODEL_URL", "http://localhost:1234/v1"),
            ("CUSTOM_NO_PARALLEL_TOOLS", "true"),
            ("CUSTOM_PROVIDER_NAME", "LM Studio"),
        ]);
        let r = resolve_provider(&e, "custom", &opts()).unwrap();
        assert_eq!(r.parallel_tool_calls, Some(false));
        assert_eq!(r.label, "LM Studio");
        // opts.url beats MODEL_URL.
        let o = CreateOptions {
            url: Some("http://opt:1/v1".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_provider(&e, "custom", &o).unwrap().base_url,
            "http://opt:1/v1"
        );
    }

    #[test]
    fn huggingface_dedicated_endpoint() {
        let e = env(&[
            ("HUGGINGFACE_API_KEY", "k"),
            (
                "HUGGINGFACE_ENDPOINT_URL",
                "https://xyz.endpoints.huggingface.cloud",
            ),
        ]);
        let r = resolve_provider(&e, "huggingface", &opts()).unwrap();
        assert_eq!(r.base_url, "https://xyz.endpoints.huggingface.cloud/v1");
        assert_eq!(r.model, "tgi");
        let e = env(&[
            ("HUGGINGFACE_API_KEY", "k"),
            ("HUGGINGFACE_ENDPOINT_URL", "https://xyz.cloud/v1"),
        ]);
        assert_eq!(
            resolve_provider(&e, "huggingface", &opts())
                .unwrap()
                .base_url,
            "https://xyz.cloud/v1"
        );
        let r = resolve_provider(
            &env(&[("HUGGINGFACE_API_KEY", "k")]),
            "huggingface",
            &opts(),
        )
        .unwrap();
        assert_eq!(r.base_url, "https://api-inference.huggingface.co/v1");
        assert_eq!(r.parallel_tool_calls, Some(false));
        assert_eq!(r.max_tokens, 2048);
    }

    #[test]
    fn unknown_provider_error_lists_providers() {
        let err = resolve_provider(&env(&[]), "mistral", &opts()).unwrap_err();
        assert!(err.message.contains("Provider tidak dikenal: \"mistral\""));
        assert!(err.message.contains("groq, gemini, openrouter"));
    }
}
