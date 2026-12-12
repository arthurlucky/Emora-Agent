//! Anthropic native Messages API adapter — replaces @langchain/anthropic.
//! System prompt goes in the top-level `system` field (with cache_control
//! blocks preserved), tools use `input_schema`, tool results return as
//! `tool_result` blocks inside a user message, and streaming uses
//! Anthropic's named SSE events. JS pinned `streaming:false`; streaming is
//! still implemented here so `stream_with` works uniformly.

use serde_json::{json, Map, Value};

use crate::error::{ProviderError, Result};
use crate::message::{
    AiMessage, Message, StreamEvent, SystemContent, ToolCall, ToolDefinition, Usage,
};
use crate::resolve::ResolvedProvider;

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

fn system_to_json(content: &SystemContent) -> Value {
    match content {
        SystemContent::Text(t) => json!(t),
        SystemContent::Blocks(blocks) => Value::Array(
            blocks
                .iter()
                .map(|b| {
                    let mut obj = Map::new();
                    obj.insert("type".into(), json!("text"));
                    obj.insert("text".into(), json!(b.text));
                    if let Some(cc) = &b.cache_control {
                        obj.insert("cache_control".into(), json!({"type": cc}));
                    }
                    Value::Object(obj)
                })
                .collect(),
        ),
    }
}

/// Convert conversation messages to Anthropic `messages` + `system`.
/// Consecutive tool results merge into one user message (Anthropic
/// requires alternating roles; LangChain did the same merge).
pub fn convert_messages(messages: &[Message]) -> (Option<Value>, Vec<Value>) {
    let mut system: Option<Value> = None;
    let mut out: Vec<Value> = Vec::new();
    for msg in messages {
        match msg {
            Message::System(content) => {
                // Multiple system messages: last wins for Text; blocks append.
                match (&system, content) {
                    (Some(Value::Array(existing)), SystemContent::Blocks(_)) => {
                        let mut merged = existing.clone();
                        if let Value::Array(new) = system_to_json(content) {
                            merged.extend(new);
                        }
                        system = Some(Value::Array(merged));
                    }
                    _ => system = Some(system_to_json(content)),
                }
            }
            Message::Human(text) => out.push(json!({"role": "user", "content": text})),
            Message::Ai(ai) => {
                let mut blocks: Vec<Value> = Vec::new();
                if !ai.content.is_empty() {
                    blocks.push(json!({"type": "text", "text": ai.content}));
                }
                for tc in &ai.tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": tc.args,
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": ""}));
                }
                out.push(json!({"role": "assistant", "content": blocks}));
            }
            Message::Tool {
                tool_call_id,
                content,
                ..
            } => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": tool_call_id,
                    "content": content,
                });
                // Merge into the previous user message if it holds tool_results.
                let merged = match out.last_mut() {
                    Some(Value::Object(prev))
                        if prev.get("role").and_then(|r| r.as_str()) == Some("user") =>
                    {
                        match prev.get_mut("content") {
                            Some(Value::Array(blocks))
                                if blocks.iter().all(|b| {
                                    b.get("type").and_then(|t| t.as_str()) == Some("tool_result")
                                }) =>
                            {
                                blocks.push(block.clone());
                                true
                            }
                            _ => false,
                        }
                    }
                    _ => false,
                };
                if !merged {
                    out.push(json!({"role": "user", "content": [block]}));
                }
            }
        }
    }
    (system, out)
}

/// Build the POST /v1/messages body.
pub fn build_request_body(
    cfg: &ResolvedProvider,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
) -> Value {
    let (system, msgs) = convert_messages(messages);
    let mut body = Map::new();
    body.insert("model".into(), json!(cfg.model));
    body.insert("max_tokens".into(), json!(cfg.max_tokens));
    body.insert("temperature".into(), json!(cfg.temperature));
    if let Some(system) = system {
        body.insert("system".into(), system);
    }
    body.insert("messages".into(), Value::Array(msgs));
    if stream {
        body.insert("stream".into(), json!(true));
    }
    if !tools.is_empty() {
        let defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(defs));
        body.insert("tool_choice".into(), json!({"type": "auto"}));
    }
    Value::Object(body)
}

fn parse_usage(v: Option<&Value>) -> Option<Usage> {
    let u = v?;
    let input = u.get("input_tokens").and_then(|n| n.as_u64())?;
    let output = u.get("output_tokens").and_then(|n| n.as_u64()).unwrap_or(0);
    Some(Usage::new(input, output, None))
}

