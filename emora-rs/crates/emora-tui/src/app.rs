//! Event loop TUI — padanan `tui/index.js` + `App.js` +
//! `agentController.js`: alt-screen, raw mode, ask() di task tokio,
//! event tool + approval prompt lewat channel, slash commands
//! (tui/slashCommands.js) untuk backend yang sudah ada di Rust.
//!
//! Divergensi: /doctor ringkas (penuh via `emora doctor`), /skills
//! hanya daftar folder skill, /refresh spawn ulang binary ini,
//! approval callback memblokir worker task ask (UI tetap jalan).

use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;

use emora_core::model_profiles::{format_list, ModelProfiles, ProfileEnv};
use emora_core::Config;
use emora_engine::{
    delegate_to_subagent, failover_llms_from_env, get_mode, get_thinking, resolve_agent_path,
    run_swarm_mesh, set_mode, set_thinking, Approval, AskOptions, CancelToken, ChatConfig,
    ChatEngine, ChatEvent, DelegateParams, Mode, SessionStore, ThinkingMode,
};
use emora_provider::{
    create_llm, detect_provider, fetch_custom_models, get_provider_meta, CreateOptions, Env,
    ToolDefinition,
};
use emora_tools::{ToolContext, ToolRegistry};

use crate::keys::{map_key, Action};
use crate::screen::draw;
use crate::slash::{parse_slash, stub_notice, HELP_TEXT};
use crate::state::{AppState, HistoryItem, ModelPicker, Role, View};
use crate::wizard::{model_choices_for, provider_choices, WizardState, WizardStep};

enum AppEvent {
    Chat(ChatEvent),
    AskDone(Result<String, String>),
    ApprovalRequest {
        tool: String,
        args: serde_json::Value,
        reply: std::sync::mpsc::Sender<Approval>,
    },
    BackgroundDone(String),
}

pub struct TuiApp {
    root: PathBuf,
    env_extra: Vec<(String, String)>,
    state: AppState,
    engine: Option<Arc<ChatEngine>>,
    cancel: Option<CancelToken>,
    events_tx: mpsc::UnboundedSender<AppEvent>,
    approval_reply: Option<std::sync::mpsc::Sender<Approval>>,
    reveal: Option<String>,
    started: std::time::Instant,
}

impl TuiApp {
    fn env(&self) -> Env {
        env_snapshot(&self.root, &self.env_extra)
    }

