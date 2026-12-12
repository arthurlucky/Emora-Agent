# EMORA → Rust: Rencana Konversi

Status: **Fase 0–7 selesai** (fondasi + logika murni + tools inti + provider + chat engine + CLI/TUI + plugin/skill/MCP + gateway). Branch: `rust-conversion`.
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
| `better-sqlite3` | — | Ternyata tidak dipakai untuk sesi: JS file-based JSON (`memory/*.json`), diport apa adanya di Fase 4 |
| `js-yaml`, `dotenv` | `serde_yaml`, parser sendiri | ✅ selesai di Fase 0 |
| Ink + React (TUI) | `ratatui` + `crossterm` | Rewrite UI, state reducer dipertahankan konsepnya |
| Express + cors + multer | `axum` + `tower-http` | Frontend React dipertahankan, disajikan statis |
| Telegraf | Bot API manual via `reqwest` | Long polling `getUpdates`; tanpa teloxide agar perilaku JS (formatter, approval, file, grup) terkendali penuh |
| discord.js | Gateway websocket manual (`tokio-tungstenite`) + REST `reqwest` | Identify/heartbeat/resume/reconnect; intents sama persis 37377 |
| @slack/bolt | Socket Mode manual via `tokio-tungstenite` + REST `reqwest` | `apps.connections.open`, ack envelope, `chat.postMessage`, approval Block Kit |
| matrix-js-sdk | Client-Server API manual via `reqwest` | Sync long-poll + kirim `m.text`; tanpa E2EE/typing/join otomatis, sama seperti JS |
| **Baileys (WhatsApp)** | **sidecar Node persisten** (`whatsapp_shim.mjs` embed, JSON-lines) | Keputusan Fase 7: Baileys belum punya padanan Rust matang. Koneksi WA tetap Node + `@whiskeysockets/baileys` dari `node_modules` user; handler/allowlist/command/group/media logic di Rust. Tanpa Node/Baileys channel WhatsApp error jelas, channel lain tetap jalan |
| `node-cron` | evaluator cron sendiri + tick Tokio 1 detik | Format store `gateway/cron/jobs.json` persis JS; waktu lokal, tanpa catch-up |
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
- [x] **Fase 2 — Tools inti.** Crate `emora-tools`: trait `Tool`
  (pengganti LangChain `DynamicStructuredTool` + zod → JSON Schema),
  registry dengan resolusi alias, `ToolContext` (pengganti cwd/env/global).
  10 tool terport: `read_file`, `write_file`, `list_files`, `datetime`,
  `todo_write`, `bash`, `search_text`, `patch`, `undo`, `redo` — test JS
  diport 1:1, total 63 test Rust lulus, clippy bersih. Aturan keamanan
  dipertahankan: risk tier + `confirm_risky`, patch uniqueness ladder +
  diff preview, snapshot undo (format `.emora/undo` kompatibel JS).
  Divergensi: `search_text` native (`engine: "rust-native"`, hormati
  `.gitignore`) bukan shell-out ripgrep; `sendFile` di bash menunggu
  gateway Fase 7; boundary workspace component-wise (lebih ketat dari
  string-prefix JS). Sisa ±36 tool (web, git, zip, scheduler, swarm,
  dll) menyusul di fase yang membutuhkannya.
