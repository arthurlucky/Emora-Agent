//! EMORA core library — Rust port of the Node.js implementation.
//!
//! Ported so far:
//! - Fase 0: `config` ← `core/config.js`
//! - Fase 1: `risk` ← `tools/lib/riskClassifier.js`,
//!   `link_budget` ← `core/linkBudget.js`,
//!   `cost_tracker` ← `core/costTracker.js`,
//!   `error_classifier` ← `core/errorClassifier.js`,
//!   `tool_manifest` ← `core/toolManifest.js`,
//!   `lazy_resolver` ← `core/lib/lazyResolver.js`

pub mod config;
pub mod cost_tracker;
pub mod error_classifier;
pub mod lazy_resolver;
pub mod link_budget;
pub mod risk;
pub mod tool_manifest;

pub use config::{parse_dotenv, redact_key, Config, ConfigError};
