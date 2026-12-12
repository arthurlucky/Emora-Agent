//! EMORA CLI — Rust port (Fase 5) of `bin/emora.js` + `cli/*.js`.
//!
//! Berfungsi nyata: TUI (emora-tui), repl, run, -r/-s sesi, setup
//! wizard, model (profile/set/selector), config, toolset, backends,
//! status, doctor, migrate, swarm create/list/stop/mesh.
//! Fase 6 nyata: skills/plugin/mcp/kl/obsidian/community/records
//! (ext_commands). Fase 7 nyata: gateway/bot/send + swarm start
//! (gateway_commands, crate emora-gateway). Fase 8 nyata: --web/webui
//! server axum + SSE (web_commands, crate emora-webui).
//! Lihat RUST_MIGRATION.md.
//!
//! Divergensi: `--root DIR` tambahan Rust; config ditulis ke
//! config.yml; help/status tanpa warna chalk; select non-TTY bernomor;
//! trust-folder check dipertahankan untuk perintah chat.

pub mod args;
pub mod commands;
pub mod ext_commands;
pub mod gateway_commands;
pub mod help;
pub mod model_cmd;
pub mod repl;
pub mod runtime;
pub mod security;
pub mod select;
pub mod setup;
pub mod web_commands;
pub use emora_core::toolset;
