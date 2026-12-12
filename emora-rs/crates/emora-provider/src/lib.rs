//! EMORA LLM providers — Rust port (Fase 3) of `provider/` (10 adapters)
//! plus `core/capabilities.js`.
//!
//! Replaces LangChain's ChatOpenAI/ChatAnthropic with direct reqwest
//! calls: OpenAI-compatible chat completions (non-streaming + SSE, tool
//! calling, usage) for groq/gemini/openrouter/nvidia/openai/deepseek/
//! ollama/huggingface/custom, and the native Anthropic Messages API.
//! Gemini goes through Google's OpenAI-compatible endpoint, as in JS.
//!
//! Entry points mirror provider/index.js: [`create_llm`],
//! [`detect_provider`], [`get_provider_meta`], [`get_provider_models`],
//! [`get_model_context`], [`get_default_model`], [`get_key_url`],
//! [`PROVIDERS`]. Environment is an injectable [`Env`] snapshot instead
//! of direct `process.env` reads, so precedence rules are testable.
//!
//! Known divergences from JS (also in RUST_MIGRATION.md):
//! - Missing API key for direct-family adapters (openai/deepseek/nvidia/
//!   anthropic) errors at `create_llm`; JS threw inside the SDK
//!   constructor, same timing, different message.
//! - `CreateOptions::base_url_override` is a test/embedding hook with no
//!   JS equivalent.
//! - No AbortSignal parameter; dropping the invoke future cancels.
//! - Anthropic streaming is implemented although JS pinned it off.

pub mod anthropic;
pub mod client;
pub mod custom_models;
pub mod env;
pub mod error;
pub mod message;
pub mod models_scan;
pub mod openai;
pub mod registry;
pub mod resilient;
pub mod resolve;

pub use client::{create_llm, LlmClient};
pub use custom_models::{fetch_custom_models, CustomModel};
pub use env::Env;
pub use error::{ProviderError, Result};
pub use message::{
    AiMessage, Message, StreamEvent, SystemBlock, SystemContent, ToolCall, ToolDefinition, Usage,
};
pub use models_scan::{get_provider_models, ProviderModel};
pub use registry::{
    detect_provider, get_default_model, get_key_url, get_model_context, get_provider_meta,
    provider_meta, ModelInfo, ProviderMeta, ProviderMetaView, PROVIDERS,
};
pub use resilient::{
    call_with_fallback, fallback_list, is_retryable_error, with_retry, FallbackOutcome,
    RetryOptions,
};
pub use resolve::{
    get_capabilities, resolve_provider, should_use_parallel, Capabilities, CreateOptions, Protocol,
    ResolvedProvider, CUSTOM_PRESETS,
};