- [x] **Fase 3 — Provider.** Crate `emora-provider`: registry 10 provider
  (metadata + daftar model hardcoded + `detectProvider`/`getProviderMeta`/
  `getDefaultModel`/`getKeyUrl`/`getModelContext`), klien
  OpenAI-compatible via reqwest (non-streaming + SSE streaming dengan
  akumulasi tool-call delta, usage, `parallel_tool_calls`, quirk
  per-provider: factory vs direct, presedensi env key/model, preset
  custom + wajib `MODEL_URL`, HF dedicated endpoint → model `tgi`,
  Ollama host/`keep_alive`/`scanModels`, DeepSeek strip `-scrape`,
  header OpenRouter), Anthropic native Messages API (system blocks +
  `cache_control`, konversi `tool_use`/`tool_result`, streaming events),
  Gemini lewat endpoint OpenAI-compatible-nya (seperti JS, bukan native),
  `getProviderModels` live scan (`/models`, Ollama `/api/tags`,
  OpenRouter `fetchModels` + cache 24 jam) dengan fallback hardcoded,
  dan `resilient` retry/fallback (test JS diport 1:1). Tipe pesan
  system/human/ai/tool siap untuk chat engine Fase 4 dan menyatu dengan
  trait `Tool` emora-tools. Total 100 test Rust lulus (37 baru, semua
  offline: mock HTTP server lokal + parser SSE), clippy bersih. Belum
  terverifikasi: panggilan live ke provider sungguhan (tidak ada API key
  yang dipakai di fase ini). Divergensi: env di-inject sebagai snapshot
  `Env` (bukan baca `process.env` langsung) demi testabilitas; key
  hilang di provider direct (openai/deepseek/nvidia/anthropic) error
  saat `create_llm` (JS: throw di konstruktor SDK); hook test
  `base_url_override` tanpa padanan JS; belum ada parameter
  AbortSignal (drop future = batal); streaming Anthropic diimplementasi
  walau JS mematok `streaming:false`; `CUSTOM_MAX_TOKENS`/
  `CUSTOM_TEMPERATURE` di dokumentasi customEndpoint ternyata tidak
  dibaca kode JS, jadi tidak diport. `core/modelProfiles.js` belum
  diport (menyusul bersama CLI/TUI yang memakainya).
- [x] **Fase 4 — Chat engine.** Crate `emora-engine`: `ask()` penuh
  (system prompt stable/volatile + cache per path AGENT, AGENT vs
  AGENT_LITE via agentMode, promptSafety, fakta sesi + fast-mode hint +
  hook context di volatile block, slash invocation manual, thinking
  soft-switch, window riwayat, kompaksi semantik + ekstrak fakta
  cooldown 10 menit, link budget, lazy tool resolution, retry
  terklasifikasi + failover provider, emergency compaction, pesan auth
  401, ReAct fallback, tool loop paralel + approval gate
  autonomous/safe/plan + iterasi maks 25 + truncasi output 12k, cost
  tracking, simpan sesi + judul stage-1/2), ReAct engine
  (build/parse/loop), session store + memory file JSON persis JS
  (**bukan SQLite** — plan awal salah tebak, JS file-based:
  `memory/<id>.json`, `sessions.meta.json`, cache LRU 50/TTL 30 menit),
  session memory (fakta maks 40 FIFO + dedup, searchHistory keyword +
  index, extractSemanticFacts), subagent engine (tokio task, maks 5
  bersamaan, timeout 2 menit, dedup 30 detik, inbox, kill/sendMessage/
  cleanup, event callback), `delegateToSubagent`, dan swarm mesh
  3 peran paralel. Total 149 test Rust lulus (49 baru, mock LLM
  offline), clippy bersih. Belum terverifikasi: panggilan live LLM
  sungguhan lewat engine (provider-nya sendiri sudah teruji mock HTTP
  di Fase 3). Divergensi: skill registry/plugin hooks/knowledge
  library/pattern tracker/auto-skill-evaluator adalah Fase 6 — engine
  menerima trait `EngineHooks` (default no-op fail-open persis
  "tidak terpasang"); `onApproval` sinkron dan approval satu batch
  dicek sebelum tool mana pun jalan; lazy tools berlaku juga ke
  panggilan utama (JS hanya failover); LLM failover diinjeksi
  (`failover_llms_from_env` membangunnya dari `MODEL_FAILOVER`);
  direktori memory eksplisit (JS punya dua default berbeda);
  hash dedup subagent bukan md5 (internal saja).
