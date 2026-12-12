//! Discord — port `gateway/discord/*` tanpa discord.js: gateway
//! websocket manual (identify/heartbeat/resume/reconnect) + REST.
//! Intents sama persis: Guilds|GuildMessages|MessageContent|DirectMessages
//! = 37377 (MessageContent privileged, aktifkan di Developer Portal).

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

pub const DISCORD_LIMIT: usize = 1900;
pub const INTENTS: u64 = (1 << 0) | (1 << 9) | (1 << 15) | (1 << 12); // 37377

const HELP: &str = "⎔ *Perintah EMORA (Discord)*\n`/status` `/reset` `/mode <safe|autonomous>`\n`/stop` `/yes` `/no`\n`/cron ...` (lihat `/cron` buat detail)\n`/<nama_skill>` — jalankan skill/command apa pun (bawaan/plugin) langsung";

#[derive(Clone)]
pub struct DiscordRest {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl DiscordRest {
    pub fn new(token: &str) -> Self {
        let base = std::env::var("EMORA_DISCORD_API_BASE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://discord.com/api/v10".into());
        Self::with_base(token, &base)
    }

    pub fn with_base(token: &str, base: &str) -> Self {
        DiscordRest {
            http: reqwest::Client::new(),
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
        }
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("Authorization", format!("Bot {}", self.token));
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| status.to_string());
            return Err(msg);
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    pub async fn send_message(
        &self,
        channel_id: &str,
        content: &str,
        components: Option<Value>,
        reply_to: Option<&str>,
    ) -> Result<Value, String> {
        let mut body = json!({"content": content});
        if let Some(c) = components {
            body["components"] = c;
        }
        if let Some(mid) = reply_to {
            body["message_reference"] = json!({"message_id": mid});
        }
        self.request(
            reqwest::Method::POST,
            &format!("/channels/{channel_id}/messages"),
            Some(body),
        )
        .await
    }

    pub async fn edit_message(
        &self,
        channel_id: &str,
        message_id: &str,
        content: &str,
        components: Option<Value>,
    ) -> Result<Value, String> {
        let mut body = json!({"content": content});
        if let Some(c) = components {
            body["components"] = c;
        }
        self.request(
            reqwest::Method::PATCH,
            &format!("/channels/{channel_id}/messages/{message_id}"),
            Some(body),
        )
        .await
    }

    pub async fn typing(&self, channel_id: &str) {
        let _ = self
            .request(
                reqwest::Method::POST,
                &format!("/channels/{channel_id}/typing"),
                None,
            )
            .await;
    }

    pub async fn interaction_callback(
        &self,
        interaction_id: &str,
        interaction_token: &str,
        payload: Value,
    ) -> Result<Value, String> {
        self.request(
            reqwest::Method::POST,
            &format!("/interactions/{interaction_id}/{interaction_token}/callback"),
            Some(payload),
        )
        .await
    }
}

pub fn identify_payload(token: &str) -> Value {
    json!({
        "op": 2,
        "d": {
            "token": token,
            "intents": INTENTS,
            "properties": {"os": std::env::consts::OS, "browser": "emora", "device": "emora"}
        }
    })
}

pub fn resume_payload(token: &str, session_id: &str, seq: i64) -> Value {
    json!({"op": 6, "d": {"token": token, "session_id": session_id, "seq": seq}})
}

pub fn approval_components(nonce: &str) -> Value {
    json!([{
        "type": 1,
        "components": [
            {"type": 2, "style": 3, "label": "✔ Approve", "custom_id": format!("emora_approve:{nonce}")},
            {"type": 2, "style": 4, "label": "✘ Deny", "custom_id": format!("emora_deny:{nonce}")}
        ]
    }])
}

struct GatewayState {
    session_id: Option<String>,
    resume_url: Option<String>,
    seq: Option<i64>,
    user_tag: Option<String>,
}

pub struct DiscordChannel {
    cfg: PlatformConfig,
    handler: Arc<ChatHandler>,
    rest: DiscordRest,
    token: String,
    running: AtomicBool,
    ready: AtomicBool,
    state: Mutex<GatewayState>,
    approval_msgs: Mutex<std::collections::HashMap<String, (String, String, String)>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl DiscordChannel {
    pub fn new(cfg: PlatformConfig, handler: Arc<ChatHandler>) -> Arc<Self> {
        let token = if cfg.token.is_empty() {
            handler
                .deps
                .env_get("DISCORD_TOKEN_BOT")
                .unwrap_or_default()
        } else {
            cfg.token.clone()
        };
        Arc::new(DiscordChannel {
            rest: DiscordRest::new(&token),
            token,
            cfg,
            handler,
            running: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            state: Mutex::new(GatewayState {
                session_id: None,
                resume_url: None,
                seq: None,
                user_tag: None,
            }),
            approval_msgs: Mutex::new(std::collections::HashMap::new()),
            task: Mutex::new(None),
        })
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.token.is_empty() {
            return Err("Token Discord bot belum diatur (DISCORD_TOKEN_BOT).".into());
        }
        self.register_hub();
        self.running.store(true, Ordering::SeqCst);
        let ch = self.clone();
        let task = tokio::spawn(async move {
            ch.gateway_loop().await;
        });
        *self.task.lock().unwrap() = Some(task);
        Ok(())
    }

    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.ready.store(false, Ordering::SeqCst);
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
        self.handler.hub.unregister("discord");
    }

