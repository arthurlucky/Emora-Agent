//! Pemetaan tombol TUI — padanan `tui/keys.js` disederhanakan ke enum
//! Action murni (key event crossterm → Action), dieksekusi app.rs.
//!
//! Enter kirim, Shift/Alt+Enter baris baru, Ctrl+C batalkan turn yang
//! jalan / keluar bila idle, Ctrl+D keluar, Esc batal/tutup view,
//! ↑↓ riwayat input (atau navigasi menu), PgUp/PgDn scroll,
//! Ctrl+A/E/U/W edit baris, Tab autocomplete slash.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Submit,
    Newline,
    CancelOrQuit,
    Quit,
    Escape,
    HistoryPrev,
    HistoryNext,
    ScrollUp,
    ScrollDown,
    CursorLeft,
    CursorRight,
    CursorHome,
    CursorEnd,
    Backspace,
    Delete,
    DeleteWord,
    ClearLine,
    Complete,
    Char(char),
    None,
}

pub fn map_key(key: KeyEvent) -> Action {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Enter if shift || alt => Action::Newline,
        KeyCode::Enter => Action::Submit,
        KeyCode::Char('c') if ctrl => Action::CancelOrQuit,
        KeyCode::Char('d') if ctrl => Action::Quit,
        KeyCode::Char('a') if ctrl => Action::CursorHome,
        KeyCode::Char('e') if ctrl => Action::CursorEnd,
        KeyCode::Char('u') if ctrl => Action::ClearLine,
        KeyCode::Char('w') if ctrl => Action::DeleteWord,
        KeyCode::Char('l') if ctrl => Action::ClearLine,
        KeyCode::Esc => Action::Escape,
        KeyCode::Up => Action::HistoryPrev,
        KeyCode::Down => Action::HistoryNext,
        KeyCode::PageUp => Action::ScrollUp,
        KeyCode::PageDown => Action::ScrollDown,
        KeyCode::Left => Action::CursorLeft,
        KeyCode::Right => Action::CursorRight,
        KeyCode::Home => Action::CursorHome,
        KeyCode::End => Action::CursorEnd,
        KeyCode::Backspace => Action::Backspace,
        KeyCode::Delete => Action::Delete,
        KeyCode::Tab => Action::Complete,
        KeyCode::Char(c) if !ctrl => Action::Char(c),
        _ => Action::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn key_mapping() {
        assert_eq!(
            map_key(key(KeyCode::Enter, KeyModifiers::NONE)),
            Action::Submit
        );
        assert_eq!(
            map_key(key(KeyCode::Enter, KeyModifiers::SHIFT)),
            Action::Newline
        );
        assert_eq!(
            map_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Action::CancelOrQuit
        );
        assert_eq!(
            map_key(key(KeyCode::Esc, KeyModifiers::NONE)),
            Action::Escape
        );
        assert_eq!(
            map_key(key(KeyCode::Up, KeyModifiers::NONE)),
            Action::HistoryPrev
        );
        assert_eq!(
            map_key(key(KeyCode::Char('x'), KeyModifiers::NONE)),
            Action::Char('x')
        );
        assert_eq!(
            map_key(key(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Action::None
        );
    }
}
