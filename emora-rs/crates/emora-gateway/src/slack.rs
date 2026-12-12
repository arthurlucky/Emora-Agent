//! Slack — port `gateway/slack/index.js` tanpa @slack/bolt: Socket Mode
//! manual (apps.connections.open + websocket + ack envelope) dan
//! chat.postMessage. Approval Block Kit + interactive payload.
//! Balasan selalu top-level (tanpa thread_ts), sama seperti JS.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use emora_engine::BoxFuture;

use crate::config::PlatformConfig;
use crate::handler::{ChatHandler, CommandOutcome, TurnUi};
use crate::session::{approval_content, split_message};

pub const SLACK_LIMIT: usize = 3000;
const HELP: &str = "⎔ *Perintah EMORA (Slack)*\n`/status` `/reset` `/mode <safe|autonomous>`\n`/<nama_skill>` — jalankan skill/command apa pun (bawaan/plugin) langsung\nKetik pesan biasa untuk ngobrol dengan EMORA.";
const RESERVED: &[&str] = &["status", "reset", "mode", "help"];

#[derive(Clone)]
pub struct SlackClient {
    http: reqwest::Client,
    base: String,
    bot_token: String,
    app_token: String,
}

impl SlackClient {
    pub fn new(bot_token: &str, app_token: &str) -> Self {
        let base = std::env::var("EMORA_SLACK_API_BASE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://slack.com/api".into());
        Self::with_base(bot_token, app_token, &base)
    }

    pub fn with_base(bot_token: &str, app_token: &str, base: &str) -> Self {
        SlackClient {
            http: reqwest::Client::new(),
            base: base.trim_end_matches('/').to_string(),
            bot_token: bot_token.to_string(),
            app_token: app_token.to_string(),
        }
    }