    pub fn status(&self) -> (bool, String) {
        let ready = self.ready.load(Ordering::SeqCst);
        let info = if ready {
            format!(
                "login sbg {} · {} channel aktif",
                self.state
                    .lock()
                    .unwrap()
                    .user_tag
                    .clone()
                    .unwrap_or_else(|| "bot".into()),
                self.handler.turns.active_chat_count()
            )
        } else {
            "belum login".into()
        };
        (ready, info)
    }

    pub async fn send_text(&self, chat_id: &str, text: &str) -> Result<(), String> {
        for chunk in split_message(text, DISCORD_LIMIT) {
            self.rest.send_message(chat_id, &chunk, None, None).await?;
        }
        Ok(())
    }

    fn register_hub(self: &Arc<Self>) {
        let hub = &self.handler.hub;
        hub.register_session_map("discord", self.handler.sessions.clone());
        let ch = self.clone();
        hub.register_text_sender(
            "discord",
            Arc::new(move |chat_id, text| {
                let ch = ch.clone();
                Box::pin(async move { ch.send_text(&chat_id, &text).await })
            }),
        );
    }

    async fn gateway_loop(self: Arc<Self>) {
        let mut backoff = 1u64;
        while self.running.load(Ordering::SeqCst) {
            match self.connect_once().await {
                Ok(()) => backoff = 1,
                Err(e) => {
                    if self.running.load(Ordering::SeqCst) {
                        eprintln!("[gateway:discord] koneksi putus: {e}; reconnect {backoff}s");
                    }
                }
            }
            self.ready.store(false, Ordering::SeqCst);
            if !self.running.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(60);
        }
    }

