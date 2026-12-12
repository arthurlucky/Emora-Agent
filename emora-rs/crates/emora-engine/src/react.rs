//! Port `core/reactEngine.js` — fallback tool-calling berbasis teks
//! untuk model tanpa native tool calling.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use emora_provider::{Message, SystemContent, ToolCall, ToolDefinition};
use regex::Regex;
use serde_json::Value;

use crate::chat::ChatEvent;
use crate::llm::{BoxFuture, CancelToken, ChatLlm, EngineError, EngineResult};

/// `buildReActPrompt` — instruksi format + daftar tool.
pub fn build_react_prompt(tools: &[ToolDefinition]) -> String {
    if tools.is_empty() {
        return String::new();
    }
    let tool_lines: Vec<String> = tools
        .iter()
        .map(|t| {
            let schema = serde_json::to_string(&t.parameters).unwrap_or_else(|_| "{}".into());
            let desc = if t.description.is_empty() {
                "Tanpa deskripsi"
            } else {
                &t.description
            };
            format!("• {}: {} | Schema: {}", t.name, desc, schema)
        })
        .collect();
    format!(
        "\n[REACT TOOL CALLING MODE — AKTIF]\nModel Anda berjalan dalam mode ReAct karena native tool-calling API tidak tersedia.\nAnda TETAP BISA menggunakan semua alat (tools) di bawah ini dengan mengetik format berikut di dalam balasan Anda:\n\nFORMAT PANGGILAN TOOL:\nTHOUGHT: <jelaskan alasan Anda memilih tool ini>\nACTION: <nama_tool>\nARGS: <JSON object argumen valid, contoh: {{\"path\": \"file.txt\"}}>\n\nDAFTAR TOOL TERSEDIA:\n{}\n\nATURAN REACT:\n1. Jika butuh data/file/eksekusi, tulis THOUGHT, ACTION, dan ARGS. HANYA PANGGIL SATU TOOL PER TURN.\n2. Setelah Anda mengirim ACTION & ARGS, sistem akan menjalankan tool dan mengembalikan OBSERVATION.\n3. Setelah menerima OBSERVATION, analisis hasilnya lalu berikan jawaban akhir ke user (tanpa ACTION/ARGS lagi).\n",
        tool_lines.join("\n")
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedReact {
    pub has_action: bool,
    pub thought: String,
    pub action_name: String,
    pub args: Value,
    pub raw_text: String,
}

fn action_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)ACTION:\s*([a-zA-Z0-9_-]+)").unwrap())
}

/// `parseReActOutput` — THOUGHT/ACTION/ARGS dari teks model.
pub fn parse_react_output(text: &str) -> ParsedReact {
    let Some(action_match) = action_re().captures(text) else {
        return ParsedReact {
            has_action: false,
            thought: String::new(),
            action_name: String::new(),
            args: Value::Object(Default::default()),
            raw_text: text.to_string(),
        };
    };
    let action_name = action_match[1].trim().to_string();

    // THOUGHT: ... sampai ACTION: atau akhir (JS lookahead; di sini
    // potong manual di posisi match ACTION).
    let thought = {
        static THOUGHT_RE: OnceLock<Regex> = OnceLock::new();
        let re = THOUGHT_RE.get_or_init(|| Regex::new(r"(?is)THOUGHT:\s*(.*)").unwrap());
        match re.captures(text) {
            Some(c) => {
                let rest = &c[1];
                let upper = rest.to_uppercase();
                let end = upper.find("ACTION:").unwrap_or(rest.len());
                rest[..end].trim().to_string()
            }
            None => String::new(),
        }
    };

    // ARGS: ... sampai akhir; cari blok JSON {...} greedy di dalamnya.
    let mut args = Value::Object(Default::default());
    static ARGS_RE: OnceLock<Regex> = OnceLock::new();
    let args_re = ARGS_RE.get_or_init(|| Regex::new(r"(?is)ARGS:\s*(.*)$").unwrap());
    if let Some(c) = args_re.captures(text) {
        let raw_args = c[1].trim();
        if let (Some(start), Some(end)) = (raw_args.find('{'), raw_args.rfind('}')) {
            if end > start {
                let json_text = &raw_args[start..=end];
                args = serde_json::from_str(json_text)
                    .unwrap_or_else(|_| serde_json::json!({ "input": json_text }));
            }
        }
    }

    ParsedReact {
        has_action: true,
        thought,
        action_name,
        args,
        raw_text: text.to_string(),
    }
}

pub struct ReactOptions {
    pub max_iterations: usize,
    /// Timeout per invoke (JS: 60 detik).
    pub invoke_timeout: Duration,
}

