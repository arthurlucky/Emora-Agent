//! Chat API: POST /api/chat + /api/chat/stream (SSE) — port bagian
//! chat `webui/server.js` di atas `core/cmd.js` (handle_core_command
//! Fase 7) dan engine ask().
//!
//! Parity JS: approval tanpa callback (autonomous), event engine
//! diterjemahkan ke event SSE yang sama, jawaban akhir dipotong
//! 8 char tiap 12ms sebagai `stream_token` palsu. Divergensi: potong
//! per char Unicode (JS memotong UTF-16 code unit, bisa membelah
//! surrogate pair); `tool_result.result` kosong karena ChatEvent Rust
//! hanya membawa durasi, bukan teks hasil tool.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use emora_engine::{AskOptions, ChatEngine, ChatEvent, Mode};
use emora_gateway::handler::{handle_core_command, CoreOutcome};

use crate::state::WebState;
use crate::util::{err, ok, parse_body, truthy_str};

pub const HELP_TEXT: &str = "📚 Perintah yang tersedia:\n\
/new — buat sesi baru\n\
/sesi [id] — lihat / pindah sesi aktif\n\
/clear — hapus riwayat sesi ini + buat sesi baru\n\
/sesilist — daftar semua sesi\n\
/sesiinfo <uuid> — info satu sesi\n\
/sesidel <uuid> — hapus sesi\n\
/plugin list|disable|enable|reload|install — kelola tool/plugin\n\
/artifact list|get|delete — kelola artifact sesi ini\n\
/learn <nama_skill> — susun skill dari riwayat sesi ini\n\
/exit — akhiri sesi (buat sesi baru)";

/// Hasil core command untuk chat WebUI.
pub enum CommandReply {
    /// Bukan perintah; lanjut ke ask().
    None,
    /// /exit|/quit: sesi baru dibuat, action 'clear'.
    Clear { new_session_id: String },
    /// Balasan langsung; new_session_id hanya bila sesi berubah.
    Reply {
        content: String,
        new_session_id: Option<String>,
    },
}

/// `handleCommand(message, state)` server.js: state sesi dimutasi
/// handler, perubahan sesi dilaporkan sebagai newSessionId.
pub async fn run_command(
    state: &Arc<WebState>,
    session_id: &str,
    message: &str,
) -> Result<CommandReply, String> {
    let deps = state.deps();
    let mut current = session_id.to_string();
    match handle_core_command(&deps, &mut current, message).await {
        CoreOutcome::NotCommand => Ok(CommandReply::None),
        CoreOutcome::Exit => {
            let new_session = state
                .session_store()
                .create_session(None)
                .map_err(|e| e.to_string())?;
            Ok(CommandReply::Clear {
                new_session_id: new_session.id,
            })
        }
        // JS: action 'help' tidak ditangani server.js sehingga /help
        // jatuh ke ask(); spesifikasi Fase 8 meminta balasan command.
        CoreOutcome::Help => Ok(CommandReply::Reply {
            content: HELP_TEXT.to_string(),
            new_session_id: None,
        }),
        CoreOutcome::Reply(content) => Ok(CommandReply::Reply {
            content,
            new_session_id: (current != session_id).then_some(current),
        }),
    }
}

fn command_json(reply: &CommandReply) -> Value {
    match reply {
        CommandReply::Clear { new_session_id } => json!({
            "type": "command",
            "action": "clear",
            "content": "Session cleared.",
            "newSessionId": new_session_id,
        }),
        CommandReply::Reply {
            content,
            new_session_id,
        } => {
            let mut v = json!({
                "type": "command",
                "action": "reply",
                "content": content,
            });
            if let Some(id) = new_session_id {
                v["newSessionId"] = json!(id);
            }
            v
        }
        CommandReply::None => json!(null),
    }
}

/// Terjemahkan ChatEvent engine ke event SSE server.js.
fn event_jsons(event: ChatEvent) -> Vec<Value> {
    match event {
        ChatEvent::SkillRead { name } => vec![
            json!({"type": "skill_use", "skill": name}),
            json!({"type": "thinking", "text": format!("Menggunakan skill: {name}")}),
        ],
        ChatEvent::ToolUse { name, args } => vec![
            json!({"type": "tool_use", "tool": name, "args": args}),
            json!({"type": "thinking", "text": format!("Memanggil alat: {name}...")}),
        ],
        ChatEvent::ToolResult { name, .. } => vec![
            json!({"type": "tool_result", "tool": name, "result": ""}),
            json!({"type": "thinking", "text": format!("Memproses hasil dari {name}...")}),
        ],
    }
}