- [x] **Fase 5 — CLI + TUI.** `emora-cli` jadi binary utama padanan
  `bin/emora.js` (dispatch + help + trust-folder + app-lock seedphrase
  `core/security.js` termasuk backup/wipe AES-256-GCM), crate baru
  `emora-tui` (ratatui+crossterm: layar chat, markdown dasar, slash
  commands, wizard /setup, history/model picker, approval prompt,
  typewriter /stream), `core/modelProfiles.js` terport
  (`emora-core::model_profiles` + `fetch_custom_models` di
  emora-provider), `utils/toolsets.js` terport (`emora-core::toolset`,
  filter registry nyata). Berfungsi nyata: TUI, repl, run, -r/-s sesi,
  setup (menu + wizard provider/advanced/security/toolset/name/tavily/
  context/review), model (list/save/use/rm/set/selector interaktif +
  live scan), config list/get/set, toolset, backends, status (Ollama
  live), doctor (auto-repair), migrate, swarm create/list/stop +
  `swarm mesh` (tambahan Rust). Stub jujur berpesan fase: gateway/bot/
  send + swarm start (Fase 7), skills/plugin/mcp/kl/obsidian/community/
  install:*/publish:*/records (Fase 6), --web/webui (Fase 8); slash
  TUI /skills /plugin /gateway /bot /records /artifact /learn /evolve
  notice stub yang sama. Total 187 test Rust lulus (38 baru: parsing
  dispatch, modelProfiles, wizard, state/keys/markdown/screen
  TestBackend, slash, doctor/config/sesi, security crypto, mock LLM
  chat), clippy bersih. Smoke test binary di tempdir: --help, status,
  model list/set, config, doctor, repl EOF, setup non-TTY, stub
  gateway, subcommand tak dikenal; TUI dijalankan via pty (header,
  autocomplete, /help, Ctrl+C keluar + resume hint). Belum
  terverifikasi: chat live ke provider sungguhan (tidak ada API key
  dipakai; engine+provider teruji mock). Divergensi: `--root DIR` tambahan; config ditulis
  config.yml; help/status tanpa warna; select non-TTY bernomor;
  doctor tidak menjalankan test Node (cek registry+validasi config);
  status gateway hanya baca konfigurasi (validasi live Fase 7);
  /doctor TUI ringkas; code block markdown tanpa syntax highlight;
  EMORA_STREAM repl tidak diport (ask penuh selalu).
