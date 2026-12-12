//! EMORA TUI — Rust port (Fase 5) of `tui/` (Ink/React) ke ratatui +
//! crossterm: layar chat (screen.js), state reducer (state.js), key
//! bindings (keys.js), markdown dasar (markdown.js), slash commands
//! (slashCommands.js), setup wizard /setup (wizard.js), event loop +
//! agent controller (index.js/App.js/agentController.js).
//!
//! Fase 6: /skills /plugin /records /artifact /learn /evolve nyata.
//! Fase 7: /gateway /bot nyata di atas crate emora-gateway; gateway
//! yang dimulai dari TUI memakai hub yang sama dengan tool chat
//! (group_manager/scheduler/bot_mesh + bash sendFile).
//! /doctor ringkas (penuh: `emora doctor`).

pub mod app;
pub mod keys;
pub mod markdown;
pub mod screen;
pub mod slash;
pub mod state;
pub mod wizard;

pub use app::run_tui;
