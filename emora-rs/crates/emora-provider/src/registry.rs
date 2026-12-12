//! Provider registry — port of `provider/index.js` (PROVIDERS) plus each
//! adapter module's MODELS / DEFAULT_MODEL / BASE_URL / KEY_URL constants.
//! Generated from the JS sources; keep in sync manually when they change.
//!
//! Note the JS divergences preserved here: registry tier for deepseek is
//! "free" while its module says "paid"; huggingface exports BASE_URL_PUBLIC
//! (not BASE_URL) and ollama/custom export no BASE_URL, which matters for
//! `getProviderModels`' generic /models scan.

use crate::env::Env;

/// One hardcoded model entry (`MODELS` / `KNOWN_MODELS` in JS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub context: Option<u64>,
    pub tier: Option<&'static str>,
}

/// Static metadata for one provider.
#[derive(Debug, Clone, Copy)]
pub struct ProviderMeta {
    pub key: &'static str,
    pub label: &'static str,
    pub tier: &'static str,
    /// JS `type`: "standard" or "async" (anthropic lazy-loads its SDK).
    pub kind: &'static str,
    pub install_hint: Option<&'static str>,
    /// Adapter BASE_URL (huggingface: BASE_URL_PUBLIC). None for
    /// ollama (host-derived) and custom (MODEL_URL).
    pub base_url: Option<&'static str>,
    /// Whether the JS module exports BASE_URL (drives the generic
    /// /models scan in getProviderModels; false for huggingface/ollama).
    pub exports_base_url: bool,
    pub key_url: Option<&'static str>,
    /// Adapter DEFAULT_MODEL. Custom's JS default is `MODEL_NAME || "default"`,
    /// resolved against env in `get_default_model`; stored here as "default".
    pub default_model: &'static str,
    pub models: &'static [ModelInfo],
}

const GROQ_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "llama-3.1-8b-instant",
        label: "llama-3.1-8b-instant       — Tercepat, respons <1 detik (recommended)",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "llama-3.3-70b-versatile",
        label: "llama-3.3-70b-versatile    — Terbaik untuk agent 70B",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "llama3-8b-8192",
        label: "llama3-8b-8192              — Llama 3 8B standar",
        context: Some(8192),
        tier: Some("free"),
    },
    ModelInfo {
        id: "llama3-70b-8192",
        label: "llama3-70b-8192             — Llama 3 70B standar",
        context: Some(8192),
        tier: Some("free"),
    },
    ModelInfo {
        id: "gemma2-9b-it",
        label: "gemma2-9b-it               — Google Gemma 2, ringan",
        context: Some(8192),
        tier: Some("free"),
    },
    ModelInfo {
        id: "mixtral-8x7b-32768",
        label: "mixtral-8x7b-32768         — Konteks 32K, bagus untuk dokumen panjang",
        context: Some(32768),
        tier: Some("free"),
    },
    ModelInfo {
        id: "deepseek-r1-distill-llama-70b",
        label: "deepseek-r1-distill-70b    — Reasoning model (thinking)",
        context: Some(128000),
        tier: Some("free"),
    },
];

const GEMINI_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "gemini-2.0-flash",
        label: "gemini-2.0-flash           — Recommended, cepat & pintar",
        context: Some(1048576),
        tier: Some("free"),
    },
    ModelInfo {
        id: "gemini-2.0-flash-lite",
        label: "gemini-2.0-flash-lite      — Paling hemat kuota",
        context: Some(1048576),
        tier: Some("free"),
    },
    ModelInfo {
        id: "gemini-2.0-flash-thinking-exp",
        label: "gemini-2.0-flash-thinking  — Reasoning / thinking mode",
        context: Some(1048576),
        tier: Some("free"),
    },
    ModelInfo {
        id: "gemini-1.5-pro",
        label: "gemini-1.5-pro             — Konteks 2M token, powerful",
        context: Some(2097152),
        tier: Some("free"),
    },
    ModelInfo {
        id: "gemini-1.5-flash",
        label: "gemini-1.5-flash           — Balance speed/quality",
        context: Some(1048576),
        tier: Some("free"),
    },
    ModelInfo {
        id: "gemini-1.5-flash-8b",
        label: "gemini-1.5-flash-8b        — Paling ringan",
        context: Some(1048576),
        tier: Some("free"),
    },
    ModelInfo {
        id: "gemini-2.5-pro-preview-06-05",
        label: "gemini-2.5-pro             — Terbaru & terpintar (preview)",
        context: Some(2097152),
        tier: Some("paid"),
    },
];

