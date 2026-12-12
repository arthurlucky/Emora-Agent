//! State TUI — padanan `tui/state.js` (reducer) disederhanakan jadi
//! struct + metode mutasi. View selain chat: history sesi, wizard
//! /setup, model picker /model, approval prompt tool.

use emora_engine::Mode;

use crate::wizard::WizardState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
    Tool,
    Notice,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

impl ChatMessage {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        ChatMessage {
            role,
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryItem {
    pub id: String,
    pub title: String,
    pub message_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPicker {
    pub title: String,
    pub models: Vec<String>,
    pub index: usize,
    /// Aksi saat model dipilih: (provider, url, api_key, compat, profile_name)
    pub provider: String,
    pub url: String,
    pub api_key: String,
    pub compat: String,
    pub profile_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPrompt {
    pub tool: String,
    pub args_preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Chat,
    History {
        items: Vec<HistoryItem>,
        index: usize,
    },
    Wizard,
    ModelPicker,
}

#[derive(Debug, Clone)]
pub struct AppState {
    pub messages: Vec<ChatMessage>,
    pub input: String,
    /// Posisi kursor dalam char di input.
    pub cursor: usize,
    /// Scroll offset baris dari bawah (0 = nempel bawah/follow).
    pub scroll_from_bottom: u16,
    pub busy: bool,
    pub busy_label: String,
    pub provider_label: String,
    pub model: String,
    pub session_id: String,
    pub session_title: String,
    pub mode: Mode,
    /// Typewriter effect /stream.
    pub stream: bool,
    pub view: View,
    pub wizard: Option<WizardState>,
    pub picker: Option<ModelPicker>,
    pub approval: Option<ApprovalPrompt>,
    pub input_history: Vec<String>,
    pub history_index: Option<usize>,
    pub quit: bool,
    pub had_conversation: bool,
    /// Nama skill/command untuk autocomplete ("/<slashName>").
    pub skill_commands: Vec<String>,
}

impl AppState {
    pub fn new(session_id: String, session_title: String) -> Self {
        AppState {
            messages: Vec::new(),
            input: String::new(),
            cursor: 0,
            scroll_from_bottom: 0,
            busy: false,
            busy_label: String::new(),
            provider_label: String::new(),
            model: String::new(),
            session_id,
            session_title,
            mode: Mode::Autonomous,
            stream: false,
            view: View::Chat,
            wizard: None,
            picker: None,
            approval: None,
            input_history: Vec::new(),
            history_index: None,
            quit: false,
            had_conversation: false,
            skill_commands: Vec::new(),
        }
    }

    pub fn push(&mut self, role: Role, content: impl Into<String>) {
        self.messages.push(ChatMessage::new(role, content));
        self.scroll_from_bottom = 0;
        if role == Role::User || role == Role::Assistant {
            self.had_conversation = true;
        }
    }

    pub fn notice(&mut self, content: impl Into<String>) {
        self.push(Role::Notice, content);
    }

    pub fn error(&mut self, content: impl Into<String>) {
        self.push(Role::Error, content);
    }

    /// Ambil input untuk submit (kosongkan + catat riwayat).
    pub fn take_input(&mut self) -> String {
        let text = self.input.trim().to_string();
        if !text.is_empty() {
            self.input_history.push(text.clone());
        }
        self.input.clear();
        self.cursor = 0;
        self.history_index = None;
        text
    }

    pub fn insert_char(&mut self, c: char) {
        let byte = char_to_byte(&self.input, self.cursor);
        self.input.insert(byte, c);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        let byte = char_to_byte(&self.input, self.cursor);
        self.input.insert_str(byte, s);
        self.cursor += s.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let byte = char_to_byte(&self.input, self.cursor - 1);
        self.input.remove(byte);
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        let byte = char_to_byte(&self.input, self.cursor);
        if byte < self.input.len() {
            self.input.remove(byte);
        }
    }

    pub fn delete_word_before(&mut self) {
        while self.cursor > 0 {
            let prev = self.input.chars().nth(self.cursor - 1).unwrap_or(' ');
            if prev.is_whitespace() {
                self.backspace();
            } else {
                break;
            }
        }
        while self.cursor > 0 {
            let prev = self.input.chars().nth(self.cursor - 1).unwrap_or(' ');
            if prev.is_whitespace() {
                break;
            }
            self.backspace();
        }
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
    }

    /// Panah atas: riwayat input sebelumnya (bila input satu baris /
    /// kursor di baris pertama — disederhanakan: selalu riwayat).
    pub fn history_prev(&mut self) {
        if self.input_history.is_empty() {
            return;
        }
        let idx = match self.history_index {
            None => self.input_history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_index = Some(idx);
        self.input = self.input_history[idx].clone();
        self.cursor = self.input.chars().count();
    }

    pub fn history_next(&mut self) {
        match self.history_index {
            None => {}
            Some(i) if i + 1 < self.input_history.len() => {
                self.history_index = Some(i + 1);
                self.input = self.input_history[i + 1].clone();
                self.cursor = self.input.chars().count();
            }
            Some(_) => {
                self.history_index = None;
                self.clear_input();
            }
        }
    }

    pub fn scroll_up(&mut self, lines: u16) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_add(lines);
    }

    pub fn scroll_down(&mut self, lines: u16) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(lines);
    }

    pub fn last_assistant(&self) -> Option<&str> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant)
            .map(|m| m.content.as_str())
    }

