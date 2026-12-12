//! Port `cli/select.js` — toolkit prompt CLI: select (panah ↑↓, ESC =
//! kembali "__back__", Ctrl+C batal), confirm, input (secret = `*`),
//! sectionHeader/Footer, success/warn/error/info line.
//!
//! Divergensi: tanpa TTY (pipe/test) select jatuh ke daftar bernomor +
//! baca baris (JS raw-stdin akan menggantung); Ctrl+C mengembalikan
//! `Err(Cancelled)` alih-alih `process.exit(0)` supaya pemanggil yang
//! memutuskan exit code.

use std::io::{BufRead, IsTerminal, Write};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub value: String,
    pub hint: String,
    pub disabled: bool,
}

impl Choice {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Choice {
            label: label.into(),
            value: value.into(),
            hint: String::new(),
            disabled: false,
        }
    }
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

pub fn section_header(title: &str, subtitle: &str) {
    println!(
        "\n  ╭─ {title} {}",
        "─".repeat(50usize.saturating_sub(title.len()))
    );
    if !subtitle.is_empty() {
        println!("  │  {subtitle}");
    }
    println!("  │");
}

pub fn section_footer() {
    println!("  ╰{}\n", "─".repeat(60));
}

pub fn success_line(msg: &str) {
    println!("  ✓ {msg}");
}

pub fn warn_line(msg: &str) {
    println!("  ⚠ {msg}");
}

pub fn error_line(msg: &str) {
    eprintln!("  ✗ {msg}");
}

pub fn info_line(label: &str, value: &str) {
    println!("  {:<22}{value}", label);
}

/// Parse pilihan bernomor (fallback non-TTY): "3" → indeks 2; kosong →
/// default; di luar rentang/disabled → None.
pub fn parse_numbered_choice(input: &str, choices: &[Choice], default: usize) -> Option<usize> {
    let t = input.trim();
    if t.is_empty() {
        return choices
            .get(default)
            .filter(|c| !c.disabled)
            .map(|_| default);
    }
    let n: usize = t.parse().ok()?;
    if n == 0 || n > choices.len() {
        return None;
    }
    let idx = n - 1;
    if choices[idx].disabled {
        None
    } else {
        Some(idx)
    }
}

fn next_enabled(choices: &[Choice], from: usize, dir: i32) -> usize {
    let n = choices.len();
    if n == 0 {
        return 0;
    }
    let mut idx = from;
    for _ in 0..n {
        idx = (idx as i32 + dir).rem_euclid(n as i32) as usize;
        if !choices[idx].disabled {
            return idx;
        }
    }
    from
}

/// `select(question, choices)` → value terpilih, atau "__back__" (ESC).
pub fn select(question: &str, choices: &[Choice]) -> Result<String, Cancelled> {
    if choices.is_empty() {
        return Ok("__back__".to_string());
    }
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        select_arrow(question, choices)
    } else {
        select_numbered(question, choices)
    }
}

fn select_numbered(question: &str, choices: &[Choice]) -> Result<String, Cancelled> {
    println!("  {question}");
    for (i, c) in choices.iter().enumerate() {
        let hint = if c.hint.is_empty() {
            String::new()
        } else {
            format!("  ({})", c.hint)
        };
        println!("    {}. {}{}", i + 1, c.label, hint);
    }
    loop {
        print!(
            "  Pilih nomor [1-{}] (kosong = 1, q = kembali): ",
            choices.len()
        );
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) => return Err(Cancelled), // EOF
            Ok(_) => {}
            Err(_) => return Err(Cancelled),
        }
        let t = line.trim().to_lowercase();
        if t == "q" || t == "esc" {
            return Ok("__back__".to_string());
        }
        match parse_numbered_choice(&line, choices, 0) {
            Some(idx) => {
                println!("  ✓ {}", choices[idx].label);
                return Ok(choices[idx].value.clone());
            }
            None => println!("  Pilihan tidak valid."),
        }
    }
}