const OPENROUTER_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "google/gemini-2.0-flash-exp:free",
        label: "Gemini 2.0 Flash (free)    — Recommended gratis, tool calling bagus",
        context: Some(1048576),
        tier: Some("free"),
    },
    ModelInfo {
        id: "meta-llama/llama-3.3-70b-instruct:free",
        label: "Llama 3.3 70B (free)       — Meta, kuat untuk agent",
        context: Some(65536),
        tier: Some("free"),
    },
    ModelInfo {
        id: "deepseek/deepseek-r1:free",
        label: "DeepSeek R1 (free)         — Reasoning model terbaik",
        context: Some(163840),
        tier: Some("free"),
    },
    ModelInfo {
        id: "deepseek/deepseek-chat-v3-0324:free",
        label: "DeepSeek V3 (free)         — General purpose, powerful",
        context: Some(65536),
        tier: Some("free"),
    },
    ModelInfo {
        id: "mistralai/mistral-7b-instruct:free",
        label: "Mistral 7B (free)          — Cepat, ringan",
        context: Some(32768),
        tier: Some("free"),
    },
    ModelInfo {
        id: "qwen/qwen3-235b-a22b:free",
        label: "Qwen3 235B (free)          — MoE terbesar yang gratis",
        context: Some(40960),
        tier: Some("free"),
    },
    ModelInfo {
        id: "microsoft/phi-4-reasoning:free",
        label: "Phi-4 Reasoning (free)     — Microsoft, ringan+reasoning",
        context: Some(16384),
        tier: Some("free"),
    },
    ModelInfo {
        id: "anthropic/claude-sonnet-4-5",
        label: "Claude Sonnet 4.5          — Terbaik untuk agent [BAYAR]",
        context: Some(200000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "openai/gpt-4o",
        label: "GPT-4o                     — OpenAI flagship [BAYAR]",
        context: Some(128000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "google/gemini-2.5-pro-preview",
        label: "Gemini 2.5 Pro             — Terpintar dari Google [BAYAR]",
        context: Some(2097152),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "x-ai/grok-3-mini-beta",
        label: "Grok 3 Mini                — xAI, reasoning ringan [BAYAR]",
        context: Some(131072),
        tier: Some("paid"),
    },
];

const NVIDIA_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "meta/llama-3.1-70b-instruct",
        label: "Llama 3.1 70B Instruct     — Default, terbaik untuk agent",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "meta/llama-3.1-8b-instruct",
        label: "Llama 3.1 8B Instruct      — Cepat, ringan",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "meta/llama-3.3-70b-instruct",
        label: "Llama 3.3 70B Instruct     — Terbaru dari Meta",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "meta/llama-3.2-3b-instruct",
        label: "Llama 3.2 3B Instruct      — Paling ringan",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "mistralai/mixtral-8x7b-instruct-v0.1",
        label: "Mixtral 8x7B Instruct      — MoE, bagus untuk coding",
        context: Some(32768),
        tier: Some("free"),
    },
    ModelInfo {
        id: "mistralai/mistral-7b-instruct-v0.3",
        label: "Mistral 7B Instruct v0.3   — Tool calling support",
        context: Some(32768),
        tier: Some("free"),
    },
    ModelInfo {
        id: "microsoft/phi-3-medium-128k-instruct",
        label: "Phi-3 Medium 128K          — Microsoft, konteks panjang",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "google/gemma-7b",
        label: "Gemma 7B                   — Google open model",
        context: Some(8192),
        tier: Some("free"),
    },
    ModelInfo {
        id: "nvidia/llama-3.1-nemotron-70b-instruct",
        label: "Nemotron 70B               — NVIDIA fine-tune, kuat",
        context: Some(128000),
        tier: Some("free"),
    },
    ModelInfo {
        id: "deepseek-ai/deepseek-r1",
        label: "DeepSeek R1                — Reasoning model",
        context: Some(163840),
        tier: Some("free"),
    },
];

