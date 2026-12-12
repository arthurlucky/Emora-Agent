//! EMORA TUI — Rust port (Fase 5) of `tui/` (Ink/React) ke ratatui +
//! crossterm: layar chat (screen.js), state reducer (state.js), key
//! bindings (keys.js), markdown dasar (markdown.js), slash commands
//! (slashCommands.js), setup wizard /setup (wizard.js), event loop +
//! agent controller (index.js/App.js/agentController.js).
//!
//! Slash yang backend-nya fase berikutnya (/skills /plugin /gateway
//! /bot /records /artifact /learn /evolve) menampilkan notice stub
//! jujur. /doctor ringkas (penuh: `emora doctor`).

pub mod app;
pub mod keys;
pub mod markdown;
pub mod screen;
pub mod slash;
pub mod state;
pub mod wizard;

pub use app::run_tui;