    fn memory_dir(&self, env: &Env) -> PathBuf {
        env.get("EMORA_MEMORY_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.root.join("memory"))
    }

    fn build_engine(&mut self) -> Result<(), String> {
        let env = self.env();
        let registry = Arc::new(filtered_registry(&self.root));
        let definitions = tool_definitions(&registry);
        let llm = create_llm(&env, definitions.clone(), None, &CreateOptions::default())
            .map_err(|e| e.message)?;
        let mut cfg = ChatConfig::from_env(self.root.clone(), &env);
        cfg.memory_dir = self.memory_dir(&env);
        let mut tool_ctx = ToolContext::new(self.root.clone());
        tool_ctx.session_id = self.state.session_id.clone();
        let engine = ChatEngine::new(cfg, Arc::new(llm), registry, tool_ctx)
            .with_failover(failover_llms_from_env(&env, definitions));
        self.engine = Some(Arc::new(engine));
        let meta = get_provider_meta(&env, None);
        self.state.provider_label = meta.label;
        self.state.model = env.get("MODEL_NAME").unwrap_or("default").to_string();
        Ok(())
    }

    fn apply_config(&mut self, pairs: &[(String, String)]) {
        let mut cfg = Config::load(&self.root);
        for (k, v) in pairs {
            let _ = cfg.set(&self.root, k, v);
            self.env_extra.retain(|(ek, _)| ek != k);
            self.env_extra.push((k.clone(), v.clone()));
        }
    }

    fn submit_chat(&mut self, text: String) {
        if self.state.busy {
            self.state
                .notice("⏳ Masih bekerja — tunggu selesai atau Ctrl+C untuk batalkan.");
            return;
        }
        if self.engine.is_none() {
            if let Err(e) = self.build_engine() {
                self.state
                    .error(format!("✗ Gagal menyiapkan provider AI: {e}"));
                return;
            }
        }
        let engine = self.engine.clone().unwrap();
        self.state.push(Role::User, text.clone());
        self.state.busy = true;
        self.state.busy_label = "berpikir…".to_string();
        let cancel = CancelToken::new();
        self.cancel = Some(cancel.clone());
        let tx = self.events_tx.clone();
        let session_id = self.state.session_id.clone();
        let mode = self.state.mode;
        tokio::spawn(async move {
            let tx_event = tx.clone();
            let mut on_event = move |ev: ChatEvent| {
                let _ = tx_event.send(AppEvent::Chat(ev));
            };
            let tx_approval = tx.clone();
            let mut on_approval = move |name: &str, args: &serde_json::Value, _mode: Mode| {
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                let _ = tx_approval.send(AppEvent::ApprovalRequest {
                    tool: name.to_string(),
                    args: args.clone(),
                    reply: reply_tx,
                });
                reply_rx.recv().unwrap_or(Approval::Denied)
            };
            let opts = AskOptions {
                on_event: Some(&mut on_event),
                on_approval: Some(&mut on_approval),
                mode,
                cancel: Some(cancel),
                ..Default::default()
            };
            let result = engine
                .ask(&session_id, &text, opts)
                .await
                .map_err(|e| e.message);
            let _ = tx.send(AppEvent::AskDone(result));
        });
    }

    fn spawn_background<F>(&self, fut: F)
    where
        F: std::future::Future<Output = String> + Send + 'static,
    {
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            let out = fut.await;
            let _ = tx.send(AppEvent::BackgroundDone(out));
        });
    }

    fn llm_arc(&self) -> Result<Arc<dyn emora_engine::ChatLlm>, String> {
        let env = self.env();
        let registry = filtered_registry(&self.root);
        let definitions = tool_definitions(&registry);
        let llm = create_llm(&env, definitions, None, &CreateOptions::default())
            .map_err(|e| e.message)?;
        Ok(Arc::new(llm))
    }

    async fn handle_slash(&mut self, raw: &str) -> bool {
        let Some(cmd) = parse_slash(raw) else {
            return false;
        };
        if let Some(notice) = stub_notice(&cmd.name) {
            // /skills tetap tampilkan daftar folder skill lokal.
            if cmd.name == "skills" {
                let names = list_skill_names(&self.root);
                if names.is_empty() {
                    self.state.notice(notice);
                } else {
                    self.state.notice(format!(
                        "Skill lokal ({}): {}\n{notice}",
                        names.len(),
                        names.join(", ")
                    ));
                }
            } else {
                self.state.notice(notice);
            }
            return true;
        }
        match cmd.name.as_str() {
            "help" => self.state.notice(HELP_TEXT),
            "clear" => {
                self.state.clear_screen();
                self.state
                    .notice("Layar dibersihkan (riwayat tetap tersimpan).");
            }
            "reset" => {
                let env = self.env();
                let store = SessionStore::new(self.memory_dir(&env));
                match store.create_session(Some("Sesi baru")) {
                    Ok(s) => {
                        self.state.session_id = s.id;
                        self.state.session_title = "Sesi baru".into();
                        self.state.clear_screen();
                        self.engine = None;
                        self.state.notice("→ sesi baru dimulai.");
                    }
                    Err(e) => self.state.error(format!("✗ {e}")),
                }
            }
            "mode" => match cmd.args.first().map(String::as_str) {
                Some(m @ ("autonomous" | "safe" | "plan")) => match set_mode(&self.root, m) {
                    Ok(parsed) => {
                        self.state.mode = parsed;
                        self.state.notice(format!("✓ mode: {m}"));
                    }
                    Err(e) => self.state.error(format!("✗ {e}")),
                },
                _ => self.state.notice(format!(
                    "mode aktif: {} (pilihan: autonomous | safe | plan)",
                    self.state.mode.as_str()
                )),
            },
            "agentmode" => self
                .state
                .notice("ℹ /agentmode digabung ke /mode. Pakai /mode autonomous|safe|plan."),
            "switch" => self.state.error(
                "/switch sudah dihapus. Pakai: /model <nama> … atau /setup",
            ),
            "stream" => {
                self.state.stream = !self.state.stream;
                self.state.notice(format!(
                    "✓ stream (typewriter): {}",
                    if self.state.stream { "on" } else { "off" }
                ));
            }
            "scroll" => self
                .state
                .notice("ℹ Scroll: PgUp/PgDn untuk gulir riwayat, kirim pesan untuk kembali ke bawah."),
            "thinking" => {
                let cur = get_thinking(&self.root);
                match cmd.args.first().map(String::as_str) {
                    Some(v @ ("on" | "off" | "auto")) => {
                        match set_thinking(&self.root, v) {
                            Ok(_) => self.state.notice(format!("✓ thinking: {v}")),
                            Err(e) => self.state.error(format!("✗ {e}")),
                        }
                    }
                    _ => self.state.notice(format!(
                        "thinking: {} (pilihan: on | off | auto)",
                        match cur {
                            ThinkingMode::On => "on",
                            ThinkingMode::Off => "off",
                            ThinkingMode::Auto => "auto",
                        }
                    )),
                }
            }
            "exit" | "quit" => self.state.quit = true,
            "setup" => {
                self.state.wizard = Some(WizardState::new());
                self.state.view = View::Wizard;
            }
            "history" => {
                let env = self.env();
                let store = SessionStore::new(self.memory_dir(&env));
                let items = store
                    .list_sessions()
                    .into_iter()
                    .map(|s| HistoryItem {
                        id: s.id,
                        title: if s.name.is_empty() {
                            "(tanpa judul)".into()
                        } else {
                            s.name
                        },
                        message_count: s.message_count,
                    })
                    .collect();
                self.state.view = View::History { items, index: 0 };
            }
            "resume" => self.resume_slash(&cmd.arg_str),
            "tokens" | "stats" => {
                let env = self.env();
                let budget: f64 = env
                    .get("LINK_BUDGET")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(200_000.0);
                let chars: usize = self
                    .state
                    .messages
                    .iter()
                    .map(|m| m.content.chars().count())
                    .sum();
                self.state.notice(format!(
                    "Pesan: {} · total {} chars · link budget {:.0} ({:.1}% terpakai)",
                    self.state.messages.len(),
                    chars,
                    budget,
                    chars as f64 / budget * 100.0
                ));
            }
            "context" => self.context_slash(cmd.args.first().map(String::as_str)),
            "compact" | "compress" => self.compact_slash(),
            "copy" | "yank" => self.copy_slash(),
            "failover" => {
                if cmd.args.first().map(String::as_str) == Some("set") {
                    let list = cmd.args.get(1).cloned().unwrap_or_default();
                    self.env_extra
                        .retain(|(k, _)| k != "MODEL_FAILOVER");
                    self.env_extra
                        .push(("MODEL_FAILOVER".into(), list.clone()));
                    self.engine = None;
                    self.state.notice(format!(
                        "✓ MODEL_FAILOVER={list} (sesi ini saja, tidak disimpan)"
                    ));
                } else {
                    let env = self.env();
                    self.state.notice(format!(
                        "Provider utama: {}\nFailover: {}",
                        env.get("MODEL_PROVIDER").unwrap_or("ollama"),
                        env.get("MODEL_FAILOVER")
                            .unwrap_or("groq,gemini,openrouter,ollama")
                    ));
                }
            }
            "doctor" => {
                let env = self.env();
                let cfg_errors = Config::load(&self.root).validate();
                self.state.notice(format!(
                    "🩺 Doctor ringkas:\n  Provider: {} / {}\n  Config: {}\n  Tool aktif: {}\n  Sesi: {}\nDiagnosa + auto-repair penuh: jalankan `emora doctor` di terminal.",
                    detect_provider(&env),
                    env.get("MODEL_NAME").unwrap_or("—"),
                    if cfg_errors.is_empty() {
                        "valid".to_string()
                    } else {
                        cfg_errors.join("; ")
                    },
                    filtered_registry(&self.root).names().join(", "),
                    self.state.session_id,
                ));
            }
            "tasks" => self.state.notice(
                "Belum ada background task aktif. (Task tracking granular per-command belum terhubung ke TUI ini.)",
            ),
            "toolset" => self.toolset_slash(&cmd.args),
            "undo" | "redo" => {
                let registry = filtered_registry(&self.root);
                let mut tool_ctx = ToolContext::new(self.root.clone());
                tool_ctx.session_id = self.state.session_id.clone();
                let out = registry.execute(&tool_ctx, &cmd.name, &serde_json::json!({}));
                self.state.notice(out);
            }
            "undo-history" => {
                let stack = self
                    .root
                    .join(".emora/undo")
                    .join(&self.state.session_id)
                    .join("_stack.json");
                match std::fs::read_to_string(&stack) {
                    Ok(raw) => self.state.notice(format!("Undo stack:\n{raw}")),
                    Err(_) => self.state.notice("Belum ada riwayat undo sesi ini."),
                }
            }
            "model" => self.model_slash(&cmd).await,
            "swarm" => {
                if cmd.arg_str.is_empty() {
                    self.state.error("Gunakan: /swarm <tugas>");
                } else {
                    match self.llm_arc() {
                        Ok(llm) => {
                            let registry = Arc::new(filtered_registry(&self.root));
                            let mut tool_ctx = ToolContext::new(self.root.clone());
                            tool_ctx.session_id = self.state.session_id.clone();
                            let task = cmd.arg_str.clone();
                            self.state.notice("🐝 Swarm mesh jalan di background…");
                            self.spawn_background(async move {
                                run_swarm_mesh(&task, &llm, &registry, &tool_ctx).await
                            });
                        }
                        Err(e) => self.state.error(format!("✗ {e}")),
                    }
                }
            }
            "subagent" | "btw" => {
                if cmd.arg_str.is_empty() {
                    self.state
                        .error(format!("Gunakan: /{} <tugas>", cmd.name));
                } else {
                    match self.llm_arc() {
                        Ok(llm) => {
                            let registry = Arc::new(filtered_registry(&self.root));
                            let mut tool_ctx = ToolContext::new(self.root.clone());
                            tool_ctx.session_id = self.state.session_id.clone();
                            let (role, prompt) = if cmd.name == "btw" {
                                (
                                    "Side Question",
                                    format!(
                                        "Please answer this question as a side task (don't format as a long report, just answer it directly and concisely): {}",
                                        cmd.arg_str
                                    ),
                                )
                            } else {
                                ("Manual Helper", cmd.arg_str.clone())
                            };
                            self.state
                                .notice(format!("🤖 Subagent \"{role}\" jalan di background…"));
                            self.spawn_background(async move {
                                let mut params = DelegateParams::new(prompt);
                                params.context = format!("role: {role}");
                                let result =
                                    delegate_to_subagent(&llm, &registry, &tool_ctx, &params)
                                        .await;
                                if result.success {
                                    result.result
                                } else {
                                    format!(
                                        "✗ Subagent gagal: {}",
                                        result.error.unwrap_or_default()
                                    )
                                }
                            });
                        }
                        Err(e) => self.state.error(format!("✗ {e}")),
                    }
                }
            }
            "refresh" | "restart" => {
                // Spawn ulang binary ini resume sesi, lalu keluar.
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe)
                        .args(["-r", &self.state.session_id, "--root"])
                        .arg(&self.root)
                        .spawn();
                }
                self.state.quit = true;
            }
            "skin" => self
                .state
                .notice("ℹ Skin RPG belum diport ke TUI Rust (tema GitHub-dark bawaan)."),
            _ => {
                self.state.error(format!(
                    "Perintah \"/{}\" gak dikenal. Ketik /help … atau /skills …",
                    cmd.name
                ));
            }
        }
        true
    }

    fn resume_slash(&mut self, arg: &str) {
        let env = self.env();
        let store = SessionStore::new(self.memory_dir(&env));
        let all = store.list_sessions();
        if arg.is_empty() {
            let mut lines = vec!["Usage: /resume <number|session_id_or_title>".to_string()];
            for (i, s) in all.iter().take(12).enumerate() {
                lines.push(format!(
                    "  {}. {}  {} ({} pesan)",
                    i + 1,
                    &s.id[..s.id.len().min(8)],
                    if s.name.is_empty() {
                        "(tanpa judul)"
                    } else {
                        &s.name
                    },
                    s.message_count
                ));
            }
            self.state.notice(lines.join("\n"));
            return;
        }
        let hit = arg
            .parse::<usize>()
            .ok()
            .and_then(|n| all.get(n.wrapping_sub(1)))
            .or_else(|| all.iter().find(|s| s.id.starts_with(arg)))
            .or_else(|| {
                all.iter()
                    .find(|s| s.name.to_lowercase().contains(&arg.to_lowercase()))
            });
        match hit {
            Some(s) => {
                let id = s.id.clone();
                let title = s.name.clone();
                self.load_session_into_state(&id, &title);
            }
            None => self.state.error(format!("Sesi tidak ditemukan: \"{arg}\"")),
        }
    }

    fn load_session_into_state(&mut self, id: &str, title: &str) {
        let env = self.env();
        let store = SessionStore::new(self.memory_dir(&env));
        let msgs = store.load_session(id);
        self.state.session_id = id.to_string();
        self.state.session_title = if title.is_empty() {
            "Sesi baru".into()
        } else {
            title.to_string()
        };
        self.state.clear_screen();
        for m in msgs {
            let role = if m.role == "user" {
                Role::User
            } else {
                Role::Assistant
            };
            self.state.push(role, m.content);
        }
        self.engine = None;
        self.state.view = View::Chat;
        self.state
            .notice(format!("→ sesi {} dimuat.", &id[..id.len().min(8)]));
    }

    fn context_slash(&mut self, arg: Option<&str>) {
        let env = self.env();
        if arg == Some("facts") {
            let facts = emora_engine::SessionFacts::new(self.memory_dir(&env));
            let list = facts.list_facts(&self.state.session_id);
            if list.is_empty() {
                self.state.notice("Belum ada fakta durabel sesi ini.");
            } else {
                let lines: Vec<String> = list.iter().map(|f| format!("  • {}", f.fact)).collect();
                self.state
                    .notice(format!("Fakta sesi:\n{}", lines.join("\n")));
            }
            return;
        }
        let provider = detect_provider(&env);
        let window: f64 = env
            .get("CONTEXT_WINDOW")
            .and_then(|v| v.parse().ok())
            .unwrap_or(if provider == "gemini" {
                1_000_000.0
            } else {
                128_000.0
            });
        let chars: usize = self
            .state
            .messages
            .iter()
            .map(|m| m.content.chars().count())
            .sum();
        let est = chars as f64 / 4.0 + 2500.0 + 3500.0 + 1200.0;
        let filled = ((est / window) * 150.0).round() as usize;
        let mut grid = String::new();
        for i in 0..150 {
            if i > 0 && i % 15 == 0 {
                grid.push('\n');
            }
            grid.push(if i < filled.min(150) { '◉' } else { '□' });
        }
        let undo_count =
            std::fs::read_dir(self.root.join(".emora/undo").join(&self.state.session_id))
                .map(|rd| rd.count())
                .unwrap_or(0);
        let agent = resolve_agent_path(&self.root, &self.state.model, None, env.get("AGENT_MODE"));
        self.state.notice(format!(
            "Konteks {provider}/{} — estimasi {:.0}/{:.0} token ({:.1}%)\n{grid}\nCheckpoint undo: {undo_count} · {}",
            self.state.model,
            est,
            window,
            est / window * 100.0,
            if agent.used_lite {
                "AGENT_LITE.md (Mode Ringkas)"
            } else {
                "AGENT.md (Mode Penuh)"
            }
        ));
    }

    fn compact_slash(&mut self) {
        let env = self.env();
        let store = SessionStore::new(self.memory_dir(&env));
        let memory = store.load_session(&self.state.session_id);
        if memory.len() <= 2 {
            self.state
                .notice("Memori sesi masih pendek, belum perlu diringkas.");
            return;
        }
        match self.llm_arc() {
            Ok(llm) => {
                let facts = emora_engine::SessionFacts::new(self.memory_dir(&env));
                let session_id = self.state.session_id.clone();
                self.state.notice("🗜 Merangkum memori sesi…");
                self.spawn_background(async move {
                    let messages = emora_engine::memory_to_messages(&memory, memory.len());
                    facts
                        .extract_semantic_facts(&session_id, &messages, &llm)
                        .await;
                    "✓ Memori sesi diringkas & fakta penting berhasil disimpan durabel.".to_string()
                });
            }
            Err(e) => self.state.error(format!("✗ {e}")),
        }
    }

    fn copy_slash(&mut self) {
        let Some(text) = self.state.last_assistant().map(str::to_string) else {
            self.state.notice("Belum ada jawaban untuk disalin.");
            return;
        };
        let copied = copy_to_clipboard(&text);
        if copied {
            self.state
                .notice("✓ Jawaban terakhir disalin ke clipboard.");
        } else {
            let preview: String = text.chars().take(300).collect();
            self.state
                .notice(format!("Clipboard tidak tersedia. Pratinjau:\n{preview}"));
        }
    }

    fn toolset_slash(&mut self, args: &[String]) {
        match args.first().map(String::as_str) {
            None | Some("list") => {
                self.state
                    .notice(emora_core::toolset::status_summary(&self.root));
            }
            Some("on") | Some("off") => {
                let action = args[0].clone();
                let group = args.get(1).cloned().unwrap_or_default();
                if !emora_core::toolset::is_known_group(&group) {
                    self.state.error(format!("Grup tidak dikenal: {group}"));
                    return;
                }
                let cur = emora_core::toolset::get_active_groups(&self.root);
                let next: Vec<String> = if action == "on" {
                    let mut v = cur;
                    if !v.contains(&group) {
                        v.push(group.clone());
                    }
                    v
                } else {
                    cur.into_iter().filter(|g| g != &group).collect()
                };
                match emora_core::toolset::set_groups(&self.root, &next) {
                    Ok(_) => {
                        self.engine = None;
                        self.state.notice(format!(
                            "✓ Grup {group} {} — tool live tanpa restart.",
                            if action == "on" {
                                "diaktifkan"
                            } else {
                                "dinonaktifkan"
                            }
                        ));
                    }
                    Err(e) => self.state.error(format!("✗ {e}")),
                }
            }
            Some(preset) => match emora_core::toolset::apply_preset(&self.root, preset) {
                Ok(groups) => {
                    self.engine = None;
                    let count = filtered_registry(&self.root).names().len();
                    self.state.notice(format!(
                        "✓ Preset \"{preset}\" aktif — {count} tool live (tanpa restart). Grup: {}",
                        groups.join(", ")
                    ));
                }
                Err(e) => self.state.error(format!("✗ {e}")),
            },
        }
    }

    async fn model_slash(&mut self, cmd: &crate::slash::SlashCommand) {
        let store = ModelProfiles::new(&self.root);
        match cmd.args.first().map(String::as_str) {
            None => {
                let env = self.env();
                let profiles = store.list_profiles();
                let endpoints = store.list_custom_endpoints();
                if profiles.is_empty() && endpoints.is_empty() {
                    self.state.notice(
                        "Belum ada. Jalankan 'emora setup' atau /setup untuk menambah model.",
                    );
                    return;
                }
                let mut out = format_list(
                    &profiles,
                    env.get("MODEL_PROVIDER").unwrap_or(""),
                    env.get("MODEL_NAME").unwrap_or(""),
                );
                if !endpoints.is_empty() {
                    out.push_str("\nCustom endpoints:");
                    for (name, ep) in &endpoints {
                        out.push_str(&format!("\n  {name} ({})", ep.url));
                    }
                }
                out.push_str("\nPakai: /model <nama>");
                self.state.notice(out);
            }
            Some("save") => {
                let name = cmd.args.get(1).map(String::as_str).unwrap_or("");
                let env = self.env();
                let profile_env = ProfileEnv {
                    provider: env.get("MODEL_PROVIDER").unwrap_or("").into(),
                    api_key: env.get("MODEL_API").unwrap_or("").into(),
                    url: env.get("MODEL_URL").unwrap_or("").into(),
                    model: env.get("MODEL_NAME").unwrap_or("").into(),
                    compat: env.get("MODEL_COMPAT").unwrap_or("").into(),
                };
                match store.save_profile(name, &profile_env) {
                    Ok(_) => self
                        .state
                        .notice(format!("✓ Profile \"{name}\" tersimpan.")),
                    Err(e) => self.state.error(format!("✗ {e}")),
                }
            }
            Some("rm") | Some("remove") => {
                let name = cmd.args.get(1).map(String::as_str).unwrap_or("");
                let a = store.remove_profile(name);
                let b = store.remove_custom_endpoint(name);
                if a.is_ok() || b.is_ok() {
                    self.state.notice(format!("✓ \"{name}\" dihapus."));
                } else {
                    self.state
                        .error(format!("Profile/endpoint \"{name}\" tidak ada."));
                }
            }
            Some(_) => {
                // /model [use] <nama> → picker model realtime.
                let name = if cmd.args[0] == "use" {
                    cmd.args.get(1).cloned().unwrap_or_default()
                } else {
                    cmd.arg_str.clone()
                };
                self.open_model_picker(&store, &name).await;
            }
        }
    }

    async fn open_model_picker(&mut self, store: &ModelProfiles, name: &str) {
        let profiles = store.list_profiles();
        let endpoints = store.list_custom_endpoints();
        let (provider, url, api_key, compat) = if let Some(p) = profiles.get(name) {
            (
                p.provider.clone(),
                p.url.clone(),
                p.api_key.clone(),
                p.compat.clone(),
            )
        } else if let Some(ep) = endpoints.get(name) {
            (
                "custom".to_string(),
                ep.url.clone(),
                ep.api_key.clone(),
                ep.compat.clone(),
            )
        } else {
            self.state.error(format!(
                "Profile/endpoint \"{name}\" tidak ada. Ketik /model untuk daftar."
            ));
            return;
        };
        self.state
            .notice(format!("🔍 Mengambil daftar model {name}…"));
        let env = self.env();
        let mut models: Vec<String>;
        if provider == "custom" {
            let allow_lan = env.get("ALLOW_LAN_PROBE") == Some("true");
            models = fetch_custom_models(&url, &api_key, allow_lan)
                .await
                .into_iter()
                .map(|m| m.id)
                .collect();
            if models.is_empty() {
                if let Some(ep) = endpoints.get(name) {
                    models = ep.models.clone();
                }
            }
        } else {
            models = emora_provider::get_provider_models(
                &env,
                &provider,
                Some(&api_key),
                &self.root.join(".emora"),
            )
            .await
            .into_iter()
            .map(|m| m.id)
            .collect();
        }
        if models.is_empty() {
            self.state
                .error(format!("Tidak ada model ditemukan untuk \"{name}\"."));
            return;
        }
        self.state.picker = Some(ModelPicker {
            title: format!("Pilih model — {name} ({provider})"),
            models,
            index: 0,
            provider,
            url,
            api_key,
            compat,
            profile_name: name.to_string(),
        });
        self.state.view = View::ModelPicker;
    }

    fn apply_model_picker(&mut self) {
        let Some(picker) = self.state.picker.take() else {
            return;
        };
        let Some(model) = picker.models.get(picker.index).cloned() else {
            return;
        };
        let mut pairs = vec![
            ("MODEL_PROVIDER".to_string(), picker.provider.clone()),
            ("MODEL_NAME".to_string(), model.clone()),
        ];
        if !picker.url.is_empty() {
            pairs.push(("MODEL_URL".into(), picker.url.clone()));
        }
        if !picker.api_key.is_empty() {
            pairs.push(("MODEL_API".into(), picker.api_key.clone()));
        }
        if picker.provider == "custom" && !picker.compat.is_empty() {
            pairs.push(("MODEL_COMPAT".into(), picker.compat.clone()));
            let store = ModelProfiles::new(&self.root);
            let _ = store.add_custom_endpoint(
                &picker.profile_name,
                &picker.url,
                &picker.api_key,
                &picker.compat,
                std::slice::from_ref(&model),
            );
        }
        self.apply_config(&pairs);
        self.engine = None;
        let _ = self.build_engine();
        self.state.view = View::Chat;
        self.state
            .notice(format!("✓ Model aktif: {} / {model}", picker.provider));
    }

    async fn wizard_enter(&mut self) {
        let Some(mut wizard) = self.state.wizard.take() else {
            return;
        };
        match wizard.current_step() {
            WizardStep::Provider => {
                let choices = provider_choices();
                if let Some(c) = choices.get(wizard.option_index) {
                    wizard.choose_provider(&c.value);
                }
                wizard.advance();
            }
            WizardStep::ApiKey => {
                wizard.api_key = wizard.text_buffer.trim().to_string();
                wizard.advance();
            }
            WizardStep::Url => {
                wizard.url = wizard.text_buffer.trim().to_string();
                wizard.advance();
            }
            WizardStep::Model => {
                if let Some(c) = wizard.model_choices.get(wizard.option_index).cloned() {
                    if c.value == "__custom__" {
                        // Ketik manual: pakai text_buffer bila ada.
                        if wizard.text_buffer.trim().is_empty() {
                            self.state
                                .notice("Ketik nama model lalu Enter (atau pilih dari daftar).");
                            self.state.wizard = Some(wizard);
                            return;
                        }
                        wizard.model = wizard.text_buffer.trim().to_string();
                    } else {
                        wizard.model = c.value;
                    }
                }
                wizard.advance();
            }
            WizardStep::Confirm => {
                let agent_mode_set = Config::load(&self.root).get_raw("AGENT_MODE").is_some();
                let pairs = wizard.config_pairs(agent_mode_set);
                self.apply_config(&pairs);
                self.engine = None;
                let _ = self.build_engine();
                self.state.view = View::Chat;
                self.state.notice(format!(
                    "✓ Setup selesai — {} / {}",
                    wizard.provider.clone().unwrap_or_default(),
                    wizard.model
                ));
                return;
            }
        }
        // Masuk langkah model: muat pilihan model.
        if wizard.current_step() == WizardStep::Model && wizard.model_choices.is_empty() {
            let env = self.env();
            let provider = wizard.provider.clone().unwrap_or_default();
            let (choices, _def) =
                model_choices_for(&env, &provider, &self.root.join(".emora")).await;
            wizard.model_choices = choices;
        }
        self.state.wizard = Some(wizard);
    }

    fn handle_action(&mut self, action: Action) {
        // Approval prompt mengambil alih tombol.
        if self.state.approval.is_some() {
            let decision = match action {
                Action::Char('y') | Action::Char('Y') => Some(Approval::Approved),
                Action::Char('a') | Action::Char('A') => Some(Approval::AlwaysThisTurn),
                Action::Char('n') | Action::Char('N') | Action::Escape => Some(Approval::Denied),
                _ => None,
            };
            if let Some(d) = decision {
                self.state.approval = None;
                if let Some(reply) = self.approval_reply.take() {
                    let _ = reply.send(d);
                }
            }
            return;
        }

        match self.state.view.clone() {
            View::History { items, index } => match action {
                Action::HistoryPrev => {
                    let next = index.saturating_sub(1);
                    self.state.view = View::History { items, index: next };
                }
                Action::HistoryNext => {
                    let next = (index + 1).min(items.len().saturating_sub(1));
                    self.state.view = View::History { items, index: next };
                }
                Action::Submit => {
                    if let Some(item) = items.get(index).cloned() {
                        self.load_session_into_state(&item.id, &item.title);
                    }
                }
                Action::Escape | Action::CancelOrQuit => self.state.view = View::Chat,
                _ => {}
            },
            View::ModelPicker => match action {
                Action::HistoryPrev => {
                    if let Some(p) = &mut self.state.picker {
                        p.index = p.index.saturating_sub(1);
                    }
                }
                Action::HistoryNext => {
                    if let Some(p) = &mut self.state.picker {
                        p.index = (p.index + 1).min(p.models.len().saturating_sub(1));
                    }
                }
                Action::Submit => self.apply_model_picker(),
                Action::Escape | Action::CancelOrQuit => {
                    self.state.picker = None;
                    self.state.view = View::Chat;
                }
                _ => {}
            },
            View::Wizard => {
                // Enter ditangani async di loop utama (wizard_enter).
                if let Some(w) = &mut self.state.wizard {
                    match action {
                        Action::HistoryPrev => w.option_index = w.option_index.saturating_sub(1),
                        Action::HistoryNext => {
                            let max = match w.current_step() {
                                WizardStep::Provider => provider_choices().len(),
                                WizardStep::Model => w.model_choices.len(),
                                _ => 1,
                            };
                            w.option_index = (w.option_index + 1).min(max.saturating_sub(1));
                        }
                        Action::Char(c) => w.text_buffer.push(c),
                        Action::Backspace => {
                            w.text_buffer.pop();
                        }
                        Action::Escape if !w.back() => {
                            self.state.wizard = None;
                            self.state.view = View::Chat;
                        }
                        Action::Escape => {}
                        _ => {}
                    }
                }
            }
            View::Chat => match action {
                Action::Submit => {
                    // Submit ditangani async di loop utama.
                }
                Action::Newline => self.state.insert_char('\n'),
                Action::CancelOrQuit => {
                    if self.state.busy {
                        if let Some(cancel) = &self.cancel {
                            cancel.cancel();
                        }
                        self.state.notice("⏹ Membatalkan…");
                    } else {
                        self.state.quit = true;
                    }
                }
                Action::Quit => self.state.quit = true,
                Action::Escape => {
                    if self.state.busy {
                        if let Some(cancel) = &self.cancel {
                            cancel.cancel();
                        }
                    } else {
                        self.state.clear_input();
                    }
                }
                Action::HistoryPrev => self.state.history_prev(),
                Action::HistoryNext => self.state.history_next(),
                Action::ScrollUp => self.state.scroll_up(5),
                Action::ScrollDown => self.state.scroll_down(5),
                Action::CursorLeft => self.state.cursor = self.state.cursor.saturating_sub(1),
                Action::CursorRight => {
                    let max = self.state.input.chars().count();
                    self.state.cursor = (self.state.cursor + 1).min(max);
                }
                Action::CursorHome => self.state.cursor = 0,
                Action::CursorEnd => self.state.cursor = self.state.input.chars().count(),
                Action::Backspace => self.state.backspace(),
                Action::Delete => self.state.delete(),
                Action::DeleteWord => self.state.delete_word_before(),
                Action::ClearLine => self.state.clear_input(),
                Action::Complete => {
                    let suggestions = crate::state::slash_suggestions(&self.state.input);
                    if let Some(first) = suggestions.first() {
                        self.state.input = format!("{first} ");
                        self.state.cursor = self.state.input.chars().count();
                    }
                }
                Action::Char(c) => self.state.insert_char(c),
                Action::None => {}
            },
        }
    }
}