const OPENAI_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "gpt-4o-mini",
        label: "gpt-4o-mini            — Recommended, hemat & pintar",
        context: Some(128000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "gpt-4o",
        label: "gpt-4o                 — Flagship, paling powerful",
        context: Some(128000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "gpt-4-turbo",
        label: "gpt-4-turbo            — Konteks 128K",
        context: Some(128000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "gpt-3.5-turbo",
        label: "gpt-3.5-turbo          — Termurah",
        context: Some(16385),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "o1-mini",
        label: "o1-mini                — Reasoning ringan",
        context: Some(128000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "o3-mini",
        label: "o3-mini                — Reasoning terbaru",
        context: Some(200000),
        tier: Some("paid"),
    },
];

const DEEPSEEK_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "deepseek-chat",
        label: "DeepSeek V3 (API resmi)  — tool calling OK, sangat murah",
        context: Some(65536),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "deepseek-reasoner",
        label: "DeepSeek R1 (API resmi) — reasoning kuat, tanpa tool calling",
        context: Some(65536),
        tier: Some("paid"),
    },
];

const OLLAMA_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "qwen2.5:0.5b",
        label: "qwen2.5:0.5b           — Ultra ringan, tool calling OK",
        context: Some(32768),
        tier: None,
    },
    ModelInfo {
        id: "qwen2.5:1.5b",
        label: "qwen2.5:1.5b           — Ringan, tool calling OK",
        context: Some(32768),
        tier: None,
    },
    ModelInfo {
        id: "qwen2.5:3b",
        label: "qwen2.5:3b             — Cepat & akurat",
        context: Some(32768),
        tier: None,
    },
    ModelInfo {
        id: "qwen2.5:7b",
        label: "qwen2.5:7b             — Bagus untuk coding",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "qwen2.5:14b",
        label: "qwen2.5:14b            — Lebih powerful",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "qwen2:0.5b",
        label: "qwen2:0.5b             — Qwen2 0.5B (Ollama v0.3+ / Jinja)",
        context: Some(32768),
        tier: None,
    },
    ModelInfo {
        id: "qwen2:1.5b",
        label: "qwen2:1.5b             — Qwen2 1.5B",
        context: Some(32768),
        tier: None,
    },
    ModelInfo {
        id: "qwen2:7b",
        label: "qwen2:7b               — Qwen2 7B",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "llama3.2:3b",
        label: "llama3.2:3b            — Paling ringan, tool calling OK",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "llama3.2:1b",
        label: "llama3.2:1b            — Ultra ringan",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "llama3.1:8b",
        label: "llama3.1:8b            — Balance terbaik",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "llama3.1:70b",
        label: "llama3.1:70b           — Butuh GPU kuat / RAM 48GB+",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "mistral:7b",
        label: "mistral:7b             — Stabil, tool calling support",
        context: Some(32768),
        tier: None,
    },
    ModelInfo {
        id: "mistral-nemo:12b",
        label: "mistral-nemo:12b       — Nemo, context 128K",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "deepseek-r1:7b",
        label: "deepseek-r1:7b         — Reasoning lokal",
        context: Some(128000),
        tier: None,
    },
    ModelInfo {
        id: "gemma2:9b",
        label: "gemma2:9b              — Google Gemma 2",
        context: Some(8192),
        tier: None,
    },
    ModelInfo {
        id: "phi4:14b",
        label: "phi4:14b               — Microsoft Phi-4",
        context: Some(16384),
        tier: None,
    },
];

