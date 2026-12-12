//! Port `tui/markdown.js` — renderer markdown dasar ke baris ratatui.
//! "Bukan parser CommonMark lengkap": heading #–####, bold/italic/code
//! inline (tanpa nesting, tanpa link), blockquote, list -/*/nomor,
//! fenced code block berbingkai, tabel berbingkai, hr. Tiap baris sumber
//! diproses sendiri (paragraf tidak digabung ulang), wrapping per kata.
//!
//! Divergensi: JS meng-highlight kode via cli-highlight; di sini isi code
//! block polos satu warna (tidak ada padanan ringan yang setara).
//! Warna mengikuti palet GitHub-dark styles.js.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

pub const CYAN: Color = Color::Rgb(0x58, 0xa6, 0xff);
pub const GREEN: Color = Color::Rgb(0x3f, 0xb9, 0x50);
pub const YELLOW: Color = Color::Rgb(0xd2, 0x99, 0x22);
pub const RED: Color = Color::Rgb(0xf8, 0x51, 0x49);
pub const PURPLE: Color = Color::Rgb(0xa3, 0x71, 0xf7);
pub const MUTED: Color = Color::Rgb(0x8b, 0x94, 0x9e);
pub const DIM: Color = Color::Rgb(0x6e, 0x76, 0x81);
pub const PRIMARY: Color = Color::Rgb(0xe6, 0xed, 0xf3);
pub const BORDER: Color = Color::Rgb(0x30, 0x36, 0x3d);

fn plain() -> Style {
    Style::default().fg(PRIMARY)
}

/// Inline: `code` dulu (literal, ungu), **bold**, *italic*/_italic_
/// (hanya bila bukan spasi di sisi dalam marker). Tanpa rekursi.
pub fn style_inline(text: &str) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let flush = |buf: &mut String, spans: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            spans.push(Span::styled(std::mem::take(buf), plain()));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        // `code`
        if c == '`' {
            if let Some(end) = find_from(&chars, i + 1, '`') {
                if end > i + 1 {
                    flush(&mut buf, &mut spans);
                    let inner: String = chars[i + 1..end].iter().collect();
                    spans.push(Span::styled(inner, Style::default().fg(PURPLE)));
                    i = end + 1;
                    continue;
                }
            }
        }
        // **bold**
        if c == '*' && chars.get(i + 1) == Some(&'*') {
            if let Some(end) = find_pair(&chars, i + 2) {
                if end > i + 2 {
                    flush(&mut buf, &mut spans);
                    let inner: String = chars[i + 2..end].iter().collect();
                    spans.push(Span::styled(inner, plain().add_modifier(Modifier::BOLD)));
                    i = end + 2;
                    continue;
                }
            }
        }
        // *italic* / _italic_
        if (c == '*' || c == '_')
            && chars
                .get(i + 1)
                .is_some_and(|n| !n.is_whitespace() && *n != c)
        {
            if let Some(end) = find_from(&chars, i + 1, c) {
                if end > i + 1 && !chars[end - 1].is_whitespace() {
                    flush(&mut buf, &mut spans);
                    let inner: String = chars[i + 1..end].iter().collect();
                    spans.push(Span::styled(inner, plain().add_modifier(Modifier::ITALIC)));
                    i = end + 1;
                    continue;
                }
            }
        }
        buf.push(c);
        i += 1;
    }
    flush(&mut buf, &mut spans);
    if spans.is_empty() {
        spans.push(Span::raw(""));
    }
    spans
}

fn find_from(chars: &[char], from: usize, target: char) -> Option<usize> {
    (from..chars.len()).find(|&j| chars[j] == target)
}

fn find_pair(chars: &[char], from: usize) -> Option<usize> {
    (from..chars.len().saturating_sub(1)).find(|&j| chars[j] == '*' && chars[j + 1] == '*')
}