/// Parse a non-streaming Messages response.
pub fn parse_response(v: &Value) -> Result<AiMessage> {
    if v.get("type").and_then(|t| t.as_str()) == Some("error") {
        return Err(ProviderError::from_http_body(200, &v.to_string()));
    }
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    if let Some(Value::Array(blocks)) = v.get("content") {
        for block in blocks {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                        content.push_str(t);
                    }
                }
                Some("tool_use") => {
                    tool_calls.push(ToolCall {
                        id: block
                            .get("id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string(),
                        name: block
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string(),
                        args: block.get("input").cloned().unwrap_or_else(|| json!({})),
                        raw_arguments: None,
                    });
                }
                _ => {}
            }
        }
    }
    Ok(AiMessage {
        content,
        tool_calls,
        usage: parse_usage(v.get("usage")),
        finish_reason: v
            .get("stop_reason")
            .and_then(|s| s.as_str())
            .map(str::to_string),
        model: v.get("model").and_then(|m| m.as_str()).map(str::to_string),
        reasoning: None,
    })
}

/// Named-event SSE parser for Anthropic streaming.
#[derive(Default)]
pub struct AnthropicSseParser {
    buf: Vec<u8>,
    event: Option<String>,
    data_lines: Vec<String>,
}

impl AnthropicSseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Vec<(String, String)> {
        self.buf.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if !self.data_lines.is_empty() {
                    events.push((
                        self.event.take().unwrap_or_default(),
                        self.data_lines.join("\n"),
                    ));
                    self.data_lines.clear();
                } else {
                    self.event = None;
                }
            } else if let Some(ev) = line.strip_prefix("event:") {
                self.event = Some(ev.trim().to_string());
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data_lines
                    .push(data.strip_prefix(' ').unwrap_or(data).to_string());
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<(String, String)> {
        let mut events = Vec::new();
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            events.extend(self.feed(&[&rest[..], b"\n"].concat()));
        }
        if !self.data_lines.is_empty() {
            events.push((
                self.event.take().unwrap_or_default(),
                self.data_lines.join("\n"),
            ));
            self.data_lines.clear();
        }
        events
    }
}

/// Accumulates Anthropic streaming events into an [`AiMessage`].
#[derive(Default)]
pub struct AnthropicStreamAccumulator {
    content: String,
    // block index → (id, name, partial_json)
    tool_blocks: std::collections::BTreeMap<usize, (String, String, String)>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    finish_reason: Option<String>,
    model: Option<String>,
    pub done: bool,
}

