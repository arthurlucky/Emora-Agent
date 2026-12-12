//! Port of `core/linkBudget.js` — context-window guard.
//!
//! If total message length passes 90% of the budget, oldest history is
//! dropped first; the system message (index 0) and the latest message
//! always survive. Length is counted in UTF-16 code units to match JS
//! `String.length` exactly (the JS guard is char-based, ~4 chars/token).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn new(role: impl Into<String>, content: impl Into<String>) -> Self {
        ChatMessage {
            role: role.into(),
            content: content.into(),
        }
    }

    fn len_utf16(&self) -> usize {
        self.content.encode_utf16().count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetResult {
    pub messages: Vec<ChatMessage>,
    pub trimmed: bool,
    pub dropped: usize,
}

const KEEP_RATIO: f64 = 0.9;
pub const DEFAULT_MAX_CHARS: usize = 200_000;

pub fn enforce_link_budget(messages: Vec<ChatMessage>, max_chars: usize) -> BudgetResult {
    let budget = (max_chars as f64 * KEEP_RATIO).floor() as usize;
    let total: usize = messages.iter().map(ChatMessage::len_utf16).sum();
    if total <= budget {
        return BudgetResult {
            messages,
            trimmed: false,
            dropped: 0,
        };
    }

    let mut out = messages;
    let mut dropped = 0usize;
    // Drop oldest history (index 1..n-2); keep system (0) and last.
    while out.len() > 2 && out.iter().map(ChatMessage::len_utf16).sum::<usize>() > budget {
        out.remove(1);
        dropped += 1;
    }
    // Hard cap (unreachable given the loop above, kept for parity):
    // still over → system + last only.
    if out.len() > 2 && out.iter().map(ChatMessage::len_utf16).sum::<usize>() > budget {
        dropped += out.len() - 2;
        let last = out.pop().expect("len > 2");
        let system = out.into_iter().next().expect("len > 2");
        return BudgetResult {
            messages: vec![system, last],
            trimmed: true,
            dropped,
        };
    }
    BudgetResult {
        messages: out,
        trimmed: true,
        dropped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage::new(role, content)
    }

    // Ported from core/__tests__/linkBudget.test.js
    #[test]
    fn under_limit_untouched() {
        let msgs = vec![msg("user", "halo"), msg("assistant", "hai")];
        let r = enforce_link_budget(msgs, 200_000);
        assert!(!r.trimmed);
        assert_eq!(r.messages.len(), 2);
    }

    #[test]
    fn over_limit_oldest_history_dropped_first() {
        let big = "x".repeat(80_000);
        let msgs = vec![
            msg("system", "system prompt"),
            msg("user", &big),
            msg("assistant", &big),
            msg("user", "pertanyaan terbaru"),
        ];
        let r = enforce_link_budget(msgs, 150_000);
        assert!(r.trimmed);
        assert!(r.dropped >= 1);
        assert_eq!(r.messages[0].role, "system");
        assert_eq!(r.messages.last().unwrap().content, "pertanyaan terbaru");
    }

    #[test]
    fn extreme_over_keeps_system_and_last() {
        let huge = "y".repeat(300_000);
        let msgs = vec![
            msg("system", "sys"),
            msg("user", &huge),
            msg("user", "last"),
        ];
        let r = enforce_link_budget(msgs, 200_000);
        assert!(r.trimmed);
        assert_eq!(r.messages[0].role, "system");
        assert_eq!(r.messages.last().unwrap().content, "last");
    }
}