const ANTHROPIC_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "claude-opus-4-5",
        label: "claude-opus-4-5           — Paling cerdas, lambat & mahal",
        context: Some(200000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "claude-sonnet-4-5",
        label: "claude-sonnet-4-5         — Recommended: balance terbaik",
        context: Some(200000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "claude-haiku-4-5",
        label: "claude-haiku-4-5          — Tercepat & termurah",
        context: Some(200000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "claude-3-5-sonnet-20241022",
        label: "claude-3-5-sonnet-20241022 — Stable release Sonnet 3.5",
        context: Some(200000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "claude-3-5-haiku-20241022",
        label: "claude-3-5-haiku-20241022 — Stable Haiku 3.5",
        context: Some(200000),
        tier: Some("paid"),
    },
    ModelInfo {
        id: "claude-3-haiku-20240307",
        label: "claude-3-haiku-20240307   — Hemat banget (Claude 3)",
        context: Some(200000),
        tier: Some("paid"),
    },
];

const HUGGINGFACE_MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "meta-llama/Meta-Llama-3.1-8B-Instruct",
        label: "Llama 3.1 8B Instruct   — Gratis, paling stabil untuk tool calling",
        context: None,
        tier: Some("free"),
    },
    ModelInfo {
        id: "mistralai/Mistral-7B-Instruct-v0.3",
        label: "Mistral 7B Instruct v0.3 — Gratis, tool calling OK",
        context: None,
        tier: Some("free"),
    },
    ModelInfo {
        id: "Qwen/Qwen2.5-72B-Instruct",
        label: "Qwen 2.5 72B Instruct   — Butuh HF Pro",
        context: None,
        tier: Some("pro"),
    },
    ModelInfo {
        id: "meta-llama/Meta-Llama-3.1-70B-Instruct",
        label: "Llama 3.1 70B Instruct  — Butuh HF Pro, paling powerful",
        context: None,
        tier: Some("pro"),
    },
    ModelInfo {
        id: "microsoft/Phi-3.5-mini-instruct",
        label: "Phi-3.5 Mini            — Gratis, ringan",
        context: None,
        tier: Some("free"),
    },
    ModelInfo {
        id: "custom",
        label: "Custom Dedicated Endpoint",
        context: None,
        tier: Some("custom"),
    },
];

const CUSTOM_MODELS: &[ModelInfo] = &[];

