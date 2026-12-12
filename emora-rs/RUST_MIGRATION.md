# EMORA → Rust: Rencana Konversi

Status: **Fase 0–1 selesai** (fondasi + logika murni core). Branch: `rust-conversion`.
Strategi: **incremental (strangler)** — Rust hidup berdampingan dengan Node.js di
`emora-rs/`, modul diport satu per satu dengan test paritas, Node.js baru
dimatikan setelah penggantinya terbukti. Bukan big-bang rewrite.

## Skala pekerjaan (hasil audit 2026-12-12)

±36.900 baris JavaScript di 229 file (di luar `skill/`, `external/`, lockfile):

| Modul JS | Baris | Isi |
|---|---:|---|
| `core/` | 6.652 | chat engine, tools registry, plugin, memory, swarm |
| `gateway/` | 6.171 | Telegram, WhatsApp, Discord, Slack, Matrix, cron |
| `tools/` | 5.901 | 46 tool bawaan (bash, patch, search, dll) |
| `webui/` | 5.211 | Express server + React SPA |
| `cli/` | 4.596 | sub-command `emora ...` |
| `tui/` | 4.235 | Ink (React for CLI) |
| `provider/` | 1.167 | 10 adapter provider LLM |
| `library/` | 818 | Knowledge Library (TF-IDF) |
| `bin/` + root | 1.615 | entry point + setup wizard |
| `mcp/` + `swarm/` | 509 | MCP client, swarm manager |

13 file test `node:test` yang jadi acuan paritas perilaku.

## Pemetaan dependency JS → Rust

| JS | Rust | Catatan |
|---|---|---|
| `@langchain/core` + `zod` | trait `Tool` sendiri + `serde_json` schema | LangChain tidak perlu diganti 1:1; yang dipakai cuma tool-calling |
| `@langchain/openai`, axios | `reqwest` + SSE manual | Mayoritas provider OpenAI-compatible: Groq, OpenRouter, DeepSeek, NVIDIA, Ollama, custom |
| Anthropic / Gemini SDK | `reqwest` langsung ke REST API | Format tool-call beda, adapter sendiri |
| `better-sqlite3` | `rusqlite` (bundled) | Skema DB yang sama, file sesi lama tetap terbaca |
| `js-yaml`, `dotenv` | `serde_yaml`, parser sendiri | ✅ selesai di Fase 0 |
| Ink + React (TUI) | `ratatui` + `crossterm` | Rewrite UI, state reducer dipertahankan konsepnya |
| Express + cors + multer | `axum` + `tower-http` | Frontend React dipertahankan, disajikan statis |
| Telegraf | `teloxide` | |
| discord.js | `serenity` | |
| @slack/bolt | Socket Mode via `tokio-tungstenite` | Tidak ada SDK Slack Rust resmi yang matang |
| matrix-js-sdk | `matrix-sdk` (matrix-rust-sdk) | |
| **Baileys (WhatsApp)** | **belum ada padanan matang** | Risiko terbesar. Opsi: (a) WhatsApp tetap Node.js sidecar yang dipanggil binary Rust, (b) evaluasi crate WhatsApp Rust yang ada saat fase gateway tiba. Keputusan diambil di Fase 7, bukan sekarang |
| `node-cron` | `tokio-cron-scheduler` | |
| MCP client | `rmcp` (SDK resmi Rust) | stdio + Streamable HTTP |
| chalk/ora/boxen/figlet | `color-eyre`/`indicatif` seperlunya | Kosmetik, terakhir |
| adm-zip/archiver | `zip` | |
| fast-glob | `globset` + `ignore` | |
| node-html-parser | `scraper` | |

## Fase

- [x] **Fase 0 — Fondasi.** Cargo workspace (`emora-core`, `emora-cli`),
  port `core/config.js` (YAML + fallback `.env` + validasi + redaksi key),
  perintah `status`, `config list|get`, `--version`. 6 unit test.
  Divergensi disengaja: loading config read-only (JS menulis `config.yml`
  dan me-rename `.env` saat import; Rust hanya menulis saat diminta).
- [x] **Fase 1 — Logika murni core.** `risk` (riskClassifier),
  `link_budget`, `cost_tracker`, `error_classifier`, `tool_manifest`,
  `lazy_resolver` di `emora-core`, test JS diport 1:1 (total 33 test
  Rust lulus). Catatan: regex Rust tanpa lookahead/backreference —
  pola `(?!\S)` jadi `(?:\s|$)`; panjang pesan dihitung UTF-16 demi
  paritas `String.length`; file cost JSON kompatibel dua arah dengan JS.
- [ ] **Fase 2 — Tools.** Trait `Tool` + tool file/bash/search/patch/undo/
  todo/datetime dulu (yang punya test), sisanya menyusul. Aturan keamanan
  AGENT.md dipertahankan: risk tier HIGH/MEDIUM/LOW, `confirm_risky`,
  patch uniqueness ladder, snapshot undo.
- [ ] **Fase 3 — Provider.** Klien OpenAI-compatible (streaming + tool
  call), lalu Anthropic & Gemini native, `resilient` retry/fallback,
  model profiles.
- [ ] **Fase 4 — Chat engine.** ReAct loop `core/chat.js`, session store
  SQLite, memory + semantic compaction, subagent (tokio task, maks 5,
  timeout 2 menit), swarm.
- [ ] **Fase 5 — CLI + TUI.** Sub-command `cli/` satu per satu, TUI
  ratatui, setup wizard.
- [ ] **Fase 6 — Plugin/skill/MCP.** Skill registry, plugin manager +
  hooks (SessionStart/UserPromptSubmit/PreToolUse/PostToolUse), MCP client.
- [ ] **Fase 7 — Gateway.** Telegram → Discord → Matrix → Slack →
  WhatsApp (keputusan sidecar vs native di sini). Cron scheduler.
- [ ] **Fase 8 — Web UI.** Server axum + SSE, frontend React lama.
- [ ] **Fase 9 — Packaging.** GitHub Actions build matrix
  (Linux/macOS/Windows + aarch64 untuk Termux), installer baru,
  Node.js dihapus dari repo.

## Cara menjalankan (Fase 0)

```bash
cd emora-rs
cargo test
cargo run -p emora-cli -- status --root ..
cargo run -p emora-cli -- config list --root ..
```