impl Default for ReactOptions {
    fn default() -> Self {
        ReactOptions {
            max_iterations: 15,
            invoke_timeout: Duration::from_secs(60),
        }
    }
}

/// Eksekutor tool untuk ReAct loop — padanan parameter `executeTool`
/// JS (chat.js mengoper `executeTool`-nya sendiri).
pub type ToolExecutor<'a> = dyn Fn(ToolCall) -> BoxFuture<'a, String> + Send + Sync + 'a;

/// `runReActLoop` — loop teks: invoke tanpa native tools, parse ACTION,
/// eksekusi, kembalikan OBSERVATION sebagai HumanMessage.
pub async fn run_react_loop(
    llm: &dyn ChatLlm,
    messages: &[Message],
    tools: &[ToolDefinition],
    execute_tool: &ToolExecutor<'_>,
    on_event: &mut (dyn FnMut(ChatEvent) + Send),
    cancel: Option<&CancelToken>,
    opts: &ReactOptions,
) -> EngineResult<String> {
    let mut work: Vec<Message> = messages.to_vec();
    let react_instructions = build_react_prompt(tools);
    match work.first_mut() {
        Some(Message::System(content)) => {
            let base = content.to_text();
            *content = SystemContent::Text(format!("{base}\n\n{react_instructions}"));
        }
        _ => work.insert(0, Message::system(react_instructions)),
    }

    let mut iterations = 0usize;
    let mut final_text = String::new();
    while iterations < opts.max_iterations {
        iterations += 1;
        if cancel.is_some_and(|c| c.is_cancelled()) {
            break;
        }
        let invoke = llm.invoke(&work, &[]);
        let response = match tokio::time::timeout(opts.invoke_timeout, invoke).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => {
                return Err(EngineError::new(format!(
                    "timeout {}ms",
                    opts.invoke_timeout.as_millis()
                )))
            }
        };
        let content = response.content.clone();
        final_text = content.clone();
        let parsed = parse_react_output(&content);
        if !parsed.has_action {
            break;
        }

        on_event(ChatEvent::ToolUse {
            name: parsed.action_name.clone(),
            args: parsed.args.clone(),
        });
        let faux_call = ToolCall {
            id: format!("react_{}_{}", crate::session::now_ms(), iterations),
            name: parsed.action_name.clone(),
            args: parsed.args.clone(),
            raw_arguments: None,
        };
        work.push(Message::ai(content));
        let t0 = Instant::now();
        let observation = execute_tool(faux_call).await;
        on_event(ChatEvent::ToolResult {
            name: parsed.action_name.clone(),
            duration_ms: t0.elapsed().as_millis() as u64,
        });
        work.push(Message::human(format!("OBSERVATION:\n{observation}")));
    }
    Ok(final_text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn build_prompt_lists_tools() {
        assert_eq!(build_react_prompt(&[]), "");
        let tools = vec![ToolDefinition::new(
            "read_file",
            "Baca file",
            json!({"type": "object"}),
        )];
        let prompt = build_react_prompt(&tools);
        assert!(prompt.contains("[REACT TOOL CALLING MODE — AKTIF]"));
        assert!(prompt.contains("• read_file: Baca file | Schema:"));
        assert!(prompt.contains("HANYA PANGGIL SATU TOOL PER TURN"));
    }

    #[test]
    fn parse_final_answer_no_action() {
        let parsed = parse_react_output("Ini jawaban akhir tanpa tool.");
        assert!(!parsed.has_action);
        assert_eq!(parsed.raw_text, "Ini jawaban akhir tanpa tool.");
    }

    #[test]
    fn parse_thought_action_args() {
        let parsed = parse_react_output(
            "THOUGHT: perlu baca file dulu\nACTION: read_file\nARGS: {\"path\": \"a.txt\"}",
        );
        assert!(parsed.has_action);
        assert_eq!(parsed.thought, "perlu baca file dulu");
        assert_eq!(parsed.action_name, "read_file");
        assert_eq!(parsed.args, json!({"path": "a.txt"}));
    }

    #[test]
    fn parse_args_invalid_json_falls_back_to_input() {
        let parsed = parse_react_output("ACTION: bash\nARGS: {command: ls}");
        assert!(parsed.has_action);
        assert_eq!(parsed.args, json!({"input": "{command: ls}"}));
    }

    #[test]
    fn parse_action_without_args() {
        let parsed = parse_react_output("ACTION: datetime");
        assert!(parsed.has_action);
        assert_eq!(parsed.args, json!({}));
    }
}