fn env_snapshot(root: &Path, extra: &[(String, String)]) -> Env {
    let cfg = Config::load(root);
    let mut vars: HashMap<String, String> = HashMap::new();
    for key in cfg.keys() {
        if let Some(v) = cfg.get_raw(&key) {
            vars.insert(key, v);
        }
    }
    for (k, v) in std::env::vars() {
        vars.insert(k, v);
    }
    for (k, v) in extra {
        vars.insert(k.clone(), v.clone());
    }
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    Env::from_pairs(pairs)
}

fn filtered_registry(root: &Path) -> ToolRegistry {
    let active = emora_core::toolset::active_tool_names(root);
    let mut reg = ToolRegistry::new();
    macro_rules! add {
        ($name:literal, $tool:expr) => {
            if active.contains($name) {
                reg.register(Box::new($tool));
            }
        };
    }
    add!("read_file", emora_tools::file_tools::ReadFile);
    add!("write_file", emora_tools::file_tools::WriteFile);
    add!("list_files", emora_tools::file_tools::ListFiles);
    add!("datetime", emora_tools::datetime::Datetime);
    add!("todo_write", emora_tools::todo::TodoWrite);
    add!("bash", emora_tools::bash::Bash);
    add!("search_text", emora_tools::search::SearchText);
    add!("patch", emora_tools::patch::Patch);
    add!("undo", emora_tools::undo::Undo);
    add!("redo", emora_tools::undo::Redo);
    reg
}

