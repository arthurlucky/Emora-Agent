//! HTTP client: the Rust stand-in for a LangChain chat model instance.
//!
//! `invoke` mirrors `llm.invoke(messages)`: when the provider resolved
//! with streaming enabled (factory family), the SSE stream is aggregated
//! into one AiMessage exactly as ChatOpenAI's invoke did. `stream_with`
//! additionally surfaces incremental events via callback (Fase 4 can wrap
//! this in a channel if it wants a Stream).
//!
//! Cancellation: dropping the future aborts the request. JS passed an
//! AbortSignal through invoke options; there is no token parameter here
//! yet — callers use tokio::time::timeout / select, as resilient does.

use futures_util::StreamExt;
use serde_json::Value;

use crate::anthropic::{self, AnthropicSseParser, AnthropicStreamAccumulator};
use crate::env::Env;
use crate::error::{ProviderError, Result};
use crate::message::{AiMessage, Message, StreamEvent, ToolDefinition};
use crate::openai::{self, SseParser, StreamAccumulator};
use crate::registry::detect_provider;
use crate::resolve::{resolve_provider, CreateOptions, Protocol, ResolvedProvider};

#[derive(Clone)]
pub struct LlmClient {
    cfg: ResolvedProvider,
    tools: Vec<ToolDefinition>,
    http: reqwest::Client,
}

impl std::fmt::Debug for LlmClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmClient")
            .field("cfg", &self.cfg)
            .field("tools", &self.tools.len())
            .finish()
    }
}

/// Port of `createLLM(tools, provider?, opts?)`: provider defaults to
/// `detectProvider()`, is lowercased (not trimmed, as in JS), tools are
/// bound at construction.
pub fn create_llm(
    env: &Env,
    tools: Vec<ToolDefinition>,
    provider: Option<&str>,
    opts: &CreateOptions,
) -> Result<LlmClient> {
    let key = provider
        .map(str::to_string)
        .unwrap_or_else(|| detect_provider(env))
        .to_lowercase();
    let cfg = resolve_provider(env, &key, opts)?;
    Ok(LlmClient::from_resolved(cfg, tools))
}

impl LlmClient {
    pub fn from_resolved(cfg: ResolvedProvider, tools: Vec<ToolDefinition>) -> Self {
        LlmClient {
            cfg,
            tools,
            http: default_http_client(),
        }
    }

    pub fn with_http_client(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }

    pub fn config(&self) -> &ResolvedProvider {
        &self.cfg
    }

    pub fn provider_key(&self) -> &str {
        &self.cfg.key
    }

    pub fn model(&self) -> &str {
        &self.cfg.model
    }

    /// `llm.bindTools(tools)` equivalent: same config, new tool set.
    pub fn bind_tools(&self, tools: Vec<ToolDefinition>) -> Self {
        let mut next = self.clone();
        next.tools = tools;
        next
    }

    fn endpoint(&self) -> String {
        let base = self.cfg.base_url.trim_end_matches('/');
        match self.cfg.protocol {
            Protocol::OpenAiCompatible => format!("{base}/chat/completions"),
            Protocol::AnthropicMessages => format!("{base}/v1/messages"),
        }
    }

    fn request(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .post(self.endpoint())
            .header("content-type", "application/json")
            .json(body);
        match self.cfg.protocol {
            Protocol::OpenAiCompatible => {
                if !self.cfg.api_key.is_empty() {
                    req = req.header("authorization", format!("Bearer {}", self.cfg.api_key));
                }
            }
            Protocol::AnthropicMessages => {
                req = req
                    .header("x-api-key", &self.cfg.api_key)
                    .header("anthropic-version", anthropic::ANTHROPIC_VERSION);
            }
        }
        for (k, v) in &self.cfg.extra_headers {
            req = req.header(k, v);
        }
        req
    }

    fn build_body(&self, messages: &[Message], tools: &[ToolDefinition], stream: bool) -> Value {
        match self.cfg.protocol {
            Protocol::OpenAiCompatible => {
                openai::build_request_body(&self.cfg, messages, tools, stream)
            }
            Protocol::AnthropicMessages => {
                anthropic::build_request_body(&self.cfg, messages, tools, stream)
            }
        }
    }

    /// `llm.invoke(messages)` with the bound tools.
    pub async fn invoke(&self, messages: &[Message]) -> Result<AiMessage> {
        self.invoke_with_tools(messages, &self.tools).await
    }

    /// Invoke with an explicit tool set (chat.js lazy-tool resolution /
    /// failover rebinding).
    pub async fn invoke_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<AiMessage> {
        if self.cfg.streaming {
            // ChatOpenAI with streaming:true aggregates chunks on invoke.
            return self.stream_inner(messages, tools, &mut |_| {}).await;
        }
        let body = self.build_body(messages, tools, false);
        let res = self.request(&body).send().await?;
        let status = res.status().as_u16();
        let text = res.text().await?;
        if !(200..300).contains(&status) {
            return Err(ProviderError::from_http_body(status, &text));
        }
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| ProviderError::new(format!("Respons provider bukan JSON valid: {e}")))?;
        match self.cfg.protocol {
            Protocol::OpenAiCompatible => openai::parse_response(&v),
            Protocol::AnthropicMessages => anthropic::parse_response(&v),
        }
    }

    /// Streaming invoke: events go to `on_event`, the aggregated message
    /// is returned at the end. Always uses the wire streaming mode,
    /// regardless of the resolved `streaming` flag.
    pub async fn stream_with(
        &self,
        messages: &[Message],
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<AiMessage> {
        self.stream_inner(messages, &self.tools.clone(), on_event)
            .await
    }

    async fn stream_inner(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<AiMessage> {
        let body = self.build_body(messages, tools, true);
        let res = self.request(&body).send().await?;
        let status = res.status().as_u16();
        if !(200..300).contains(&status) {
            let text = res.text().await.unwrap_or_default();
            return Err(ProviderError::from_http_body(status, &text));
        }
        let mut stream = res.bytes_stream();
        match self.cfg.protocol {
            Protocol::OpenAiCompatible => {
                let mut parser = SseParser::new();
                let mut acc = StreamAccumulator::new();
                while let Some(chunk) = stream.next().await {
                    for payload in parser.feed(&chunk?) {
                        for ev in acc.push_payload(&payload)? {
                            on_event(ev);
                        }
                    }
                }
                for payload in parser.finish() {
                    for ev in acc.push_payload(&payload)? {
                        on_event(ev);
                    }
                }
                Ok(acc.into_message())
            }
            Protocol::AnthropicMessages => {
                let mut parser = AnthropicSseParser::new();
                let mut acc = AnthropicStreamAccumulator::new();
                while let Some(chunk) = stream.next().await {
                    for (event, data) in parser.feed(&chunk?) {
                        for ev in acc.push_event(&event, &data)? {
                            on_event(ev);
                        }
                    }
                }
                for (event, data) in parser.finish() {
                    for ev in acc.push_event(&event, &data)? {
                        on_event(ev);
                    }
                }
                Ok(acc.into_message())
            }
        }
    }
}

/// Shared HTTP client: connect timeout only. Total-request timeouts are
/// the caller's business (chat.js wraps invoke in 60s; resilient too).
pub fn default_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}