    async fn api(&self, method: &str, token: &str, body: Value) -> Result<Value, String> {
        let resp = self
            .http
            .post(format!("{}/{method}", self.base))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let value: Value = resp.json().await.map_err(|e| e.to_string())?;
        if value.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(value)
        } else {
            Err(value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Slack API error")
                .to_string())
        }
    }

    pub async fn open_socket(&self) -> Result<String, String> {
        let value = self
            .api("apps.connections.open", &self.app_token.clone(), json!({}))
            .await?;
        value
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| "apps.connections.open tidak mengembalikan url".into())
    }

    pub async fn post_message(
        &self,
        channel: &str,
        text: &str,
        blocks: Option<Value>,
    ) -> Result<Value, String> {
        let mut body = json!({"channel": channel, "text": text});
        if let Some(blocks) = blocks {
            body["blocks"] = blocks;
        }
        self.api("chat.postMessage", &self.bot_token.clone(), body)
            .await
    }

    pub async fn send_text(&self, channel: &str, text: &str) -> Result<(), String> {
        for chunk in split_message(text, SLACK_LIMIT) {
            self.post_message(channel, &chunk, None).await?;
        }
        Ok(())
    }

    pub async fn respond(&self, response_url: &str, payload: Value) -> Result<(), String> {
        self.http
            .post(response_url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub fn approval_blocks(content: &str, nonce: &str) -> Value {
    json!([
        {"type": "section", "text": {"type": "mrkdwn", "text": content}},
        {"type": "actions", "elements": [
            {"type": "button", "text": {"type": "plain_text", "text": "Izinkan"},
             "style": "primary", "action_id": format!("emora_approve_{nonce}"), "value": nonce},
            {"type": "button", "text": {"type": "plain_text", "text": "Tolak"},
             "style": "danger", "action_id": format!("emora_deny_{nonce}"), "value": nonce}
        ]}
    ])
}

pub struct SlackChannel {
    cfg: PlatformConfig,
    handler: Arc<ChatHandler>,
    client: Option<SlackClient>,
    running: AtomicBool,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl SlackChannel {
    pub fn new(cfg: PlatformConfig, handler: Arc<ChatHandler>) -> Arc<Self> {
        let bot = cfg.field("botToken").unwrap_or("").to_string();
        let app = cfg.field("appToken").unwrap_or("").to_string();
        let client = if bot.is_empty() || app.is_empty() {
            None
        } else {
            Some(SlackClient::new(&bot, &app))
        };
        Arc::new(SlackChannel {
            cfg,
            handler,
            client,
            running: AtomicBool::new(false),
            task: Mutex::new(None),
        })
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.client.is_none() {
            eprintln!("[gateway:slack] Slack Bot Token atau App Token belum dikonfigurasi.");
            return Ok(());
        }
        self.register_hub();
        self.running.store(true, Ordering::SeqCst);
        let ch = self.clone();
        let task = tokio::spawn(async move {
            ch.socket_loop().await;
        });
        *self.task.lock().unwrap() = Some(task);
        Ok(())
    }

    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
        self.handler.hub.unregister("slack");
    }

    pub fn status(&self) -> (bool, String) {
        if self.client.is_none() {
            return (false, "belum terkonfigurasi".into());
        }
        (
            self.running.load(Ordering::SeqCst),
            format!("{} channel aktif", self.handler.turns.active_chat_count()),
        )
    }

    pub async fn send_text(&self, channel: &str, text: &str) -> Result<(), String> {
        match &self.client {
            Some(client) => client.send_text(channel, text).await,
            None => Err("Slack belum terkonfigurasi.".into()),
        }
    }

    fn register_hub(self: &Arc<Self>) {
        let hub = &self.handler.hub;
        hub.register_session_map("slack", self.handler.sessions.clone());
        let ch = self.clone();
        hub.register_text_sender(
            "slack",
            Arc::new(move |chat_id, text| {
                let ch = ch.clone();
                Box::pin(async move { ch.send_text(&chat_id, &text).await })
            }),
        );
    }

    async fn socket_loop(self: Arc<Self>) {
        let client = self.client.clone().unwrap();
        let mut backoff = 1u64;
        while self.running.load(Ordering::SeqCst) {
            match self.connect_once(&client).await {
                Ok(()) => backoff = 1,
                Err(e) => {
                    if self.running.load(Ordering::SeqCst) {
                        eprintln!("[gateway:slack] socket putus: {e}; reconnect {backoff}s");
                    }
                }
            }
            if !self.running.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(60);
        }
    }

    async fn connect_once(self: &Arc<Self>, client: &SlackClient) -> Result<(), String> {
        let url = client.open_socket().await?;
        let (ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .map_err(|e| e.to_string())?;
        let (mut write, mut read) = ws.split();
        while self.running.load(Ordering::SeqCst) {
            let Some(msg) = read.next().await else {
                return Err("websocket tertutup".into());
            };
            let msg = msg.map_err(|e| e.to_string())?;
            let text = match msg {
                WsMessage::Text(t) => t.to_string(),
                WsMessage::Ping(p) => {
                    write
                        .send(WsMessage::Pong(p))
                        .await
                        .map_err(|e| e.to_string())?;
                    continue;
                }
                WsMessage::Close(_) => return Err("websocket close frame".into()),
                _ => continue,
            };
            let envelope: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            // Ack dulu, proses kemudian (Bolt).
            if let Some(id) = envelope.get("envelope_id").and_then(|v| v.as_str()) {
                write
                    .send(WsMessage::Text(
                        json!({"envelope_id": id}).to_string().into(),
                    ))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            match envelope.get("type").and_then(|v| v.as_str()) {
                Some("hello") => {}
                Some("disconnect") => return Err("server minta disconnect".into()),
                Some("events_api") => {
                    if let Some(event) = envelope.pointer("/payload/event") {
                        let event = event.clone();
                        let ch = self.clone();
                        tokio::spawn(async move {
                            ch.handle_event(event).await;
                        });
                    }
                }
                Some("interactive") => {
                    if let Some(payload) = envelope.get("payload") {
                        let payload = payload.clone();
                        let ch = self.clone();
                        tokio::spawn(async move {
                            ch.handle_interactive(payload).await;
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn handle_event(self: Arc<Self>, event: Value) {
        if event.get("type").and_then(|v| v.as_str()) != Some("message") {
            return;
        }
        if event.get("bot_id").is_some() || event.get("subtype").is_some() {
            return;
        }
        let channel = event
            .get("channel")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let user = event
            .get("user")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !self.cfg.is_allowed(&user) {
            return;
        }
        let text = event
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            return;
        }
        let handler = &self.handler;
        if text.starts_with('/') {
            let cmd = text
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
                        .send_text(&channel, &format!("ℹ Perintah `/{cmd}` gak dikenal."))
                        .await;
                    return;
                }
            } else if cmd == "help" {
                let _ = self.send_text(&channel, HELP).await;
                return;
            } else {
                match handler.gateway_command(&channel, Some(&user), &text, false) {
                    CommandOutcome::Reply(reply) => {
                        if !reply.is_empty() {
                            let _ = self.send_text(&channel, &reply).await;
                        }
                        return;
                    }
                    CommandOutcome::NotCommand => return,
                }
            }
        }
        let session_id = handler.session_for(&channel);
        handler
            .run_prompt(
                &channel,
                Some(&user),
                &session_id,
                &text,
                Arc::new(self.ui_for(&channel)),
                approval_content,
                |t| t.to_string(),
                Some("_⚙️ Tools yang dipakai:"),
                "⚠️ Agent tidak menghasilkan balasan.",
            )
            .await;
    }

    fn ui_for(self: &Arc<Self>, channel: &str) -> TurnUi {
        let ch = self.clone();
        let chan = channel.to_string();
        let send = Arc::new(move |text: String| {
            let ch = ch.clone();
            let chan = chan.clone();
            Box::pin(async move { ch.send_text(&chan, &text).await })
                as BoxFuture<'static, Result<(), String>>
        });
        let ch2 = self.clone();
        let chan2 = channel.to_string();
        TurnUi {
            send,
            approval: Arc::new(move |content, nonce| {
                let ch = ch2.clone();
                let chan = chan2.clone();
                Box::pin(async move {
                    if let Some(client) = &ch.client {
                        let _ = client
                            .post_message(&chan, &content, Some(approval_blocks(&content, &nonce)))
                            .await;
                    }
                })
            }),
            progress: Arc::new(|_| Box::pin(async {})),
        }
    }

    async fn handle_interactive(&self, payload: Value) {
        let Some(action) = payload
            .get("actions")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        else {
            return;
        };
        let action_id = action
            .get("action_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let approved = if action_id.starts_with("emora_approve_") {
            true
        } else if action_id.starts_with("emora_deny_") {
            false
        } else {
            return;
        };
        let nonce = action.get("value").and_then(|v| v.as_str()).unwrap_or("");
        let channel = payload
            .pointer("/channel/id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(content) = self
            .handler
            .approvals
            .resolve(&channel, Some(nonce), approved)
        {
            if let (Some(client), Some(url)) = (
                &self.client,
                payload.get("response_url").and_then(|v| v.as_str()),
            ) {
                let _ = client
                    .respond(
                        url,
                        json!({
                            "text": format!("{content}\n\n*{}*",
                                if approved { "✔ Disetujui" } else { "✘ Ditolak" }),
                            "replace_original": true
                        }),
                    )
                    .await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_blocks_shape() {
        let blocks = approval_blocks("konten", "abc");
        assert_eq!(blocks[1]["elements"][0]["action_id"], "emora_approve_abc");
        assert_eq!(blocks[1]["elements"][1]["style"], "danger");
    }
}