fn select_arrow(question: &str, choices: &[Choice]) -> Result<String, Cancelled> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    let visible = 10usize;
    let mut idx = next_enabled(choices, choices.len() - 1, 1);
    if choices[idx].disabled {
        idx = 0;
    }
    println!("  {question}");
    let draw = |idx: usize, first: bool| {
        let mut out = String::new();
        if !first {
            // Naik ke awal daftar: visible baris + footer.
            let shown = visible.min(choices.len());
            out.push_str(&format!("\x1b[{}A", shown + 1));
        }
        let start = if idx >= visible { idx - visible + 1 } else { 0 };
        for (i, c) in choices.iter().enumerate().skip(start).take(visible) {
            let cursor = if i == idx { "❯" } else { " " };
            let hint = if c.hint.is_empty() {
                String::new()
            } else {
                format!("  ({})", c.hint)
            };
            out.push_str(&format!("\r\x1b[2K  {cursor} {}{hint}\n", c.label));
        }
        out.push_str(&format!(
            "\r\x1b[2K  [ESC: kembali • CTRL+C: keluar] [{}/{}]\n",
            idx + 1,
            choices.len()
        ));
        print!("{out}");
        let _ = std::io::stdout().flush();
    };
    draw(idx, true);
    enable_raw_mode().map_err(|_| Cancelled)?;
    let result = loop {
        match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    break Err(Cancelled);
                }
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        idx = next_enabled(choices, idx, -1);
                        draw(idx, false);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        idx = next_enabled(choices, idx, 1);
                        draw(idx, false);
                    }
                    KeyCode::Enter => break Ok(choices[idx].value.clone()),
                    KeyCode::Esc => break Ok("__back__".to_string()),
                    _ => {}
                }
            }
            Ok(_) => {}
            Err(_) => break Err(Cancelled),
        }
    };
    let _ = disable_raw_mode();
    if let Ok(v) = &result {
        if v != "__back__" {
            if let Some(c) = choices.iter().find(|c| &c.value == v) {
                println!("  ✓ {}", c.label);
            }
        }
    }
    result
}

/// `confirm(question, {default})` = select Ya/Tidak.
pub fn confirm(question: &str, default_yes: bool) -> Result<bool, Cancelled> {
    let choices = if default_yes {
        vec![Choice::new("Ya", "ya"), Choice::new("Tidak", "tidak")]
    } else {
        vec![Choice::new("Tidak", "tidak"), Choice::new("Ya", "ya")]
    };
    match select(question, &choices) {
        Ok(v) => Ok(v == "ya"),
        Err(e) => Err(e),
    }
}

/// `input(prompt, defaultVal, secret)` — trim, kosong → default.
/// Secret di TTY: raw mode, echo `*` per karakter.
pub fn input(prompt: &str, default_val: &str, secret: bool) -> Result<String, Cancelled> {
    if secret && std::io::stdin().is_terminal() {
        return input_secret(prompt, default_val);
    }
    if default_val.is_empty() {
        print!("  {prompt} ");
    } else {
        print!("  {prompt} [{default_val}] ");
    }
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) => Err(Cancelled),
        Ok(_) => {
            let t = line.trim();
            Ok(if t.is_empty() {
                default_val.to_string()
            } else {
                t.to_string()
            })
        }
        Err(_) => Err(Cancelled),
    }
}

fn input_secret(prompt: &str, default_val: &str) -> Result<String, Cancelled> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    print!("  {prompt} ");
    let _ = std::io::stdout().flush();
    enable_raw_mode().map_err(|_| Cancelled)?;
    let mut buf = String::new();
    let result = loop {
        match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    break Err(Cancelled);
                }
                match key.code {
                    KeyCode::Enter => break Ok(()),
                    KeyCode::Backspace => {
                        if buf.pop().is_some() {
                            print!("\x08 \x08");
                            let _ = std::io::stdout().flush();
                        }
                    }
                    KeyCode::Char(c) => {
                        buf.push(c);
                        print!("*");
                        let _ = std::io::stdout().flush();
                    }
                    _ => {}
                }
            }
            Ok(_) => {}
            Err(_) => break Err(Cancelled),
        }
    };
    let _ = disable_raw_mode();
    println!();
    result.map(|_| {
        if buf.is_empty() {
            default_val.to_string()
        } else {
            buf
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Vec<Choice> {
        vec![
            Choice::new("Satu", "1"),
            Choice {
                label: "Dua".into(),
                value: "2".into(),
                hint: String::new(),
                disabled: true,
            },
            Choice::new("Tiga", "3"),
        ]
    }

    #[test]
    fn numbered_choice_parsing() {
        let c = choices();
        assert_eq!(parse_numbered_choice("", &c, 0), Some(0));
        assert_eq!(parse_numbered_choice("3", &c, 0), Some(2));
        assert_eq!(parse_numbered_choice("2", &c, 0), None); // disabled
        assert_eq!(parse_numbered_choice("9", &c, 0), None);
        assert_eq!(parse_numbered_choice("abc", &c, 0), None);
        assert_eq!(next_enabled(&c, 0, 1), 2);
        assert_eq!(next_enabled(&c, 2, 1), 0);
        assert_eq!(next_enabled(&c, 0, -1), 2);
    }
}
