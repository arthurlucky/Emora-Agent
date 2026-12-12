//! EMORA core library — Rust port of the Node.js implementation.
//!
//! Ported so far:
//! - `config` ← `core/config.js` (YAML config, `.env` fallback, validation,
//!   API-key redaction)

pub mod config;

pub use config::{parse_dotenv, redact_key, Config, ConfigError};