/// All providers, in `PROVIDERS` declaration order.
pub const PROVIDERS: &[ProviderMeta] = &[
    ProviderMeta {
        key: "groq",
        label: "Groq",
        tier: "free",
        kind: "standard",
        install_hint: None,
        base_url: Some("https://api.groq.com/openai/v1"),
        exports_base_url: true,
        key_url: Some("https://console.groq.com"),
        default_model: "llama-3.1-8b-instant",
        models: GROQ_MODELS,
    },
    ProviderMeta {
        key: "gemini",
        label: "Google Gemini",
        tier: "free",
        kind: "standard",
        install_hint: None,
        base_url: Some("https://generativelanguage.googleapis.com/v1beta/openai/"),
        exports_base_url: true,
        key_url: Some("https://aistudio.google.com/app/apikey"),
        default_model: "gemini-2.0-flash",
        models: GEMINI_MODELS,
    },
    ProviderMeta {
        key: "openrouter",
        label: "OpenRouter",
        tier: "free",
        kind: "standard",
        install_hint: None,
        base_url: Some("https://openrouter.ai/api/v1"),
        exports_base_url: true,
        key_url: Some("https://openrouter.ai/keys"),
        default_model: "google/gemini-2.0-flash-exp:free",
        models: OPENROUTER_MODELS,
    },
    ProviderMeta {
        key: "nvidia",
        label: "NVIDIA NIM",
        tier: "free",
        kind: "standard",
        install_hint: None,
        base_url: Some("https://integrate.api.nvidia.com/v1"),
        exports_base_url: true,
        key_url: Some("https://build.nvidia.com"),
        default_model: "meta/llama-3.1-70b-instruct",
        models: NVIDIA_MODELS,
    },
    ProviderMeta {
        key: "openai",
        label: "OpenAI",
        tier: "paid",
        kind: "standard",
        install_hint: None,
        base_url: Some("https://api.openai.com/v1"),
        exports_base_url: true,
        key_url: Some("https://platform.openai.com/api-keys"),
        default_model: "gpt-4o-mini",
        models: OPENAI_MODELS,
    },
    ProviderMeta {
        key: "deepseek",
        label: "DeepSeek",
        tier: "free",
        kind: "standard",
        install_hint: None,
        base_url: Some("https://api.deepseek.com/v1"),
        exports_base_url: true,
        key_url: Some("https://platform.deepseek.com/api_keys"),
        default_model: "deepseek-chat",
        models: DEEPSEEK_MODELS,
    },
    ProviderMeta {
        key: "ollama",
        label: "Ollama (Local)",
        tier: "free",
        kind: "standard",
        install_hint: None,
        base_url: None,
        exports_base_url: false,
        key_url: Some("https://ollama.com"),
        default_model: "llama3.2:3b",
        models: OLLAMA_MODELS,
    },
    ProviderMeta {
        key: "anthropic",
        label: "Anthropic Claude",
        tier: "paid",
        kind: "async",
        install_hint: Some("npm install @langchain/anthropic"),
        base_url: Some("https://api.anthropic.com"),
        exports_base_url: true,
        key_url: Some("https://console.anthropic.com"),
        default_model: "claude-sonnet-4-5",
        models: ANTHROPIC_MODELS,
    },
    ProviderMeta {
        key: "huggingface",
        label: "HuggingFace",
        tier: "free",
        kind: "standard",
        install_hint: None,
        base_url: Some("https://api-inference.huggingface.co/v1"),
        exports_base_url: false,
        key_url: Some("https://huggingface.co/settings/tokens"),
        default_model: "meta-llama/Meta-Llama-3.1-8B-Instruct",
        models: HUGGINGFACE_MODELS,
    },
    ProviderMeta {
        key: "custom",
        label: "Custom Endpoint",
        tier: "custom",
        kind: "standard",
        install_hint: None,
        base_url: None,
        exports_base_url: false,
        key_url: None,
        default_model: "default",
        models: CUSTOM_MODELS,
    },
];

/// Look up a provider by exact key (JS module paths are keyed exactly;
/// callers lowercase before lookup where the JS does).
pub fn provider_meta(key: &str) -> Option<&'static ProviderMeta> {
    PROVIDERS.iter().find(|p| p.key == key)
}

/// Port of `detectProvider()`: MODEL_PROVIDER > URL pattern > ollama.
/// JS quirks kept: a whitespace-only MODEL_PROVIDER is truthy and trims
/// to "" (unknown provider downstream); URL matching is substring-based.
pub fn detect_provider(env: &Env) -> String {
    if let Some(p) = env.get("MODEL_PROVIDER") {
        return p.to_lowercase().trim().to_string();
    }
    let url = env.get("MODEL_URL").unwrap_or("").to_lowercase();
    if url.is_empty() {
        return "ollama".to_string();
    }
    for (needle, key) in [
        ("groq.com", "groq"),
        ("googleapis.com", "gemini"),
        ("openrouter.ai", "openrouter"),
        ("nvidia.com", "nvidia"),
        ("openai.com", "openai"),
        ("api.deepseek.com", "deepseek"),
        ("anthropic.com", "anthropic"),
        ("huggingface.co", "huggingface"),
    ] {
        if url.contains(needle) {
            return key.to_string();
        }
    }
    if url.contains("localhost") || url.contains("127.0.0.1") || url.contains(":11434") {
        return "ollama".to_string();
    }
    "custom".to_string()
}

/// Result of `getProviderMeta()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderMetaView {
    pub key: String,
    pub label: String,
    pub tier: String,
    pub kind: String,
    pub install_hint: Option<String>,
}