impl AnthropicStreamAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_event(&mut self, event: &str, data: &str) -> Result<Vec<StreamEvent>> {
        let v: Value = serde_json::from_str(data)
            .map_err(|e| ProviderError::new(format!("Chunk streaming tidak valid: {e}")))?;
        let kind = if event.is_empty() {
            v.get("type").and_then(|t| t.as_str()).unwrap_or("")
        } else {
            event
        };
        let mut events = Vec::new();
        match kind {
            "message_start" => {
                if let Some(msg) = v.get("message") {
                    self.model = msg
                        .get("model")
                        .and_then(|m| m.as_str())
                        .map(str::to_string);
                    if let Some(u) = parse_usage(msg.get("usage")) {
                        self.input_tokens = Some(u.input_tokens);
                        self.output_tokens = Some(u.output_tokens);
                    }
                }
            }
            "content_block_start" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                if let Some(block) = v.get("content_block") {
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                        let id = block
                            .get("id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();
                        self.tool_blocks
                            .insert(index, (id.clone(), name.clone(), String::new()));
                        events.push(StreamEvent::ToolCallDelta {
                            index,
                            id: Some(id),
                            name: Some(name),
                            arguments_delta: String::new(),
                        });
                    }
                }
            }
            "content_block_delta" => {
                let index = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                if let Some(delta) = v.get("delta") {
                    match delta.get("type").and_then(|t| t.as_str()) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(|t| t.as_str()) {
                                self.content.push_str(t);
                                events.push(StreamEvent::TextDelta(t.to_string()));
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(frag) = delta.get("partial_json").and_then(|p| p.as_str()) {
                                let entry = self.tool_blocks.entry(index).or_default();
                                entry.2.push_str(frag);
                                events.push(StreamEvent::ToolCallDelta {
                                    index,
                                    id: None,
                                    name: None,
                                    arguments_delta: frag.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(sr) = v
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(|s| s.as_str())
                {
                    self.finish_reason = Some(sr.to_string());
                }
                if let Some(out) = v
                    .get("usage")
                    .and_then(|u| u.get("output_tokens"))
                    .and_then(|n| n.as_u64())
                {
                    self.output_tokens = Some(out);
                }
            }
            "message_stop" => {
                self.done = true;
                if let (Some(i), Some(o)) = (self.input_tokens, self.output_tokens) {
                    events.push(StreamEvent::Usage(Usage::new(i, o, None)));
                }
                events.push(StreamEvent::Done);
            }
            "error" => {
                return Err(ProviderError::from_http_body(200, data));
            }
            _ => {} // ping, content_block_stop, …
        }
        Ok(events)
    }

    pub fn into_message(self) -> AiMessage {
        AiMessage {
            content: self.content,
            tool_calls: self
                .tool_blocks
                .into_values()
                .map(|(id, name, partial)| {
                    let raw = if partial.trim().is_empty() {
                        "{}"
                    } else {
                        &partial
                    };
                    ToolCall::from_raw(id, name, raw)
                })
                .collect(),
            usage: match (self.input_tokens, self.output_tokens) {
                (Some(i), Some(o)) => Some(Usage::new(i, o, None)),
                _ => None,
            },
            finish_reason: self.finish_reason,
            model: self.model,
            reasoning: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Env;
    use crate::message::SystemBlock;
    use crate::resolve::{resolve_provider, CreateOptions};

    fn cfg() -> ResolvedProvider {
        resolve_provider(
            &Env::from_pairs([("ANTHROPIC_API_KEY", "k")]),
            "anthropic",
            &CreateOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn request_body_system_blocks_and_tools() {
        let msgs = vec![
            Message::system(SystemContent::Blocks(vec![
                SystemBlock::cached("stable"),
                SystemBlock::text("volatile"),
            ])),
            Message::human("halo"),
        ];
        let tools = vec![ToolDefinition::new(
            "read_file",
            "Baca",
            json!({"type":"object"}),
        )];
        let body = build_request_body(&cfg(), &msgs, &tools, false);
        assert_eq!(body["model"], "claude-sonnet-4-5");
        assert_eq!(body["max_tokens"], 2048);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["system"][1]["text"], "volatile");
        assert!(body["system"][1].get("cache_control").is_none());
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(body["tool_choice"]["type"], "auto");
        assert!(body.get("stream").is_none());
        // Plain text system stays a string.
        let body = build_request_body(&cfg(), &[Message::system("sys")], &[], false);
        assert_eq!(body["system"], "sys");
    }

    #[test]
    fn tool_use_and_result_conversion_merges() {
        let ai = AiMessage {
            content: "sebentar".into(),
            tool_calls: vec![
                ToolCall::from_raw("toolu_1".into(), "read_file".into(), r#"{"path":"a"}"#),
                ToolCall::from_raw("toolu_2".into(), "read_file".into(), r#"{"path":"b"}"#),
            ],
            ..Default::default()
        };
        let msgs = vec![
            Message::human("baca dua file"),
            Message::Ai(ai),
            Message::tool_result("toolu_1", "isi a"),
            Message::tool_result("toolu_2", "isi b"),
        ];
        let (_, out) = convert_messages(&msgs);
        assert_eq!(out.len(), 3);
        assert_eq!(out[1]["content"][0]["type"], "text");
        assert_eq!(out[1]["content"][1]["type"], "tool_use");
        assert_eq!(out[1]["content"][1]["input"]["path"], "a");
        // Both results merged into ONE user message.
        assert_eq!(out[2]["role"], "user");
        assert_eq!(out[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(out[2]["content"][1]["tool_use_id"], "toolu_2");
    }

    #[test]
    fn parse_non_streaming_response() {
        let v: Value = serde_json::from_str(
            r#"{"model":"claude-sonnet-4-5","stop_reason":"tool_use",
                "content":[{"type":"text","text":"ok"},
                           {"type":"tool_use","id":"toolu_1","name":"read_file","input":{"path":"x"}}],
                "usage":{"input_tokens":11,"output_tokens":7}}"#,
        )
        .unwrap();
        let msg = parse_response(&v).unwrap();
        assert_eq!(msg.content, "ok");
        assert_eq!(msg.tool_calls[0].args["path"], "x");
        assert_eq!(msg.usage.unwrap().total_tokens, 18);
        assert_eq!(msg.finish_reason.as_deref(), Some("tool_use"));
    }

    #[test]
    fn streaming_events_accumulate() {
        let raw = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":11,\"output_tokens\":1}}}\n\n",
            "event: ping\ndata: {\"type\":\"ping\"}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Ha\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"x\\\"}\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let mut parser = AnthropicSseParser::new();
        let mut acc = AnthropicStreamAccumulator::new();
        let mut events = Vec::new();
        for chunk in raw.as_bytes().chunks(7) {
            for (ev, data) in parser.feed(chunk) {
                events.extend(acc.push_event(&ev, &data).unwrap());
            }
        }
        assert!(acc.done);
        let msg = acc.into_message();
        assert_eq!(msg.content, "Halo");
        assert_eq!(msg.tool_calls[0].id, "toolu_1");
        assert_eq!(msg.tool_calls[0].args["path"], "x");
        assert_eq!(msg.usage.unwrap().input_tokens, 11);
        assert_eq!(msg.usage.unwrap().output_tokens, 9);
        assert_eq!(msg.finish_reason.as_deref(), Some("tool_use"));
        assert!(events.contains(&StreamEvent::Done));
        // Error event surfaces as ProviderError.
        let mut acc = AnthropicStreamAccumulator::new();
        let err = acc
            .push_event(
                "error",
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            )
            .unwrap_err();
        assert_eq!(err.message, "Overloaded");
        assert_eq!(err.code.as_deref(), Some("overloaded_error"));
    }
}
