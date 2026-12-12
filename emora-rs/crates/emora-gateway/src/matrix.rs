//! Matrix — port `gateway/matrix/index.js` tanpa matrix-js-sdk:
//! Client-Server API langsung, sync long-poll loop, kirim m.text.
//! Token langsung dipakai (tanpa login), tanpa E2EE/typing/join otomatis
//! — sama seperti JS. Literal `\n` quirk JS diperbaiki jadi newline asli.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use emora_engine::BoxFuture;

use crate::config::PlatformConfig;
use crate::handler::{ChatHandler, CommandOutcome, TurnUi};
use crate::session::{approval_content, split_message};

pub const MATRIX_LIMIT: usize = 3000;
const HELP: &str = "⎔ *Perintah EMORA (Matrix)*\n`/status` `/reset` `/mode <safe|autonomous>`\n`/yes` `/no`\n`/<nama_skill>` — jalankan skill/command apa pun (bawaan/plugin) langsung";
const RESERVED: &[&str] = &["status", "reset", "yes", "no", "mode", "help"];

#[derive(Clone)]
pub struct MatrixClient {
    http: reqwest::Client,
    base: String,
    access_token: String,
    pub user_id: String,
}

impl MatrixClient {
    pub fn new(base_url: &str, access_token: &str, user_id: &str) -> Self {
        MatrixClient {
            http: reqwest::Client::new(),
            base: base_url.trim_end_matches('/').to_string(),
            access_token: access_token.to_string(),
            user_id: user_id.to_string(),
        }
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.access_token)
            .query(query);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|m| m.as_str()).map(str::to_string))
                .unwrap_or_else(|| status.to_string());
            return Err(msg);
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    pub async fn sync(&self, since: Option<&str>, initial: bool) -> Result<Value, String> {
        let mut query: Vec<(&str, String)> = vec![("timeout", "30000".into())];
        if let Some(since) = since {
            query.push(("since", since.to_string()));
        }
        if initial {
            query.push((
                "filter",
                json!({"room": {"timeline": {"limit": 1}}}).to_string(),
            ));
        }
        self.request(
            reqwest::Method::GET,
            "/_matrix/client/v3/sync",
            &query,
            None,
        )
        .await
    }

    pub async fn send_text(&self, room_id: &str, text: &str) -> Result<(), String> {
        for chunk in split_message(text, MATRIX_LIMIT) {
            let txn = emora_engine::random_uuid();
            let path = format!(
                "/_matrix/client/v3/rooms/{}/send/m.room.message/{txn}",
                url_encode(room_id)
            );
            self.request(
                reqwest::Method::PUT,
                &path,
                &[],
                Some(json!({"msgtype": "m.text", "body": chunk})),
            )
            .await?;
        }
        Ok(())
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Event timeline yang layak diproses → (room_id, sender, body).
pub fn parse_sync_events(sync: &Value, own_user_id: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let Some(joined) = sync.pointer("/rooms/join").and_then(|v| v.as_object()) else {
        return out;
    };
    for (room_id, room) in joined {
        let Some(events) = room.pointer("/timeline/events").and_then(|v| v.as_array()) else {
            continue;
        };
        for event in events {
            if event.get("type").and_then(|v| v.as_str()) != Some("m.room.message") {
                continue;
            }
            let sender = event.get("sender").and_then(|v| v.as_str()).unwrap_or("");
            if sender == own_user_id {
                continue;
            }
            let content = event.get("content").cloned().unwrap_or(Value::Null);
            if content.get("msgtype").and_then(|v| v.as_str()) != Some("m.text") {
                continue;
            }
            let body = content
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if body.is_empty() {
                continue;
            }
            out.push((room_id.clone(), sender.to_string(), body));
        }
    }
    out
}

pub struct MatrixChannel {
    cfg: PlatformConfig,
    handler: Arc<ChatHandler>,
    client: Option<MatrixClient>,
    running: AtomicBool,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl MatrixChannel {
    pub fn new(cfg: PlatformConfig, handler: Arc<ChatHandler>) -> Arc<Self> {
        let base = cfg.field("baseUrl").unwrap_or("").to_string();
        let token = cfg.field("accessToken").unwrap_or("").to_string();
        let user_id = cfg.field("userId").unwrap_or("").to_string();
        let client = if base.is_empty() || token.is_empty() || user_id.is_empty() {
            None
        } else {
            Some(MatrixClient::new(&base, &token, &user_id))
        };
        Arc::new(MatrixChannel {
            cfg,
            handler,
            client,
            running: AtomicBool::new(false),
            task: Mutex::new(None),
        })
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.client.is_none() {
            // JS: log + return diam-diam.
            eprintln!("[gateway:matrix] Konfigurasi Matrix tidak lengkap.");
            return Ok(());
        }
        self.register_hub();
        self.running.store(true, Ordering::SeqCst);
        let ch = self.clone();
        let task = tokio::spawn(async move {
            ch.sync_loop().await;
        });
        *self.task.lock().unwrap() = Some(task);
        Ok(())
    }

    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
        self.handler.hub.unregister("matrix");
    }

    pub fn status(&self) -> (bool, String) {
        if self.client.is_none() {
            return (false, "belum login".into());
        }
        (
            self.running.load(Ordering::SeqCst),
            format!("{} chat aktif", self.handler.turns.active_chat_count()),
        )
    }

    pub async fn send_text(&self, room_id: &str, text: &str) -> Result<(), String> {
        match &self.client {
            Some(client) => client.send_text(room_id, text).await,
            None => Err("Matrix belum terkonfigurasi.".into()),
        }
    }

    fn register_hub(self: &Arc<Self>) {
        let hub = &self.handler.hub;
        hub.register_session_map("matrix", self.handler.sessions.clone());
        let ch = self.clone();
        hub.register_text_sender(
            "matrix",
            Arc::new(move |chat_id, text| {
                let ch = ch.clone();
                Box::pin(async move { ch.send_text(&chat_id, &text).await })
            }),
        );
    }

    async fn sync_loop(self: Arc<Self>) {
        let client = self.client.clone().unwrap();
        let mut since: Option<String> = None;
        let mut initial = true;
        let mut backoff = 1u64;
        while self.running.load(Ordering::SeqCst) {
            match client.sync(since.as_deref(), initial).await {
                Ok(sync) => {
                    backoff = 1;
                    // Initial sync tidak diproses (timeline limit 1, hindari
                    // memproses ulang pesan lama setelah restart — JS
                    // memprosesnya; divergensi perbaikan).
                    if !initial {
                        for (room_id, sender, body) in parse_sync_events(&sync, &client.user_id) {
                            let ch = self.clone();
                            tokio::spawn(async move {
                                ch.handle_message(room_id, sender, body).await;
                            });
                        }
                    }
                    initial = false;
                    since = sync
                        .get("next_batch")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                }
                Err(e) => {
                    if !self.running.load(Ordering::SeqCst) {
                        break;
                    }
                    eprintln!("[gateway:matrix] sync gagal: {e}; retry {backoff}s");
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(60);
                }
            }
        }
    }

    async fn handle_message(self: Arc<Self>, room_id: String, sender: String, body: String) {
        if !self.cfg.is_allowed(&sender) {
            return;
        }
        let handler = &self.handler;
        if body.starts_with('/') {
            let cmd = body
                .strip_prefix('/')
                .unwrap_or_default()
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_lowercase();
            if !RESERVED.contains(&cmd.as_str()) {
                let candidates =
                    emora_extensions::skill::resolve_candidates(&handler.deps.root, &cmd);
                if candidates.is_empty() {
                    let _ = self
                        .send_text(&room_id, &format!("ℹ Perintah `/{cmd}` gak dikenal."))
                        .await;
                    return;
                }
                // Skill → prompt utuh di bawah.
            } else if cmd == "help" {
                let _ = self.send_text(&room_id, HELP).await;
                return;
            } else {
                match handler.gateway_command(&room_id, Some(&sender), &body, false) {
                    CommandOutcome::Reply(reply) => {
                        if !reply.is_empty() {
                            let _ = self.send_text(&room_id, &reply).await;
                        }
                        return;
                    }
                    CommandOutcome::NotCommand => return,
                }
            }
        }
        let session_id = handler.session_for(&room_id);
        handler
            .run_prompt(
                &room_id,
                Some(&sender),
                &session_id,
                &body,
                Arc::new(self.ui_for(&room_id)),
                approval_content,
                |t| t.to_string(),
                Some("*Tools yang dipakai:*"),
                "⚠️ Agent tidak menghasilkan balasan.",
            )
            .await;
    }

    fn ui_for(self: &Arc<Self>, room_id: &str) -> TurnUi {
        let ch = self.clone();
        let room = room_id.to_string();
        let send = Arc::new(move |text: String| {
            let ch = ch.clone();
            let room = room.clone();
            Box::pin(async move { ch.send_text(&room, &text).await })
                as BoxFuture<'static, Result<(), String>>
        });
        let ch2 = self.clone();
        let room2 = room_id.to_string();
        TurnUi {
            send,
            approval: Arc::new(move |content, nonce| {
                let ch = ch2.clone();
                let room = room2.clone();
                Box::pin(async move {
                    let short: String = nonce.chars().take(8).collect();
                    let _ = ch
                        .send_text(
                            &room,
                            &format!(
                                "{content}\n\nKetik \"/yes\" untuk menyetujui atau \"/no\" untuk menolak. (Sesi: {short})."
                            ),
                        )
                        .await;
                })
            }),
            progress: Arc::new(|_| Box::pin(async {})),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_events_filters() {
        let sync = json!({
            "next_batch": "s2",
            "rooms": {"join": {"!room:server": {"timeline": {"events": [
                {"type": "m.room.message", "sender": "@budi:server",
                 "content": {"msgtype": "m.text", "body": "halo"}},
                {"type": "m.room.message", "sender": "@emora:server",
                 "content": {"msgtype": "m.text", "body": "diri sendiri"}},
                {"type": "m.room.message", "sender": "@budi:server",
                 "content": {"msgtype": "m.notice", "body": "notice"}},
                {"type": "m.room.member", "sender": "@budi:server", "content": {}}
            ]}}}}
        });
        let events = parse_sync_events(&sync, "@emora:server");
        assert_eq!(
            events,
            vec![(
                "!room:server".to_string(),
                "@budi:server".to_string(),
                "halo".to_string()
            )]
        );
    }
}