/// Port of `getProviderMeta(providerKey?)`. The passed key is NOT
/// lowercased in JS, so "Groq" yields the unknown-provider fallback.
pub fn get_provider_meta(env: &Env, provider_key: Option<&str>) -> ProviderMetaView {
    let key = provider_key
        .map(str::to_string)
        .unwrap_or_else(|| detect_provider(env));
    match provider_meta(&key) {
        Some(m) => ProviderMetaView {
            key,
            label: m.label.to_string(),
            tier: m.tier.to_string(),
            kind: m.kind.to_string(),
            install_hint: m.install_hint.map(str::to_string),
        },
        None => ProviderMetaView {
            label: key.clone(),
            key,
            tier: "unknown".to_string(),
            kind: "standard".to_string(),
            install_hint: None,
        },
    }
}

/// Port of `getDefaultModel()`: unknown provider → "".
/// Custom's module-level DEFAULT_MODEL is `MODEL_NAME || "default"`.
pub fn get_default_model(env: &Env, provider_key: &str) -> String {
    match provider_meta(provider_key) {
        None => String::new(),
        Some(m) if m.key == "custom" => env
            .get("MODEL_NAME")
            .map(str::to_string)
            .unwrap_or_else(|| "default".to_string()),
        Some(m) => m.default_model.to_string(),
    }
}

/// Port of `getKeyUrl()`: unknown provider or custom → None.
pub fn get_key_url(provider_key: &str) -> Option<&'static str> {
    provider_meta(provider_key).and_then(|m| m.key_url)
}

/// Port of `parseContextTokens` (core/agentMode.js): `[-_:](\d+)k` → ×1024,
/// else `[-_:](\d+)m` → ×1_000_000, suffix not followed by a word char.
pub fn parse_context_tokens(model_id: &str) -> Option<u64> {
    let s = model_id.to_lowercase();
    for (suffix, mult) in [('k', 1024u64), ('m', 1_000_000u64)] {
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if matches!(bytes[i], b'-' | b'_' | b':') {
                let start = i + 1;
                let mut j = start;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start && j < bytes.len() && bytes[j] == suffix as u8 {
                    let after = bytes.get(j + 1);
                    let word = after.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
                    if !word {
                        if let Ok(n) = s[start..j].parse::<u64>() {
                            return Some(n * mult);
                        }
                    }
                }
            }
            i += 1;
        }
    }
    None
}