/// Jalankan ask() di thread blocking (pola gateway run_ask_blocking:
/// callback event sinkron, tool execute sinkron di dalam ask async).
/// Event diteruskan ke channel SSE bila ada.
pub async fn ask_blocking(
    engine: ChatEngine,
    session_id: String,
    input: String,
    env_override: HashMap<String, String>,
    event_tx: Option<mpsc::UnboundedSender<Value>>,
) -> Result<String, String> {
    let handle = tokio::runtime::Handle::current();
    let join = tokio::task::spawn_blocking(move || {
        let mut on_event = |event: ChatEvent| {
            if let Some(tx) = &event_tx {
                for v in event_jsons(event) {
                    let _ = tx.send(v);
                }
            }
        };
        let opts = AskOptions {
            on_event: if event_tx.is_some() {
                Some(&mut on_event)
            } else {
                None
            },
            // Parity JS: tanpa callback approval (autonomous).
            on_approval: None,
            mode: Mode::Autonomous,
            cancel: None,
            env_override,
        };
        match handle.block_on(engine.ask(&session_id, &input, opts)) {
            Ok(text) => Ok(text),
            Err(e) => Err(e.message),
        }
    });
    match join.await {
        Ok(r) => r,
        Err(e) => Err(format!("turn task gagal: {e}")),
    }
}

/// Bangun engine per sesi dari deps aktif (getLLM JS yang lazy:
/// error provider muncul sebagai error chat, bukan gagal start).
pub fn build_engine(state: &Arc<WebState>, session_id: &str) -> Result<ChatEngine, String> {
    let deps = state.deps();
    (deps.engine_factory)(session_id)
}

/// Stream SSE dari channel event JSON: frame `data: {json}\n\n` saja.
pub fn sse_from_channel(
    rx: mpsc::UnboundedReceiver<Value>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|v| (Ok(Event::default().data(v.to_string())), rx))
    });
    Sse::new(stream)
}

// ── POST /api/chat ──────────────────────────────────────────────────────────

pub async fn chat(State(state): State<Arc<WebState>>, headers: HeaderMap, body: Bytes) -> Response {
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return chat_error(&e),
    };
    let (Some(session_id), Some(message)) =
        (truthy_str(&body, "sessionId"), truthy_str(&body, "message"))
    else {
        return err(StatusCode::BAD_REQUEST, "sessionId and message required");
    };
    let session_id = session_id.to_string();
    let message = message.to_string();

    state
        .session_store()
        .touch_session(&session_id, Some(&message));

    match run_command(&state, &session_id, &message).await {
        Ok(CommandReply::None) => {}
        Ok(reply) => return ok(command_json(&reply)),
        Err(e) => return chat_error(&e),
    }

    let engine = match build_engine(&state, &session_id) {
        Ok(e) => e,
        Err(e) => return chat_error(&e),
    };
    match ask_blocking(engine, session_id.clone(), message, HashMap::new(), None).await {
        Ok(content) => ok(json!({"type": "chat", "content": content, "sessionId": session_id})),
        Err(e) => chat_error(&e),
    }
}

fn chat_error(message: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(json!({"type": "error", "content": format!("Error: {message}")})),
    )
        .into_response()
}

// ── POST /api/chat/stream ───────────────────────────────────────────────────

pub async fn chat_stream(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Validasi sebelum header SSE: 400 JSON persis JS.
    let body = match parse_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    let (Some(session_id), Some(message)) =
        (truthy_str(&body, "sessionId"), truthy_str(&body, "message"))
    else {
        return err(StatusCode::BAD_REQUEST, "sessionId and message required");
    };
    let session_id = session_id.to_string();
    let message = message.to_string();

    let (tx, rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let send = |v: Value| {
            let _ = tx.send(v);
        };
        state
            .session_store()
            .touch_session(&session_id, Some(&message));

        match run_command(&state, &session_id, &message).await {
            Ok(CommandReply::None) => {}
            Ok(reply) => {
                send(command_json(&reply));
                return;
            }
            Err(e) => {
                send(json!({"type": "error", "content": format!("Error: {e}")}));
                return;
            }
        }

        // getLLM() JS sebelum event thinking pertama.
        let engine = match build_engine(&state, &session_id) {
            Ok(e) => e,
            Err(e) => {
                send(json!({"type": "error", "content": format!("Error: {e}")}));
                return;
            }
        };

        send(json!({"type": "thinking", "text": "Menganalisis masukan..."}));
        let result = ask_blocking(
            engine,
            session_id.clone(),
            message,
            HashMap::new(),
            Some(tx.clone()),
        )
        .await;
        match result {
            Ok(content) => {
                send(json!({"type": "thinking", "text": "Menyusun tanggapan akhir..."}));
                // Token palsu: potong 8 char tiap 12ms (per char Unicode).
                let chars: Vec<char> = content.chars().collect();
                for chunk in chars.chunks(8) {
                    let text: String = chunk.iter().collect();
                    send(json!({"type": "stream_token", "content": text}));
                    tokio::time::sleep(Duration::from_millis(12)).await;
                }
                send(json!({"type": "done", "content": content, "sessionId": session_id}));
            }
            Err(e) => {
                send(json!({"type": "error", "content": format!("Error: {e}")}));
            }
        }
    });

    sse_from_channel(rx).into_response()
}