fn visible_len(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

/// Wrap spans per kata ke `width` kolom (min 10 seperti JS); kata yang
/// lebih panjang dari width dipotong keras. `indent` = prefix baris
/// lanjutan (hanging indent list/quote).
fn wrap_spans(spans: Vec<Span<'static>>, width: usize, indent: &str) -> Vec<Line<'static>> {
    let width = width.max(10);
    if visible_len(&spans) <= width {
        return vec![Line::from(spans)];
    }
    // Pecah jadi kata-kata ber-style.
    #[derive(Clone)]
    struct Word {
        text: String,
        style: Style,
    }
    let mut words: Vec<Word> = Vec::new();
    for span in &spans {
        for (idx, part) in span.content.split(' ').enumerate() {
            if idx > 0 {
                words.push(Word {
                    text: " ".into(),
                    style: span.style,
                });
            }
            if !part.is_empty() {
                words.push(Word {
                    text: part.to_string(),
                    style: span.style,
                });
            }
        }
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut cur_len = 0usize;
    let indent_len = indent.chars().count();
    let mut first = true;
    let avail = |first: bool| {
        if first {
            width
        } else {
            width.saturating_sub(indent_len).max(10)
        }
    };
    for word in words {
        let wlen = word.text.chars().count();
        if word.text == " " {
            if cur_len == 0 || cur_len + 1 > avail(first) {
                continue;
            }
            cur.push(Span::styled(" ", word.style));
            cur_len += 1;
            continue;
        }
        if cur_len > 0 && cur_len + wlen > avail(first) {
            lines.push(Line::from(std::mem::take(&mut cur)));
            first = false;
            cur_len = 0;
            if !indent.is_empty() {
                cur.push(Span::styled(indent.to_string(), Style::default().fg(DIM)));
                cur_len = indent_len;
            }
        }
        // Kata lebih panjang dari ruang: potong keras.
        let mut rest = word.text.as_str();
        loop {
            let room = avail(first).saturating_sub(cur_len);
            if rest.chars().count() <= room {
                cur.push(Span::styled(rest.to_string(), word.style));
                cur_len += rest.chars().count();
                break;
            }
            if room == 0 {
                lines.push(Line::from(std::mem::take(&mut cur)));
                first = false;
                cur_len = 0;
                if !indent.is_empty() {
                    cur.push(Span::styled(indent.to_string(), Style::default().fg(DIM)));
                    cur_len = indent_len;
                }
                continue;
            }
            let cut: String = rest.chars().take(room).collect();
            let cut_len = cut.len();
            cur.push(Span::styled(cut, word.style));
            rest = &rest[cut_len..];
            lines.push(Line::from(std::mem::take(&mut cur)));
            first = false;
            cur_len = 0;
            if !indent.is_empty() {
                cur.push(Span::styled(indent.to_string(), Style::default().fg(DIM)));
                cur_len = indent_len;
            }
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(Line::from(cur));
    }
    lines
}

fn hr(width: usize) -> Line<'static> {
    Line::from(Span::styled(
        "─".repeat(width.max(1)),
        Style::default().fg(BORDER),
    ))
}

fn is_hr(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 3
        && matches!(t.chars().next(), Some('-' | '*' | '_'))
        && t.chars().all(|c| c == t.chars().next().unwrap())
}

fn split_cells(line: &str) -> Vec<String> {
    let t = line.trim().trim_start_matches('|').trim_end_matches('|');
    t.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_table_sep(line: &str) -> bool {
    let t = line.trim();
    t.contains('-') && t.chars().all(|c| matches!(c, '|' | ':' | '-' | ' ' | '\t'))
}

fn render_table(header: &[String], rows: &[Vec<String>], width: usize) -> Vec<Line<'static>> {
    let cols = header.len();
    let mut widths: Vec<usize> = (0..cols)
        .map(|i| {
            let mut w = header[i].chars().count().max(3);
            for r in rows {
                if let Some(c) = r.get(i) {
                    w = w.max(c.chars().count());
                }
            }
            w
        })
        .collect();
    // Total = sum + 3*cols + 1 (padding + separator). Kecilkan proporsional.
    let total = |ws: &[usize]| ws.iter().sum::<usize>() + 3 * cols + 1;
    if total(&widths) > width && width > 3 * cols + 1 {
        let budget = width - (3 * cols + 1);
        let sum: usize = widths.iter().sum();
        for w in widths.iter_mut() {
            *w = ((*w * budget) / sum.max(1)).max(3);
        }
    }
    let border = Style::default().fg(BORDER);
    let rule = |left: &str, mid: &str, right: &str| -> Line<'static> {
        let mut s = String::from(left);
        for (i, w) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            s.push_str(if i + 1 == cols { right } else { mid });
        }
        Line::from(Span::styled(s, border))
    };
    let row_line = |cells: &[String], header_row: bool| -> Line<'static> {
        let mut spans = vec![Span::styled("│", border)];
        for (i, &w) in widths.iter().enumerate() {
            let cell = cells.get(i).cloned().unwrap_or_default();
            let truncated = if cell.chars().count() > w {
                let mut t: String = cell.chars().take(w.saturating_sub(1)).collect();
                t.push('…');
                t
            } else {
                cell
            };
            let pad = w - truncated.chars().count();
            spans.push(Span::raw(" "));
            if header_row {
                spans.push(Span::styled(
                    truncated,
                    plain().add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.extend(style_inline(&truncated));
            }
            spans.push(Span::raw(" ".repeat(pad + 1)));
            spans.push(Span::styled("│", border));
        }
        Line::from(spans)
    };
    let mut out = vec![
        rule("┌", "┬", "┐"),
        row_line(header, true),
        rule("├", "┼", "┤"),
    ];
    for r in rows {
        out.push(row_line(r, false));
    }
    out.push(rule("└", "┴", "┘"));
    out
}

/// `renderMarkdown(text, width)` → baris-baris ratatui.
pub fn render_markdown(text: &str, width: usize) -> Vec<Line<'static>> {
    let width = width.max(10);
    let normalized = text.replace("\r\n", "\n");
    if normalized.trim().is_empty() {
        return Vec::new();
    }
    let src: Vec<&str> = normalized.split('\n').collect();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut i = 0;
    while i < src.len() {
        let line = src[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push(Line::raw(""));
            i += 1;
            continue;
        }
        // Fenced code
        if let Some(lang) = trimmed.strip_prefix("```") {
            let lang = lang.trim().to_string();
            let mut body: Vec<&str> = Vec::new();
            i += 1;
            while i < src.len() && src[i].trim() != "```" {
                body.push(src[i]);
                i += 1;
            }
            i += 1; // fence penutup (atau EOF)
            let border = Style::default().fg(BORDER);
            let title = if lang.is_empty() {
                "  ┌─".to_string()
            } else {
                format!("  ┌─ {lang} ")
            };
            let fill = width.saturating_sub(title.chars().count());
            out.push(Line::from(Span::styled(
                format!("{title}{}", "─".repeat(fill)),
                border,
            )));
            for b in body {
                out.push(Line::from(vec![
                    Span::styled("  │ ", border),
                    Span::styled(b.to_string(), Style::default().fg(GREEN)),
                ]));
            }
            out.push(Line::from(Span::styled(
                format!("  └{}", "─".repeat(width.saturating_sub(3))),
                border,
            )));
            continue;
        }
        // Tabel
        if line.contains('|') && i + 1 < src.len() && is_table_sep(src[i + 1]) {
            let header = split_cells(line);
            let mut rows = Vec::new();
            i += 2;
            while i < src.len() && !src[i].trim().is_empty() && src[i].contains('|') {
                rows.push(split_cells(src[i]));
                i += 1;
            }
            out.extend(render_table(&header, &rows, width));
            continue;
        }
        // Heading #..####
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=4).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            let content = trimmed[hashes + 1..].trim();
            let style = match hashes {
                1 => plain().add_modifier(Modifier::BOLD),
                2 => Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
                _ => plain().add_modifier(Modifier::BOLD),
            };
            let mut spans = style_inline(content);
            for s in spans.iter_mut() {
                if s.style.fg == Some(PRIMARY) {
                    s.style = style;
                }
            }
            out.extend(wrap_spans(spans, width, ""));
            if hashes <= 2 {
                out.push(hr(width.min(content.chars().count() + 2)));
            }
            i += 1;
            continue;
        }
        if is_hr(line) {
            out.push(hr(width));
            i += 1;
            continue;
        }
        // Blockquote
        if let Some(rest) = trimmed.strip_prefix("> ") {
            let mut spans = vec![Span::styled("│ ", Style::default().fg(DIM))];
            spans.extend(
                style_inline(rest)
                    .into_iter()
                    .map(|s| Span::styled(s.content, Style::default().fg(MUTED))),
            );
            out.extend(wrap_spans(spans, width, "  "));
            i += 1;
            continue;
        }
        // List bullet / nomor (indent dipertahankan)
        let indent_len = line.len() - line.trim_start().len();
        let indent = &line[..indent_len];
        let bullet = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "));
        let numbered = {
            let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() && trimmed[digits.len()..].starts_with(". ") {
                Some((digits.clone(), &trimmed[digits.len() + 2..]))
            } else {
                None
            }
        };
        if let Some(rest) = bullet {
            let mut spans = vec![
                Span::raw(indent.to_string()),
                Span::styled("• ", Style::default().fg(CYAN)),
            ];
            spans.extend(style_inline(rest));
            let hang = format!("{}  ", indent);
            out.extend(wrap_spans(spans, width, &hang));
            i += 1;
            continue;
        }
        if let Some((num, rest)) = numbered {
            let marker = format!("{num}. ");
            let mut spans = vec![
                Span::raw(indent.to_string()),
                Span::styled(marker.clone(), Style::default().fg(CYAN)),
            ];
            spans.extend(style_inline(rest));
            let hang = format!("{}{}", indent, " ".repeat(marker.len()));
            out.extend(wrap_spans(spans, width, &hang));
            i += 1;
            continue;
        }
        // Paragraf
        out.extend(wrap_spans(style_inline(line), width, ""));
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn inline_styles() {
        let spans = style_inline("Use `npm i` **bold** *it* _it2_ [x](http://y)");
        let joined: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, "Use npm i bold it it2 [x](http://y)");
        assert!(spans.iter().any(|s| s.style.fg == Some(PURPLE)));
        assert!(spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::BOLD)));
        // marker tak tertutup literal
        let spans = style_inline("**belum tutup");
        assert_eq!(spans[0].content.as_ref(), "**belum tutup");
    }

    #[test]
    fn blocks_heading_list_quote_hr() {
        let lines = render_markdown("# Judul\n\n- satu\n- dua\n\n> kutip\n\n---\n\nbiasa", 40);
        let t = text_of(&lines);
        assert_eq!(t[0], "Judul");
        assert!(t[1].starts_with('─'));
        assert!(t.contains(&"• satu".to_string()));
        assert!(t.contains(&"│ kutip".to_string()));
        assert!(t
            .iter()
            .any(|l| l.chars().all(|c| c == '─') && l.len() > 10));
        assert_eq!(t.last().unwrap(), "biasa");
        // ##### bukan heading
        let t = text_of(&render_markdown("##### bukan", 40));
        assert_eq!(t[0], "##### bukan");
    }

    #[test]
    fn code_block_and_table() {
        let lines = render_markdown("```rust\nfn main() {}\n```", 40);
        let t = text_of(&lines);
        assert!(t[0].contains("rust"));
        assert_eq!(t[1], "  │ fn main() {}");
        assert!(t[2].starts_with("  └"));
        let lines = render_markdown("| A | B |\n|---|---|\n| 1 | 2 |", 40);
        let t = text_of(&lines);
        assert!(t[0].starts_with('┌'));
        assert!(t[1].contains('A') && t[1].contains('B'));
        assert!(t[3].contains('1') && t[3].contains('2'));
        assert!(t[4].starts_with('└'));
    }

    #[test]
    fn wrapping_words_and_long_word() {
        let lines = render_markdown("kata satu dua tiga empat lima enam tujuh", 12);
        for l in text_of(&lines) {
            assert!(l.chars().count() <= 12, "{l}");
        }
        let lines = render_markdown("abcdefghijklmnopqrstuvwxyz", 10);
        assert!(lines.len() >= 3);
        assert!(render_markdown("", 40).is_empty());
        assert!(render_markdown("  \n ", 40).is_empty());
    }
}