fn tool_definitions(registry: &ToolRegistry) -> Vec<ToolDefinition> {
    registry
        .names()
        .into_iter()
        .filter_map(|name| registry.get(name))
        .map(|t| ToolDefinition::new(t.name(), t.description(), t.schema()))
        .collect()
}

fn list_skill_names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root.join("skill"))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn copy_to_clipboard(text: &str) -> bool {
    let candidates: &[(&str, &[&str])] = if Path::new("/data/data/com.termux").exists() {
        &[("termux-clipboard-set", &[])]
    } else {
        &[
            ("xclip", &["-selection", "clipboard"]),
            ("wl-copy", &[]),
            ("pbcopy", &[]),
        ]
    };
    for (cmd, args) in candidates {
        if let Ok(mut child) = std::process::Command::new(cmd)
            .args(*args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().map(|s| s.success()).unwrap_or(false) {
                return true;
            }
        }
    }
    false
}

/// `runTUI({resumeSession})` tui/index.js.
pub async fn run_tui(root: &Path, resume_session: Option<String>) -> ExitCode {
    if !std::io::stdout().is_terminal() {
        eprintln!("\n  ✗ TUI EMORA butuh terminal interaktif (TTY).");
        eprintln!("  Kalau lagi jalan lewat pipe/script, pakai 'emora repl' atau 'emora run' sebagai gantinya.\n");
        return ExitCode::FAILURE;
    }
    let env = env_snapshot(root, &[]);
    let memory_dir = env
        .get("EMORA_MEMORY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("memory"));
    let store = SessionStore::new(&memory_dir);
    let (session_id, session_title, initial) = match &resume_session {
        Some(id) => match store.get_session(id) {
            Some(info) => {
                let msgs = store.load_session(id);
                (
                    id.clone(),
                    if info.name.is_empty() {
                        "Sesi baru".to_string()
                    } else {
                        info.name
                    },
                    msgs,
                )
            }
            None => {
                eprintln!("\n  ✗ Session tidak ditemukan: {id}\n");
                return ExitCode::FAILURE;
            }
        },
        None => match store.create_session(Some("Sesi baru")) {
            Ok(s) => (s.id, "Sesi baru".to_string(), Vec::new()),
            Err(e) => {
                eprintln!("\n  ✗ Gagal membuat sesi: {e}\n");
                return ExitCode::FAILURE;
            }
        },
    };

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let mut state = AppState::new(session_id.clone(), session_title);
    state.mode = get_mode(root);
    for m in initial {
        let role = if m.role == "user" {
            Role::User
        } else {
            Role::Assistant
        };
        state.push(role, m.content);
    }
    let mut app = TuiApp {
        root: root.to_path_buf(),
        env_extra: Vec::new(),
        state,
        engine: None,
        cancel: None,
        events_tx: tx,
        approval_reply: None,
        reveal: None,
        started: std::time::Instant::now(),
    };
    if let Err(e) = app.build_engine() {
        eprintln!("\n  ✗ Gagal menyiapkan provider AI: {e}");
        eprintln!("  Jalankan emora setup buat konfigurasi provider dulu.\n");
        return ExitCode::FAILURE;
    }

    enable_raw_mode().ok();
    let mut stdout = std::io::stdout();
    let _ = stdout.execute(EnterAlternateScreen);
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(_) => {
            disable_raw_mode().ok();
            return ExitCode::FAILURE;
        }
    };

    loop {
        let _ = terminal.draw(|f| draw(f, &app.state));
        if app.state.quit {
            break;
        }
        // Event app (ask selesai, tool event, approval, background).
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AppEvent::Chat(ChatEvent::ToolUse { name, .. }) => {
                    app.state.busy_label = format!("🔧 {name}…");
                }
                AppEvent::Chat(ChatEvent::ToolResult { name, duration_ms }) => {
                    app.state
                        .push(Role::Tool, format!("✓ {name} ({duration_ms}ms)"));
                }
                AppEvent::Chat(ChatEvent::SkillRead { name }) => {
                    app.state.push(Role::Tool, format!("📖 skill: {name}"));
                }
                AppEvent::ApprovalRequest { tool, args, reply } => {
                    let preview: String = args.to_string().chars().take(160).collect();
                    app.state.approval = Some(crate::state::ApprovalPrompt {
                        tool,
                        args_preview: preview,
                    });
                    app.approval_reply = Some(reply);
                }
                AppEvent::AskDone(Ok(answer)) => {
                    app.state.busy = false;
                    app.cancel = None;
                    if app.state.stream && answer.chars().count() > 40 {
                        app.state.push(Role::Assistant, "");
                        app.reveal = Some(answer);
                    } else {
                        app.state.push(Role::Assistant, answer);
                    }
                }
                AppEvent::AskDone(Err(msg)) => {
                    app.state.busy = false;
                    app.cancel = None;
                    app.state
                        .error(format!("✗ {}", msg.lines().next().unwrap_or("")));
                }
                AppEvent::BackgroundDone(out) => {
                    app.state.push(Role::Assistant, out);
                }
            }
        }
        // Typewriter reveal.
        if let Some(rest) = app.reveal.take() {
            let take: String = rest.chars().take(24).collect();
            let remaining: String = rest.chars().skip(24).collect();
            if let Some(last) = app.state.messages.last_mut() {
                last.content.push_str(&take);
            }
            if !remaining.is_empty() {
                app.reveal = Some(remaining);
            }
        }

        if event::poll(Duration::from_millis(50)).unwrap_or(false) {
            if let Ok(Event::Key(key)) = event::read() {
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                let action = map_key(key);
                if action == Action::Submit {
                    match app.state.view {
                        View::Wizard => app.wizard_enter().await,
                        View::Chat => {
                            let text = app.state.take_input();
                            if !text.is_empty() {
                                if text.starts_with('/') && parse_slash(&text).is_some() {
                                    app.handle_slash(&text).await;
                                } else {
                                    app.submit_chat(text);
                                }
                            }
                        }
                        _ => app.handle_action(action),
                    }
                } else if action == Action::Char('c')
                    && key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL)
                {
                    app.handle_action(Action::CancelOrQuit);
                } else {
                    app.handle_action(action);
                }
            }
        }
    }

    disable_raw_mode().ok();
    let _ = terminal.backend_mut().execute(LeaveAlternateScreen);
    let _ = terminal.show_cursor();

    // Ringkasan keluar (tui/index.js cleanup).
    println!("\x1b[2J\x1b[H");
    if !app.state.had_conversation {
        println!("\n  Goodbye! 👋");
        println!("  Sampai jumpa di sesi berikutnya.\n");
    } else {
        let dur = app.started.elapsed().as_secs();
        println!("\n  Resume conversation with:");
        println!("    emora -r {}\n", app.state.session_id);
        println!("  Session:        {}", app.state.session_id);
        println!(
            "  Title:          {}",
            app.state.session_title.chars().take(70).collect::<String>()
        );
        println!("  Duration:       {dur}s");
        println!("  Messages:       {}\n", app.state.messages.len());
    }
    println!(
        "\n\x1b[36mResume this conversation with: \x1b[1memora -r {}\x1b[0m\n",
        app.state.session_id
    );
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_snapshot_and_registry() {
        let dir = std::env::temp_dir().join(format!("emora-tui-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.yml"), "MODEL_PROVIDER: groq\n").unwrap();
        let env = env_snapshot(&dir, &[("MODEL_NAME".into(), "x".into())]);
        assert_eq!(env.get("MODEL_PROVIDER"), Some("groq"));
        assert_eq!(env.get("MODEL_NAME"), Some("x"));
        assert_eq!(filtered_registry(&dir).names().len(), 10);
        std::fs::remove_dir_all(dir).ok();
    }
}
