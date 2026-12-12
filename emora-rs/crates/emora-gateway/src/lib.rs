//! EMORA gateway messaging — Rust port (Fase 7) of `gateway/` +
//! `core/botRegistry.js` + `core/cmd.js` + tool `group_manager` /
//! `scheduler` / `bot_mesh`.
//!
//! Transport ditulis manual di atas reqwest + tokio-tungstenite
//! (pengganti Telegraf/discord.js/matrix-js-sdk/@slack/bolt/node-cron):
//! Telegram Bot API long polling, Discord gateway websocket
//! (identify/heartbeat/resume), Matrix sync loop, Slack Socket Mode.
//!
//! **WhatsApp** tetap Node.js: Baileys tidak punya padanan Rust matang,
//! jadi koneksi WA berjalan di sidecar Node persisten
//! (`whatsapp_shim.mjs` di-embed, protokol JSON-lines) yang memakai
//! `@whiskeysockets/baileys` dari node_modules user; seluruh logika
//! handler/allowlist/command/group ada di Rust. Syarat runtime:
//! Node.js + `npm install` di folder EMORA. Tanpa itu channel WhatsApp
//! error jelas dan channel lain tetap jalan.
//!
//! Format data mengikuti JS: `gateway/config.yml`, session-map JSON,
//! `.emora/telegram-sessions.json`, `gateway/cron/jobs.json`,
//! `.emora/bots.json`, auth Baileys `session/`.
//!
//! Divergensi/perbaikan bug JS (juga di RUST_MIGRATION.md): path state
//! relatif root EMORA (bukan cwd); balasan Telegram/WhatsApp di-chunk
//! (JS gagal >4096/tanpa chunk); allowlist numerik YAML match; grup
//! Telegram tidak selalu tertolak; `/cmd@botname` dikenali; group
//! command & sendFile WhatsApp benar-benar terhubung (JS mengimpor
//! modul orphan); `emora send --to=whatsapp` memakai auth dir gateway
//! dan tidak logout; cron bahasa natural ikut terjadwal + kepemilikan
//! job dicek; approval lama ditolak eksplisit; literal `\n` Matrix/Slack
//! jadi newline asli; initial sync Matrix tidak diproses ulang.

pub mod bots;
pub mod config;
pub mod cron;
pub mod daemon;
pub mod discord;
pub mod handler;
pub mod hub;
pub mod manager;
pub mod matrix;
pub mod send;
pub mod session;
pub mod slack;
pub mod telegram;
pub mod tools;
pub mod whatsapp;

pub use bots::{bot_mesh_action, Bot, BotGroup, BotRegistry};
pub use config::{GatewayConfig, PlatformConfig};
pub use cron::{handle_cron_command, normalize_schedule, CronJob, CronStore};
pub use handler::{ApprovalGate, ChatHandler};
pub use hub::{BgTaskEvent, EngineFactory, EnvGet, GatewayDeps, Hub};
pub use manager::Manager;
pub use session::{SessionMap, TurnStateManager};
pub use tools::register_gateway_tools;