- [x] **Fase 6 — Plugin/skill/MCP.** Crate baru `emora-extensions`
  (skill registry, plugin manager + hooks runner + sidecar Node, MCP
  client/server, knowledge library + validator Tavily, obsidian,
  records vault, artifacts, pattern tracker, auto-skill evaluator,
  evolver, community hub client, implementasi `EngineHooks`, builder
  bersama `build_registry`/`build_hooks` untuk CLI+TUI; trait `Tool`
  name/description jadi `&str` untuk tool dinamis). Hidup: CLI
  skills/plugin/mcp/kl/obsidian/records/install:*/publish:*/community,
  slash TUI /skills(+toggle)/plugin/records/artifact/learn/evolve +
  fallthrough skill ke ask() + autocomplete skill, tool skill_factory/
  read_skill/knowledge_library/obsidian_vault/artifact/emora_hub +
  tool plugin (sidecar) & MCP (stdio/Streamable HTTP/SSE client),
  `mcp serve` stdio+SSE. Tetap stub: gateway/bot/send (Fase 7),
  --web/webui (Fase 8). Total 228 test Rust lulus (41 baru, semua
  offline: fixture tempdir, mock HTTP lokal, mock MCP stdio python,
  sidecar Node asli, vault format JS dua arah via Node crypto),
  clippy bersih, smoke binary temp root (skills/plugin/mcp/kl/
  obsidian/records). Model eksekusi plugin: entry JS legacy jalan di
  sidecar Node persisten per plugin (shim .mjs embed, JSON-lines
  list_tools/call_tool, timeout+kill) HANYA bila plugin trusted dan
  node ada; hooks shell subprocess persis JS hanya untuk plugin
  trusted. Divergensi/perbaikan bug JS: basis path root_dir bukan cwd
  (artifacts tetap workspace_dir/.emora_artifacts); `skills/` ikut
  discan builtin (dedup, skill/ menang) dan /learn menulis ke skill/;
  sidecar trusted-only (JS mengeksekusi entry tanpa izin termasuk saat
  plugin list — list Rust tidak mengeksekusi entry belum trusted);
  kunci state tambahan `"__plugin__:<id>": "disabled"`; penghapusan
  hardcoded plugins/ponytail tidak diport; MCP inputSchema utuh (JS
  zod lossy), SSE client diimplementasi (JS tidak pernah bridge),
  `mcp serve` diperbaiki (initialize/ping/tools nyata, header stderr,
  -32601/-32700); library catalog korup di-rebuild, relPath/read
  prefix/traversal diperbaiki component-wise, validator confidence
  tanpa *100 berlebih dan tanpa Tavily canWrite=true; obsidian
  safeResolve component-wise; records reset + auto-record exit TUI
  hidup (JS mati karena bug import), non-TTY via EMORA_RECORDS_KEY;
  artifact sesi dari ToolContext (JS global) dan nama kanonik
  `artifact`; evaluator script run.sh.disabled non-executable (JS
  chmod 755) dan tidak menimpa skill non-auto-evaluator; evolver
  audit jujur tanpa klaim patch fiktif; hub install:tool memasang
  plugin (bukan edit core/tools.js), install:skill membuat meta.json,
  base URL konsisten, api_key dari config bukan argumen LLM; error
  CLI nyata exit FAILURE; HTTP sinkron di thread/runtime sendiri,
  ZIP (store+inflate, central directory, anti zip-slip) dan
  PBKDF2-HMAC-SHA256 implementasi sendiri (crate zip/pbkdf2 tidak ada
  di cache lokal); LLM ekstensi hanya dibangun bila provider
  terkonfigurasi (tanpa itu tidak ada panggilan ollama localhost
  diam-diam). Belum terverifikasi: hub/Tavily/provider live, MCP
  server pihak ketiga sungguhan, obsidian MCP mode live, plugin
  pihak ketiga kompleks (zod schema kompleks best-effort), TUI
  interaktif penuh untuk slash baru.