    async fn connect_once(self: &Arc<Self>) -> Result<(), String> {
        let url = {
            let state = self.state.lock().unwrap();
            match (&state.resume_url, &state.session_id) {
                (Some(resume), Some(_)) => format!("{resume}?v=10&encoding=json"),
                _ => std::env::var("EMORA_DISCORD_GATEWAY_URL")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "wss://gateway.discord.gg/?v=10&encoding=json".into()),
            }
        };
        let (ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .map_err(|e| e.to_string())?;
        let (mut write, mut read) = ws.split();
        let mut heartbeat: Option<tokio::time::Interval> = None;
        let mut awaiting_ack = false;
        loop {
            if !self.running.load(Ordering::SeqCst) {
                return Ok(());
            }
            let tick = async {
                match &mut heartbeat {
                    Some(interval) => {
                        interval.tick().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = tick => {
                    if awaiting_ack {
                        return Err("heartbeat tidak di-ack (zombie)".into());
                    }
                    let seq = self.state.lock().unwrap().seq;
                    write.send(WsMessage::Text(json!({"op": 1, "d": seq}).to_string().into()))
                        .await.map_err(|e| e.to_string())?;
                    awaiting_ack = true;
                }
                msg = read.next() => {
                    let Some(msg) = msg else { return Err("websocket tertutup".into()) };
                    let msg = msg.map_err(|e| e.to_string())?;
                    let text = match msg {
                        WsMessage::Text(t) => t.to_string(),
                        WsMessage::Ping(p) => {
                            write.send(WsMessage::Pong(p)).await.map_err(|e| e.to_string())?;
                            continue;
                        }
                        WsMessage::Close(_) => return Err("websocket close frame".into()),
                        _ => continue,
                    };
                    let payload: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    if let Some(s) = payload.get("s").and_then(|v| v.as_i64()) {
                        self.state.lock().unwrap().seq = Some(s);
                    }
                    match payload.get("op").and_then(|v| v.as_i64()).unwrap_or(-1) {
                        10 => { // Hello
                            let interval_ms = payload.pointer("/d/heartbeat_interval")
                                .and_then(|v| v.as_u64()).unwrap_or(41250);
                            let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
                            interval.tick().await; // konsumsi tick pertama
                            heartbeat = Some(interval);
                            let (session_id, seq) = {
                                let st = self.state.lock().unwrap();
                                (st.session_id.clone(), st.seq)
                            };
                            let identify = match (session_id, seq) {
                                (Some(sid), Some(seq)) => resume_payload(&self.token, &sid, seq),
                                _ => identify_payload(&self.token),
                            };
                            write.send(WsMessage::Text(identify.to_string().into()))
                                .await.map_err(|e| e.to_string())?;
                        }
                        11 => awaiting_ack = false,
                        1 => { // server minta heartbeat sekarang
                            let seq = self.state.lock().unwrap().seq;
                            write.send(WsMessage::Text(json!({"op": 1, "d": seq}).to_string().into()))
                                .await.map_err(|e| e.to_string())?;
                            awaiting_ack = true;
                        }
                        7 => return Err("server minta reconnect".into()),
                        9 => { // invalid session: buang sesi, reconnect fresh
                            let resumable = payload.get("d").and_then(|v| v.as_bool()).unwrap_or(false);
                            if !resumable {
                                let mut st = self.state.lock().unwrap();
                                st.session_id = None;
                                st.resume_url = None;
                                st.seq = None;
                            }
                            return Err("invalid session".into());
                        }
                        0 => {
                            let event = payload.get("t").and_then(|v| v.as_str()).unwrap_or("");
                            let data = payload.get("d").cloned().unwrap_or(Value::Null);
                            match event {
                                "READY" => {
                                    let mut st = self.state.lock().unwrap();
                                    st.session_id = data.get("session_id").and_then(|v| v.as_str()).map(str::to_string);
                                    st.resume_url = data.get("resume_gateway_url").and_then(|v| v.as_str()).map(str::to_string);
                                    st.user_tag = data.pointer("/user/username").and_then(|v| v.as_str()).map(str::to_string);
                                    self.ready.store(true, Ordering::SeqCst);
                                }
                                "RESUMED" => self.ready.store(true, Ordering::SeqCst),
                                "MESSAGE_CREATE" => {
                                    let ch = self.clone();
                                    tokio::spawn(async move { ch.handle_message(data).await });
                                }
                                "INTERACTION_CREATE" => {
                                    let ch = self.clone();
                                    tokio::spawn(async move { ch.handle_interaction(data).await });
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    async fn handle_message(self: Arc<Self>, msg: Value) {
        if msg.pointer("/author/bot").and_then(|v| v.as_bool()) == Some(true) {
            return;
        }
        let channel_id = msg
            .get("channel_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let guild_id = msg.get("guild_id").and_then(|v| v.as_str());
        if let Some(want) = self.cfg.extra_str("guildId").filter(|s| !s.is_empty()) {
            if let Some(g) = guild_id {
                if g != want {
                    return;
                }
            }
        }
        let user_id = msg
            .pointer("/author/id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !self.cfg.is_allowed(&user_id) {
            return;
        }
        let handler = &self.handler;
        if self.cfg.max_users > 0
            && !handler.sessions.contains_chat(&channel_id)
            && handler.turns.active_chat_count() as i64 >= self.cfg.max_users
        {
            let _ = self
                .rest
                .send_message(
                    &channel_id,
                    "✘ Gateway ini sudah mencapai batas maksimal user aktif.",
                    None,
                    msg.get("id").and_then(|v| v.as_str()),
                )
                .await;
            return;
        }
        let content = msg
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if content.is_empty() {
            return;
        }
        let message_id = msg
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if content.starts_with('/') {
            match handler.gateway_command(&channel_id, Some(&user_id), &content, true) {
                CommandOutcome::Reply(reply) => {
                    if !reply.is_empty() {
                        let _ = self.send_reply(&channel_id, &message_id, &reply).await;
                    }
                    return;
                }
                CommandOutcome::NotCommand => {}
            }
            let cmd = content
                .strip_prefix('/')
                .unwrap_or_default()
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_lowercase();
            if cmd == "help" {
                let _ = self.send_reply(&channel_id, &message_id, HELP).await;
                return;
            }
            // Skill manual → prompt utuh; selain itu tidak dikenal.
            let candidates = emora_extensions::skill::resolve_candidates(&handler.deps.root, &cmd);
            if candidates.is_empty() {
                let _ = self
                    .send_reply(
                        &channel_id,
                        &message_id,
                        &format!(
                            "ℹ Perintah `/{cmd}` gak dikenal. Ketik `/help` buat lihat daftar perintah."
                        ),
                    )
                    .await;
                return;
            }
        }
        let session_id = handler.session_for(&channel_id);
        self.rest.typing(&channel_id).await;
        handler
            .run_prompt(
                &channel_id,
                Some(&user_id),
                &session_id,
                &content,
                Arc::new(self.ui_for(&channel_id, &message_id)),
                approval_content,
                |t| t.to_string(),
                None,
                "⚠️ Agent tidak menghasilkan balasan untuk pesan ini. Coba tanya ulang ya.",
            )
            .await;
    }

    async fn send_reply(
        &self,
        channel_id: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), String> {
        for chunk in split_message(text, DISCORD_LIMIT) {
            self.rest
                .send_message(channel_id, &chunk, None, Some(message_id))
                .await?;
        }
        Ok(())
    }

    fn ui_for(self: &Arc<Self>, channel_id: &str, message_id: &str) -> TurnUi {
        let ch = self.clone();
        let channel = channel_id.to_string();
        let mid = message_id.to_string();
        let send = Arc::new(move |text: String| {
            let ch = ch.clone();
            let channel = channel.clone();
            let mid = mid.clone();
            Box::pin(async move { ch.send_reply(&channel, &mid, &text).await })
                as BoxFuture<'static, Result<(), String>>
        });
        let ch2 = self.clone();
        let channel2 = channel_id.to_string();
        let progress_state: Arc<Mutex<(Vec<String>, Option<String>)>> =
            Arc::new(Mutex::new((Vec::new(), None)));
        let ch3 = self.clone();
        let channel3 = channel_id.to_string();
        TurnUi {
            send,
            approval: Arc::new(move |content, nonce| {
                let ch = ch2.clone();
                let channel = channel2.clone();
                Box::pin(async move {
                    match ch
                        .rest
                        .send_message(&channel, &content, Some(approval_components(&nonce)), None)
                        .await
                    {
                        Ok(sent) => {
                            if let Some(mid) = sent.get("id").and_then(|v| v.as_str()) {
                                ch.approval_msgs
                                    .lock()
                                    .unwrap()
                                    .insert(nonce, (channel, mid.to_string(), content));
                            }
                        }
                        Err(e) => eprintln!("[gateway:discord] approval gagal: {e}"),
                    }
                })
            }),
            progress: Arc::new(move |line| {
                let ch = ch3.clone();
                let channel = channel3.clone();
                let state = progress_state.clone();
                Box::pin(async move {
                    let (text, existing) = {
                        let mut st = state.lock().unwrap();
                        st.0.push(line);
                        let last8: Vec<String> = st.0.iter().rev().take(8).rev().cloned().collect();
                        (format!("🔧 {}", last8.join("\n")), st.1.clone())
                    };
                    let text: String = text.chars().take(1900).collect();
                    match existing {
                        Some(mid) => {
                            let _ = ch.rest.edit_message(&channel, &mid, &text, None).await;
                        }
                        None => {
                            if let Ok(sent) =
                                ch.rest.send_message(&channel, &text, None, None).await
                            {
                                if let Some(mid) = sent.get("id").and_then(|v| v.as_str()) {
                                    state.lock().unwrap().1 = Some(mid.to_string());
                                }
                            }
                        }
                    }
                })
            }),
        }
    }

    async fn handle_interaction(&self, interaction: Value) {
        // type 3 = message component (tombol).
        if interaction.get("type").and_then(|v| v.as_i64()) != Some(3) {
            return;
        }
        let custom_id = interaction
            .pointer("/data/custom_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let Some((action, nonce)) = custom_id.split_once(':') else {
            return;
        };
        let approved = match action {
            "emora_approve" => true,
            "emora_deny" => false,
            _ => return,
        };
        let channel_id = interaction
            .get("channel_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let username = interaction
            .pointer("/member/user/username")
            .or_else(|| interaction.pointer("/user/username"))
            .and_then(|v| v.as_str())
            .unwrap_or("user")
            .to_string();
        let interaction_id = interaction.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let interaction_token = interaction
            .get("token")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        match self
            .handler
            .approvals
            .resolve(&channel_id, Some(nonce), approved)
        {
            Some(content) => {
                self.approval_msgs.lock().unwrap().remove(nonce);
                let _ = self
                    .rest
                    .interaction_callback(
                        interaction_id,
                        interaction_token,
                        json!({"type": 7, "data": {
                            "content": format!("{content}\n\n{} oleh {username}",
                                if approved { "✔ Disetujui" } else { "✘ Ditolak" }),
                            "components": []
                        }}),
                    )
                    .await;
            }
            None => {
                let _ = self
                    .rest
                    .interaction_callback(
                        interaction_id,
                        interaction_token,
                        json!({"type": 4, "data": {
                            "content": "Request approval ini sudah kadaluarsa.",
                            "flags": 64
                        }}),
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
    fn payloads_and_intents() {
        assert_eq!(INTENTS, 37377);
        let id = identify_payload("tok");
        assert_eq!(id["op"], 2);
        assert_eq!(id["d"]["intents"], 37377);
        let resume = resume_payload("tok", "sess", 42);
        assert_eq!(resume["op"], 6);
        assert_eq!(resume["d"]["seq"], 42);
        let comps = approval_components("n1");
        assert_eq!(comps[0]["components"][0]["custom_id"], "emora_approve:n1");
        assert_eq!(comps[0]["components"][0]["style"], 3);
    }
}
