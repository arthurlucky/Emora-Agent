//! Rendering layar chat — padanan `tui/screen.js` + `styles.js`:
//! header provider/model/sesi, area pesan (markdown untuk assistant),
//! saran autocomplete slash, kotak input, status bar mode/busy.
//! View history/wizard/model-picker/approval menggantikan area pesan.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::markdown::{render_markdown, CYAN, DIM, GREEN, MUTED, PRIMARY, PURPLE, RED, YELLOW};
use crate::state::{slash_suggestions_with, AppState, Role, View};
use crate::wizard::WizardStep;

pub fn draw(frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    let input_height = 3 + state.input.matches('\n').count().min(4) as u16;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),            // header
            Constraint::Min(3),               // pesan / view
            Constraint::Length(1),            // saran slash
            Constraint::Length(input_height), // input
            Constraint::Length(1),            // status bar
        ])
        .split(area);

    draw_header(frame, chunks[0], state);
    match &state.view {
        View::Chat => draw_messages(frame, chunks[1], state),
        View::History { items, index } => {
            let mut lines = vec![Line::from(Span::styled(
                "Riwayat sesi (↑↓ pilih, Enter buka, Esc kembali)",
                Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
            ))];
            if items.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  (belum ada sesi)",
                    Style::default().fg(MUTED),
                )));
            }
            for (i, item) in items.iter().enumerate() {
                let cursor = if i == *index { "❯" } else { " " };
                lines.push(Line::from(vec![
                    Span::styled(format!("{cursor} "), Style::default().fg(CYAN)),
                    Span::styled(
                        format!("{}  ", &item.id[..item.id.len().min(8)]),
                        Style::default().fg(DIM),
                    ),
                    Span::styled(item.title.clone(), Style::default().fg(PRIMARY)),
                    Span::styled(
                        format!("  ({} pesan)", item.message_count),
                        Style::default().fg(MUTED),
                    ),
                ]));
            }
            frame.render_widget(Paragraph::new(lines), chunks[1]);
        }
        View::Wizard => draw_wizard(frame, chunks[1], state),
        View::ModelPicker => {
            let mut lines = Vec::new();
            if let Some(picker) = &state.picker {
                lines.push(Line::from(Span::styled(
                    picker.title.clone(),
                    Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
                )));
                for (i, m) in picker.models.iter().enumerate() {
                    let cursor = if i == picker.index { "❯" } else { " " };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{cursor} "), Style::default().fg(CYAN)),
                        Span::styled(m.clone(), Style::default().fg(PRIMARY)),
                    ]));
                }
            }
            frame.render_widget(Paragraph::new(lines), chunks[1]);
        }
    }

    // Saran autocomplete slash.
    let suggestions = slash_suggestions_with(&state.input, &state.skill_commands);
    if !suggestions.is_empty() && state.view == View::Chat {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("  {}", suggestions.join("  ")),
                Style::default().fg(DIM),
            ))),
            chunks[2],
        );
    }

    draw_input(frame, chunks[3], state);
    draw_status(frame, chunks[4], state);

    if let Some(approval) = &state.approval {
        draw_approval(frame, area, approval);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, state: &AppState) {
    let title = if state.session_title.is_empty() {
        "Sesi baru"
    } else {
        &state.session_title
    };
    let line = Line::from(vec![
        Span::styled(
            " EMORA ",
            Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "· {} / {} · sesi {} · {title}",
                state.provider_label,
                state.model,
                &state.session_id[..state.session_id.len().min(8)]
            ),
            Style::default().fg(MUTED),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_messages(frame: &mut Frame, area: Rect, state: &AppState) {
    let width = area.width.saturating_sub(2).max(10) as usize;
    let mut lines: Vec<Line> = Vec::new();
    for msg in &state.messages {
        match msg.role {
            Role::User => {
                for (i, part) in msg.content.split('\n').enumerate() {
                    lines.push(Line::from(vec![
                        Span::styled(
                            if i == 0 { "❯ " } else { "  " },
                            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(part.to_string(), Style::default().fg(PRIMARY)),
                    ]));
                }
            }
            Role::Assistant => {
                lines.extend(render_markdown(&msg.content, width));
            }
            Role::Tool => {
                lines.push(Line::from(Span::styled(
                    format!("  {}", msg.content),
                    Style::default().fg(DIM),
                )));
            }
            Role::Notice => {
                for part in msg.content.split('\n') {
                    lines.push(Line::from(Span::styled(
                        part.to_string(),
                        Style::default().fg(MUTED),
                    )));
                }
            }
            Role::Error => {
                for part in msg.content.split('\n') {
                    lines.push(Line::from(Span::styled(
                        part.to_string(),
                        Style::default().fg(RED),
                    )));
                }
            }
            Role::System => {
                lines.push(Line::from(Span::styled(
                    msg.content.clone(),
                    Style::default().fg(YELLOW),
                )));
            }
        }
        lines.push(Line::raw(""));
    }
    if state.busy {
        lines.push(Line::from(Span::styled(
            format!("  ⏳ {}", state.busy_label),
            Style::default().fg(YELLOW),
        )));
    }
    let total = lines.len() as u16;
    let height = area.height;
    let max_scroll = total.saturating_sub(height);
    let scroll = max_scroll.saturating_sub(state.scroll_from_bottom.min(max_scroll));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
}

fn draw_wizard(frame: &mut Frame, area: Rect, state: &AppState) {
    let mut lines = vec![Line::from(Span::styled(
        "Setup Wizard (/setup)",
        Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
    ))];
    if let Some(w) = &state.wizard {
        let step_label = match w.current_step() {
            WizardStep::Provider => "Pilih provider (↑↓ + Enter):",
            WizardStep::ApiKey => "Masukkan API key (Enter lanjut):",
            WizardStep::Url => "Masukkan URL endpoint (Enter lanjut):",
            WizardStep::Model => "Pilih model (↑↓ + Enter):",
            WizardStep::Confirm => "Konfirmasi (Enter simpan, Esc batal):",
        };
        lines.push(Line::from(Span::styled(
            step_label,
            Style::default().fg(PRIMARY),
        )));
        if let Some(url) = &w.key_url {
            if w.current_step() == WizardStep::ApiKey {
                lines.push(Line::from(Span::styled(
                    format!("  ℹ Dapatkan API Key di: {url}"),
                    Style::default().fg(MUTED),
                )));
            }
        }
        match w.current_step() {
            WizardStep::Provider => {
                for (i, c) in crate::wizard::provider_choices().iter().enumerate() {
                    let cursor = if i == w.option_index { "❯" } else { " " };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{cursor} "), Style::default().fg(CYAN)),
                        Span::styled(c.label.clone(), Style::default().fg(PRIMARY)),
                        Span::styled(format!("  ({})", c.hint), Style::default().fg(DIM)),
                    ]));
                }
            }
            WizardStep::Model => {
                for (i, c) in w.model_choices.iter().enumerate() {
                    let cursor = if i == w.option_index { "❯" } else { " " };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{cursor} "), Style::default().fg(CYAN)),
                        Span::styled(c.label.clone(), Style::default().fg(PRIMARY)),
                    ]));
                }
            }
            WizardStep::ApiKey => {
                lines.push(Line::from(Span::styled(
                    format!("  {}", "*".repeat(w.text_buffer.chars().count())),
                    Style::default().fg(PRIMARY),
                )));
            }
            WizardStep::Url => {
                lines.push(Line::from(Span::styled(
                    format!("  {}", w.text_buffer),
                    Style::default().fg(PRIMARY),
                )));
            }
            WizardStep::Confirm => {
                lines.push(Line::from(format!(
                    "  Provider: {}",
                    w.provider.clone().unwrap_or_default()
                )));
                if !w.url.is_empty() {
                    lines.push(Line::from(format!("  URL: {}", w.url)));
                }
                lines.push(Line::from(format!("  Model: {}", w.model)));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_input(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if state.busy { YELLOW } else { CYAN }))
        .title(if state.busy {
            " ⏳ bekerja… "
        } else {
            " pesan "
        });
    let text = if state.input.is_empty() {
        Line::from(Span::styled(
            "Ketik pesan… (/help untuk perintah)",
            Style::default().fg(DIM),
        ))
    } else {
        Line::from(Span::styled(
            state.input.clone(),
            Style::default().fg(PRIMARY),
        ))
    };
    frame.render_widget(
        Paragraph::new(text).block(block).wrap(Wrap { trim: false }),
        area,
    );
    // Kursor terminal di posisi edit (baris terakhir input).
    let inner_x = area.x + 1;
    let inner_y = area.y + 1;
    let before: String = state.input.chars().take(state.cursor).collect();
    let line_idx = before.matches('\n').count() as u16;
    let col = before
        .rsplit('\n')
        .next()
        .map(|s| s.chars().count())
        .unwrap_or(0) as u16;
    let x = (inner_x + col).min(area.x + area.width.saturating_sub(2));
    let y = (inner_y + line_idx).min(area.y + area.height.saturating_sub(2));
    frame.set_cursor_position((x, y));
}

