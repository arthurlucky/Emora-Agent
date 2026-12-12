//! Message / tool-call types shared by all providers — the Rust stand-in
//! for LangChain's SystemMessage / HumanMessage / AIMessage / ToolMessage
//! as actually used by core/chat.js:
//! - `response.content` (string; block arrays are flattened to text)
//! - `response.tool_calls` = `[{id, name, args}]`
//! - ToolMessage `{tool_call_id, content}`
//! - Anthropic system prompt as cache-controlled text blocks
//! - usage for costTracker (`usage_metadata` input/output/total tokens)

use serde_json::Value;

/// A tool definition sent to the model. Composes with `emora_tools::Tool`:
/// `ToolDefinition::from_tool(&*tool)` or `from_registry(&registry)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments object.
    pub parameters: Value,
}

impl ToolDefinition {
    pub fn new(name: impl Into<String>, description: impl Into<String>, parameters: Value) -> Self {
        ToolDefinition {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }

    pub fn from_tool(tool: &dyn emora_tools::Tool) -> Self {
        ToolDefinition {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            parameters: tool.schema(),
        }
    }

    pub fn from_registry(registry: &emora_tools::ToolRegistry) -> Vec<Self> {
        registry
            .names()
            .into_iter()
            .filter_map(|n| registry.get(&n))
            .map(Self::from_tool)
            .collect()
    }
}

/// One tool invocation requested by the model (LangChain `tool_calls[]`).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Parsed arguments object. When the model emits invalid JSON this is
    /// an empty object and `raw_arguments` keeps the original text
    /// (LangChain similarly surfaces unparseable args separately).
    pub args: Value,
    pub raw_arguments: Option<String>,
}

impl ToolCall {
    pub fn from_raw(id: String, name: String, raw: &str) -> Self {
        match serde_json::from_str::<Value>(raw) {
            Ok(v) if v.is_object() => ToolCall {
                id,
                name,
                args: v,
                raw_arguments: None,
            },
            Ok(v) => ToolCall {
                id,
                name,
                args: v,
                raw_arguments: None,
            },
            Err(_) => ToolCall {
                id,
                name,
                args: Value::Object(Default::default()),
                raw_arguments: Some(raw.to_string()),
            },
        }
    }
}

/// Token usage as reported by the provider (costTracker's input).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

impl Usage {
    pub fn new(input_tokens: u64, output_tokens: u64, total_tokens: Option<u64>) -> Self {
        Usage {
            input_tokens,
            output_tokens,
            total_tokens: total_tokens.unwrap_or(input_tokens + output_tokens),
        }
    }
}

/// Assistant reply (LangChain AIMessage subset).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AiMessage {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
    /// OpenAI `finish_reason` / Anthropic `stop_reason`.
    pub finish_reason: Option<String>,
    /// Model id echoed by the provider, when present.
    pub model: Option<String>,
    /// Reasoning text when the provider separates it
    /// (DeepSeek `reasoning_content`); LangChain parks this in
    /// additional_kwargs and chat.js ignores it.
    pub reasoning: Option<String>,
}

impl AiMessage {
    pub fn text(content: impl Into<String>) -> Self {
        AiMessage {
            content: content.into(),
            ..Default::default()
        }
    }
}

/// One system-prompt block; `cache_control: Some("ephemeral")` is the
/// Anthropic prompt-caching marker chat.js sets on the stable block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemBlock {
    pub text: String,
    pub cache_control: Option<String>,
}

impl SystemBlock {
    pub fn text(text: impl Into<String>) -> Self {
        SystemBlock {
            text: text.into(),
            cache_control: None,
        }
    }

    pub fn cached(text: impl Into<String>) -> Self {
        SystemBlock {
            text: text.into(),
            cache_control: Some("ephemeral".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SystemContent {
    Text(String),
    Blocks(Vec<SystemBlock>),
}

impl SystemContent {
    /// Flattened text for providers without block support. chat.js joins
    /// stable + volatile with a blank line on the non-Anthropic path.
    pub fn to_text(&self) -> String {
        match self {
            SystemContent::Text(t) => t.clone(),
            SystemContent::Blocks(blocks) => blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n"),
        }
    }
}

impl From<&str> for SystemContent {
    fn from(s: &str) -> Self {
        SystemContent::Text(s.to_string())
    }
}

impl From<String> for SystemContent {
    fn from(s: String) -> Self {
        SystemContent::Text(s)
    }
}

/// A conversation message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    System(SystemContent),
    Human(String),
    Ai(AiMessage),
    Tool {
        tool_call_id: String,
        content: String,
        /// Tool name when known (some OpenAI-compatible servers want it;
        /// LangChain ToolMessage carries it optionally).
        name: Option<String>,
    },
}

impl Message {
    pub fn system(content: impl Into<SystemContent>) -> Self {
        Message::System(content.into())
    }

    pub fn human(content: impl Into<String>) -> Self {
        Message::Human(content.into())
    }

    pub fn ai(content: impl Into<String>) -> Self {
        Message::Ai(AiMessage::text(content))
    }

    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Message::Tool {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
            name: None,
        }
    }

    /// Plain-text content (chat.js `m.content` for length accounting).
    pub fn content_text(&self) -> &str {
        match self {
            Message::System(SystemContent::Text(t)) => t,
            Message::System(SystemContent::Blocks(_)) => "",
            Message::Human(t) => t,
            Message::Ai(ai) => &ai.content,
            Message::Tool { content, .. } => content,
        }
    }
}

/// Incremental streaming event delivered to the `stream_with` callback.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    Usage(Usage),
    Done,
}