/// Port of `getModelContext()`: MODEL_CONTEXT_TOKENS env override >
/// hardcoded MODELS metadata > parse from model name. None if unknown.
/// (JS also consulted a live-scan cache; no such cache exists in the
/// provider modules, so nothing to port there.)
pub fn get_model_context(
    env: &Env,
    provider_key: Option<&str>,
    model_id: Option<&str>,
) -> Option<u64> {
    let env_tokens = env.js_number("MODEL_CONTEXT_TOKENS");
    if env_tokens.is_finite() && env_tokens > 0.0 {
        return Some(env_tokens as u64);
    }
    let key = provider_key
        .map(|k| k.to_lowercase())
        .unwrap_or_else(|| detect_provider(env));
    let id = model_id
        .map(str::to_string)
        .or_else(|| env.get("MODEL_NAME").map(str::to_string))
        .unwrap_or_default();
    if let Some(meta) = provider_meta(&key) {
        if let Some(hit) = meta.models.iter().find(|m| m.id == id) {
            if let Some(ctx) = hit.context {
                if ctx > 0 {
                    return Some(ctx);
                }
            }
        }
    }
    parse_context_tokens(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Env {
        Env::from_pairs(pairs.iter().copied())
    }

    #[test]
    fn registry_has_all_ten_providers() {
        let keys: Vec<_> = PROVIDERS.iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            [
                "groq",
                "gemini",
                "openrouter",
                "nvidia",
                "openai",
                "deepseek",
                "ollama",
                "anthropic",
                "huggingface",
                "custom"
            ]
        );
        // Model-list sizes from the JS adapters.
        let counts: Vec<_> = PROVIDERS.iter().map(|p| p.models.len()).collect();
        assert_eq!(counts, [7, 7, 11, 10, 6, 2, 17, 6, 6, 0]);
    }

    #[test]
    fn detect_provider_priority_and_patterns() {
        assert_eq!(detect_provider(&env(&[])), "ollama");
        assert_eq!(
            detect_provider(&env(&[
                ("MODEL_PROVIDER", " Groq "),
                ("MODEL_URL", "https://api.openai.com/v1")
            ])),
            "groq"
        );
        for (url, want) in [
            ("https://api.groq.com/openai/v1", "groq"),
            (
                "https://generativelanguage.googleapis.com/v1beta/openai/",
                "gemini",
            ),
            ("https://openrouter.ai/api/v1", "openrouter"),
            ("https://integrate.api.nvidia.com/v1", "nvidia"),
            ("https://api.openai.com/v1", "openai"),
            ("https://api.deepseek.com/v1", "deepseek"),
            ("https://api.anthropic.com", "anthropic"),
            ("https://api-inference.huggingface.co/v1", "huggingface"),
            ("http://localhost:1234/v1", "ollama"),
            ("http://127.0.0.1:9999/v1", "ollama"),
            ("http://192.168.1.5:11434/v1", "ollama"),
            ("https://api.together.xyz/v1", "custom"),
        ] {
            assert_eq!(detect_provider(&env(&[("MODEL_URL", url)])), want, "{url}");
        }
        // JS quirk: whitespace-only MODEL_PROVIDER trims to "".
        assert_eq!(detect_provider(&env(&[("MODEL_PROVIDER", "  ")])), "");
    }

    #[test]
    fn meta_default_and_key_url() {
        let e = env(&[]);
        let m = get_provider_meta(&e, Some("anthropic"));
        assert_eq!(m.label, "Anthropic Claude");
        assert_eq!(m.kind, "async");
        assert_eq!(
            m.install_hint.as_deref(),
            Some("npm install @langchain/anthropic")
        );
        // Not lowercased in JS.
        let m = get_provider_meta(&e, Some("Groq"));
        assert_eq!((m.label.as_str(), m.tier.as_str()), ("Groq", "unknown"));
        assert_eq!(get_default_model(&e, "groq"), "llama-3.1-8b-instant");
        assert_eq!(get_default_model(&e, "nope"), "");
        assert_eq!(get_default_model(&e, "custom"), "default");
        assert_eq!(
            get_default_model(&env(&[("MODEL_NAME", "my-model")]), "custom"),
            "my-model"
        );
        assert_eq!(
            get_key_url("openrouter"),
            Some("https://openrouter.ai/keys")
        );
        assert_eq!(get_key_url("custom"), None);
        assert_eq!(get_key_url("nope"), None);
    }

    #[test]
    fn model_context_priority() {
        // Env override wins over metadata.
        let e = env(&[("MODEL_CONTEXT_TOKENS", "424242")]);
        assert_eq!(
            get_model_context(&e, Some("groq"), Some("llama-3.1-8b-instant")),
            Some(424242)
        );
        // Metadata hit.
        assert_eq!(
            get_model_context(&env(&[]), Some("gemini"), Some("gemini-1.5-pro")),
            Some(2097152)
        );
        // HF models carry no context → name parse → none.
        assert_eq!(
            get_model_context(
                &env(&[]),
                Some("huggingface"),
                Some("meta-llama/Meta-Llama-3.1-8B-Instruct")
            ),
            None
        );
        // Name parsing: 32k → 32768, 1m → 1_000_000, 70b gives nothing.
        assert_eq!(parse_context_tokens("mixtral-8x7b-32768"), None);
        assert_eq!(parse_context_tokens("model-32k"), Some(32768));
        assert_eq!(parse_context_tokens("model_1m"), Some(1_000_000));
        assert_eq!(parse_context_tokens("llama-70b"), None);
        assert_eq!(parse_context_tokens("model-32kb"), None);
        // MODEL_NAME fallback for the id.
        let e = env(&[("MODEL_NAME", "llama3.1:8b")]);
        assert_eq!(get_model_context(&e, Some("ollama"), None), Some(128000));
    }
}