fn draw_status(frame: &mut Frame, area: Rect, state: &AppState) {
    let busy = if state.busy { " ⏳" } else { "" };
    let line = Line::from(Span::styled(
        format!(
            " mode:{} · {}/{}{} · Enter kirim · Shift+Enter baris baru · PgUp/PgDn scroll · Ctrl+C batal/keluar",
            state.mode.as_str(),
            state.provider_label,
            state.model,
            busy
        ),
        Style::default().fg(DIM),
    ));
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_approval(frame: &mut Frame, area: Rect, approval: &crate::state::ApprovalPrompt) {
    let w = area.width.saturating_sub(8).min(72);
    let h = 7u16;
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);
    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from(Span::styled(
            format!("⚠ Tool \"{}\" butuh izin", approval.tool),
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            approval.args_preview.clone(),
            Style::default().fg(MUTED),
        )),
        Line::raw(""),
        Line::from(Span::styled(
            "[y] izinkan sekali   [a] selalu turn ini   [n/Esc] tolak",
            Style::default().fg(PRIMARY),
        )),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(YELLOW))
                    .title(" approval "),
            )
            .wrap(Wrap { trim: false }),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn render(state: &AppState) -> String {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, state)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_chat_screen() {
        let mut state = AppState::new("abcdef123456".into(), "Sesi uji".into());
        state.provider_label = "Groq".into();
        state.model = "llama-3.3".into();
        state.push(Role::User, "halo");
        state.push(Role::Assistant, "**halo juga**");
        let screen = render(&state);
        assert!(screen.contains("EMORA"));
        assert!(screen.contains("Groq"));
        assert!(screen.contains("halo"));
        assert!(screen.contains("halo juga"));
        assert!(screen.contains("mode:autonomous"));
        assert!(screen.contains("pesan"));
    }

    #[test]
    fn renders_wizard_and_approval() {
        let mut state = AppState::new("id".into(), "t".into());
        state.view = View::Wizard;
        state.wizard = Some(crate::wizard::WizardState::new());
        let screen = render(&state);
        assert!(screen.contains("Setup Wizard"));
        assert!(screen.contains("Groq"));
        state.view = View::Chat;
        state.approval = Some(crate::state::ApprovalPrompt {
            tool: "bash".into(),
            args_preview: "{\"command\":\"ls\"}".into(),
        });
        let screen = render(&state);
        assert!(screen.contains("butuh izin"));
        assert!(screen.contains("bash"));
    }
}