- [x] **Fase 7 — Gateway.** Crate baru `emora-gateway` (config YAML
  `gateway/config.yml` + migrasi legacy JSON/env, session-map per
  channel, turn/approval state, hub antar-channel, manager
  start/stop/status/start-all, daemon PID/TUI lock + service
  systemd-user/launchd/schtasks, handler bersama gateway/core command
  + routing ke `emora-engine ask()` dengan tools/hooks CLI/TUI,
  formatter per channel, group command/manager, cron store/scheduler/
  commands, bot registry/mesh). Transport manual di atas
  `reqwest` + `tokio-tungstenite`, bukan SDK besar: Telegram Bot API
  long polling (allowlist, `/cmd@botname`, typing, approval inline
  keyboard, file masuk/keluar, grup); Discord gateway websocket
  (identify intents 37377/heartbeat/resume/reconnect, MESSAGE_CREATE,
  typing, progress edit, reply chunk 1900, approval button);
  Matrix Client-Server sync loop + kirim `m.text` chunk 3000 +
  approval teks; Slack Socket Mode (`apps.connections.open`, ack
  envelope, event/interactive, `chat.postMessage` top-level chunk
  3000, approval Block Kit). **WhatsApp = sidecar Node Baileys**:
  shim `.mjs` di-embed dan ditulis ke `<root>/.emora/`, protokol
  JSON-lines dua arah (pesan masuk, kirim teks/dokumen, presence,
  group metadata/participants, delete, download media, LID, pairing
  code, status koneksi), auth `<root>/session`, lock `wa.lock`,
  reconnect/401/403/428 mengikuti jalur aktif JS; syarat runtime
  terang-terangan: Node.js + `npm install` (`@whiskeysockets/baileys`)
  di folder EMORA — bila tidak ada, start WhatsApp gagal dengan error
  jelas (fatal awal sidecar dijadikan error start) dan channel lain
  tetap jalan. Stub yang hidup: CLI `gateway` (status/setup/start/
  stop/run/users/cron/service), `bot` (list/add/rm/run/delegate),
  `send` one-shot Telegram/Discord/WhatsApp, `swarm start`, slash TUI
  `/gateway` + `/bot`, tool `group_manager`/`scheduler`/`bot_mesh`,
  dan bash `sendFile` ke Telegram/WhatsApp lewat hub sesi channel.
  Total 261 test Rust lulus (33 baru gateway: 19 unit + 14 integrasi
  offline — mock HTTP lokal Telegram/Matrix/Slack/Discord REST, mock
  websocket Discord/Slack, manager Telegram polling + cron,
  handler approval yes/no, fake WhatsApp sidecar + missing-Baileys,
  `send` one-shot, gateway tools), `cargo fmt --all`, clippy
  `--all-targets` 0 warning. Smoke binary temp root: `gateway status`,
  `gateway cron list`, `bot list`, `gateway users` exit 0; `send halo`
  tanpa config exit 1 dengan error jelas; `send` tanpa pesan exit 1.
  Divergensi/perbaikan bug JS: path state relatif root EMORA (bukan
  cwd); balasan Telegram chunk 4096 dan WhatsApp chunk 4000 (JS gagal
  >4096/tanpa chunk); allowlist numerik YAML match; grup Telegram
  tidak selalu tertolak (chat atau user); approval lama ditolak
  eksplisit dan `/yes`/`/no` memverifikasi pengirim turn aktif;
  group command + `sendFile` WhatsApp benar-benar terhubung (JS
  mengimpor modul orphan/fungsi tak ter-export); `emora send
  --to=whatsapp` memakai auth dir gateway dan tidak logout (JS
  menginvalidasi sesi); cron bahasa natural ikut terjadwal, list
  difilter platform+chat, delete/enable/disable/run mengecek
  kepemilikan, nama job default anti-tabrakan, range cron divalidasi
  saat create; literal `\\n` Matrix/Slack jadi newline asli; initial
  sync Matrix tidak diproses ulang; sesi WhatsApp persisten dan semua
  pesan batch diproses; daemon menjalankan binary Rust sendiri
  (`gateway run`), bukan `node bin/emora.js`. Belum terverifikasi:
  semua channel live sungguhan (Telegram/Discord/Matrix/Slack/
  WhatsApp pairing + kirim/terima nyata), provider LLM live lewat
  gateway, service install di OS target, dan swarm container live —
  test fase ini sengaja offline dengan token palsu. Stub tersisa:
  `--web`/webui (Fase 8); Node masih dibutuhkan untuk WhatsApp
  sidecar dan plugin JS trusted sampai keputusan packaging Fase 9.
- [ ] **Fase 8 — Web UI.** Server axum + SSE, frontend React lama.
- [ ] **Fase 9 — Packaging.** GitHub Actions build matrix
  (Linux/macOS/Windows + aarch64 untuk Termux), installer baru,
  Node.js dihapus dari repo.

## Cara menjalankan (Fase 7)

```bash
cd emora-rs
cargo test
cargo run -p emora-cli -- --help
cargo run -p emora-cli -- status --root ..
cargo run -p emora-cli -- repl --root ..
cargo run -p emora-cli -- --root ..   # TUI (butuh TTY)
cargo run -p emora-cli -- gateway status --root ..
cargo run -p emora-cli -- bot list --root ..
```