    pub fn clear_screen(&mut self) {
        self.messages.clear();
        self.scroll_from_bottom = 0;
    }
}

pub fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

/// Daftar perintah slash untuk autocomplete (AVAILABLE_COMMANDS JS).
pub const AVAILABLE_COMMANDS: &[&str] = &[
    "/help",
    "/clear",
    "/reset",
    "/mode",
    "/stream",
    "/scroll",
    "/setup",
    "/model",
    "/history",
    "/skills",
    "/tasks",
    "/gateway",
    "/undo",
    "/redo",
    "/refresh",
    "/restart",
    "/exit",
    "/plugin",
    "/artifact",
    "/learn",
    "/thinking",
    "/compact",
    "/copy",
    "/failover",
    "/tokens",
    "/doctor",
    "/context",
    "/evolve",
    "/swarm",
    "/bot",
    "/records",
    "/btw",
];

/// Saran autocomplete untuk input yang sedang diketik (prefix /...).
pub fn slash_suggestions(input: &str) -> Vec<String> {
    slash_suggestions_with(input, &[])
}

/// Autocomplete termasuk nama skill/command dari registry.
pub fn slash_suggestions_with(input: &str, extra: &[String]) -> Vec<String> {
    let t = input.trim_start();
    if !t.starts_with('/') || t.contains(' ') {
        return Vec::new();
    }
    let mut out: Vec<String> = AVAILABLE_COMMANDS
        .iter()
        .filter(|c| c.starts_with(t) && **c != t)
        .map(|c| c.to_string())
        .collect();
    for c in extra {
        if c.starts_with(t) && c != t && !out.contains(c) {
            out.push(c.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_editing_and_history() {
        let mut s = AppState::new("id".into(), "t".into());
        for c in "halo".chars() {
            s.insert_char(c);
        }
        assert_eq!(s.take_input(), "halo");
        s.insert_str("dunia");
        assert_eq!(s.take_input(), "dunia");
        s.history_prev();
        assert_eq!(s.input, "dunia");
        s.history_prev();
        assert_eq!(s.input, "halo");
        s.history_next();
        assert_eq!(s.input, "dunia");
        s.history_next();
        assert_eq!(s.input, "");
        s.insert_str("satu dua");
        s.delete_word_before();
        assert_eq!(s.input, "satu ");
        s.backspace();
        assert_eq!(s.input, "satu");
    }

    #[test]
    fn suggestions_and_messages() {
        assert!(slash_suggestions("/mo").contains(&"/mode".to_string()));
        assert!(slash_suggestions("/mo").contains(&"/model".to_string()));
        assert!(slash_suggestions("halo").is_empty());
        assert!(slash_suggestions("/mode safe").is_empty());
        let mut s = AppState::new("id".into(), "t".into());
        s.push(Role::User, "hai");
        s.push(Role::Assistant, "halo juga");
        assert_eq!(s.last_assistant(), Some("halo juga"));
        assert!(s.had_conversation);
        s.clear_screen();
        assert!(s.messages.is_empty());
    }
}
