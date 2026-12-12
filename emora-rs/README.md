# EMORA — Rust

Konversi penuh EMORA Agent (Node.js) ke Rust, dikerjakan bertahap
(Fase 0–9, lihat [RUST_MIGRATION.md](RUST_MIGRATION.md) untuk peta
modul, divergensi, dan status verifikasi tiap fase).

Satu binary, tanpa runtime Node.js untuk jalur utama: TUI, CLI,
chat engine, 10 provider LLM, tools, skill/plugin/MCP, gateway
Telegram/Discord/Matrix/Slack, cron, dan Web UI.

**Pengecualian (opsional):** WhatsApp (Baileys) dan plugin yang
entry-nya JavaScript dijalankan lewat sidecar Node persisten.
Fitur itu butuh Node.js + `npm install` di folder EMORA; tanpa
Node, channel/fitur lain tetap jalan dan WhatsApp gagal dengan
pesan error yang jelas.

## Install binary (setelah rilis dibuat)

```bash
# Linux / macOS / Termux
curl -fsSL https://raw.githubusercontent.com/arthurlucky/Emora-Agent/main/emora-rs/install.sh | bash

# Windows (PowerShell)
irm https://raw.githubusercontent.com/arthurlucky/Emora-Agent/main/emora-rs/install.ps1 | iex
```

Installer mengunduh asset rilis GitHub per platform, memverifikasi
checksum SHA256, dan memasang binary sebagai `emora`
(`~/.local/bin/emora`, Termux: `$PREFIX/bin/emora`).

## Build dari source

Butuh Rust stable (rustup). Dari root repo:

```bash
cd emora-rs
cargo build --release        # binary: target/release/emora-rs
cargo test                   # seluruh test workspace (offline)
cargo clippy --all-targets   # lint
```

## Menjalankan

Binary bekerja terhadap *root* EMORA (folder berisi `config.yml`,
`AGENT.md`, `skills/`, `memory/`, dst). Default root adalah folder
kerja saat ini; pakai `--root DIR` atau env `EMORA_ROOT` untuk
menunjuk folder lain.

```bash
emora setup                  # wizard provider/API key/model
emora                        # TUI chat (butuh TTY)
emora repl                   # REPL teks
emora run "halo"             # chat one-shot
emora status                 # status provider/config
emora doctor                 # diagnosis + auto-repair folder
emora model list             # daftar model/profile
emora gateway status         # status channel gateway
emora gateway run            # jalankan gateway + cron
emora webui --port 3000      # Web UI (frontend lama di webui/)
emora --help                 # semua perintah
```

Konfigurasi di `config.yml` di root (format sama dengan versi
Node; `.env` lama tetap dibaca sebagai fallback). API key tidak
pernah dicetak utuh oleh perintah config/status.

### Keamanan Web UI

Default Web UI mengikuti versi Node: bind `0.0.0.0:3000` tanpa
auth. Itu membuka chat autonomous + terminal console ke jaringan
lokal. Untuk pemakaian di luar localhost, set token:

```bash
WEBUI_TOKEN=rahasia-kuat emora webui --host 0.0.0.0 --port 3000
```

Bila `WEBUI_TOKEN` diset, semua `/api/**` wajib header
`Authorization: Bearer <token>` (atau `?token=` untuk SSE).
CLI memperingatkan bila bind non-loopback tanpa token.

## Struktur crate

| Crate | Isi |
|---|---|
| `emora-core` | config, risk classifier, cost tracker, error classifier, tool manifest, lazy resolver, model profiles, toolset |
| `emora-tools` | trait `Tool` + registry + 10 tool inti (file, bash, patch, search, todo, undo/redo, datetime) |
| `emora-provider` | 10 provider LLM (OpenAI-compatible + Anthropic native), streaming SSE, tool calling, resilient retry/failover |
| `emora-engine` | chat engine `ask()`, ReAct fallback, session/memory JSON, facts, subagent, swarm |
| `emora-tui` | TUI ratatui: chat, markdown, slash command, approval popup, wizard |
| `emora-extensions` | skill registry, plugin + hooks, MCP client/server, knowledge library, Obsidian, records, artifact |
| `emora-gateway` | Telegram, Discord, Matrix, Slack, WhatsApp (sidecar Baileys), cron, daemon, bot mesh |
| `emora-webui` | server axum + SSE, kontrak endpoint persis `webui/server.js` |
| `emora-cli` | binary utama: dispatch perintah, setup wizard, repl, runtime |

## Status & batasan jujur

- Seluruh test offline (mock LLM/HTTP/websocket, fake sidecar);
  panggilan live ke provider/channel sungguhan belum terverifikasi
  di CI — uji dengan API key/token sendiri sebelum mengandalkan.
- Format data (config, sesi, memory, cron, records, plugin state)
  kompatibel dengan versi Node; kedua versi bisa bergantian
  memakai folder root yang sama.
- Pohon JavaScript lama masih ada di repo sebagai fallback dan
  untuk runtime sidecar/frontend. Penghapusannya keputusan
  terpisah setelah uji live (lihat RUST_MIGRATION.md Fase 9).
