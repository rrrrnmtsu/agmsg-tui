//! Message body → styled `Line`s for the room pane.
//!
//! Why not a hand-rolled regex highlighter for fenced code: syntect gives us
//! real tokenizers for the languages agents actually paste (rust/python/ts/json/
//! yaml/bash), and `default-syntaxes` + `default-themes` keeps the binary small
//! (no bundled Sublime package downloads at build time).
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style as SynStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

const THEME_NAME: &str = "base16-ocean.dark";

fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        let themes = ThemeSet::load_defaults();
        themes
            .themes
            .get(THEME_NAME)
            .cloned()
            .unwrap_or_else(|| themes.themes.values().next().cloned().expect("theme"))
    })
}

fn syntax_for_token(token: &str) -> &'static SyntaxReference {
    let set = syntax_set();
    let normalized = normalize_lang(token);
    set.find_syntax_by_token(&normalized)
        .unwrap_or_else(|| set.find_syntax_plain_text())
}

/// syntect ships canonical tokens ("rust", "python", "yaml", "json", "bash");
/// this maps the aliases agents commonly type after ``` to those tokens.
/// Why owned String not `&'static str` via `Box::leak`: this runs once per
/// fenced block, not per frame, so the tiny allocation beats leaking memory
/// for every distinct unrecognized language tag a message ever used.
fn normalize_lang(token: &str) -> String {
    match token.trim().to_ascii_lowercase().as_str() {
        "rs" => "rust".to_owned(),
        "py" => "python".to_owned(),
        "ts" | "tsx" | "typescript" => "ts".to_owned(),
        "js" | "jsx" | "javascript" => "js".to_owned(),
        "sh" | "shell" | "zsh" => "bash".to_owned(),
        "yml" => "yaml".to_owned(),
        "" => "txt".to_owned(),
        other => other.to_owned(),
    }
}

fn syn_to_ratatui_color(color: syntect::highlighting::Color) -> Color {
    Color::Rgb(color.r, color.g, color.b)
}

/// Highlights one fenced code block's contents (no ``` fences) with syntect,
/// returning one ratatui `Line` per source line.
fn highlight_code_block(lang: &str, code: &str) -> Vec<Line<'static>> {
    let syntax = syntax_for_token(lang);
    let mut highlighter = HighlightLines::new(syntax, theme());
    let set = syntax_set();
    let mut lines = Vec::new();
    for line in LinesWithEndings::from(code) {
        let ranges: Vec<(SynStyle, &str)> = match highlighter.highlight_line(line, set) {
            Ok(ranges) => ranges,
            Err(_) => vec![(SynStyle::default(), line)],
        };
        let spans: Vec<Span<'static>> = ranges
            .into_iter()
            .map(|(style, text)| {
                let text = text.trim_end_matches(['\n', '\r']).to_owned();
                Span::styled(text, Style::default().fg(syn_to_ratatui_color(style.foreground)))
            })
            .collect();
        lines.push(Line::from(spans));
    }
    if lines.is_empty() {
        lines.push(Line::from(""));
    }
    lines
}

/// Parses a message body into ratatui `Line`s: fenced code blocks get full
/// syntect highlighting, everything else is scanned for inline `` `code` ``,
/// URLs and `@mentions` inline styling.
pub fn highlight_body(body: &str) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        match rest.find("```") {
            None => {
                out.extend(highlight_plain_lines(rest));
                break;
            }
            Some(open) => {
                let before = &rest[..open];
                out.extend(highlight_plain_lines(before));
                let after_open = &rest[open + 3..];
                let Some(newline) = after_open.find('\n') else {
                    // Unterminated fence marker on the same line: treat rest as plain text.
                    out.extend(highlight_plain_lines(&rest[open..]));
                    break;
                };
                let lang = after_open[..newline].trim().to_owned();
                let after_lang = &after_open[newline + 1..];
                match after_lang.find("```") {
                    Some(close) => {
                        let code = &after_lang[..close];
                        out.extend(highlight_code_block(&lang, code));
                        rest = &after_lang[close + 3..];
                        // Skip a trailing newline right after the closing fence so the next
                        // plain-text segment doesn't start with a blank line.
                        rest = rest.strip_prefix('\n').unwrap_or(rest);
                    }
                    None => {
                        // Unterminated fence: highlight what remains as the code language anyway.
                        out.extend(highlight_code_block(&lang, after_lang));
                        break;
                    }
                }
            }
        }
    }
    if out.is_empty() {
        out.push(Line::from(""));
    }
    out
}

fn highlight_plain_lines(text: &str) -> Vec<Line<'static>> {
    text.split('\n').map(highlight_plain_line).collect()
}

/// Splits one plain-text line into spans, styling `` `inline code` ``, bare
/// URLs, and `@mentions`. Not a full markdown parser — just the three shapes
/// agmsg bodies actually contain (memory: agmsg-conventions body regularity).
fn highlight_plain_line(line: &str) -> Line<'static> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;

    let flush_plain = |buf: &mut String, spans: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            spans.push(Span::raw(std::mem::take(buf)));
        }
    };

    while i < chars.len() {
        if chars[i] == '`'
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == '`')
        {
            flush_plain(&mut buf, &mut spans);
            let code: String = chars[i + 1..i + 1 + end].iter().collect();
            spans.push(Span::styled(
                code,
                Style::default().fg(Color::DarkGray).add_modifier(Modifier::DIM),
            ));
            i += end + 2;
            continue;
        }
        if chars[i] == '@' && (i == 0 || chars[i - 1].is_whitespace()) {
            let start = i;
            let mut end = i + 1;
            while end < chars.len()
                && (chars[end].is_alphanumeric() || chars[end] == '-' || chars[end] == '_')
            {
                end += 1;
            }
            if end > start + 1 {
                flush_plain(&mut buf, &mut spans);
                let mention: String = chars[start..end].iter().collect();
                spans.push(Span::styled(
                    mention,
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ));
                i = end;
                continue;
            }
        }
        if (line[byte_index(&chars, i)..].starts_with("http://")
            || line[byte_index(&chars, i)..].starts_with("https://"))
            && (i == 0 || chars[i - 1].is_whitespace())
        {
            let start = i;
            let mut end = i;
            while end < chars.len() && !chars[end].is_whitespace() {
                end += 1;
            }
            flush_plain(&mut buf, &mut spans);
            let url: String = chars[start..end].iter().collect();
            spans.push(Span::styled(
                url,
                Style::default()
                    .fg(Color::Blue)
                    .add_modifier(Modifier::UNDERLINED),
            ));
            i = end;
            continue;
        }
        buf.push(chars[i]);
        i += 1;
    }
    flush_plain(&mut buf, &mut spans);
    if spans.is_empty() {
        spans.push(Span::raw(String::new()));
    }
    Line::from(spans)
}

fn byte_index(chars: &[char], char_index: usize) -> usize {
    chars[..char_index].iter().map(|c| c.len_utf8()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_fence_highlights_with_multiple_styled_tokens() {
        let body = "before\n```rust\nfn main() {\n    let x = 1;\n}\n```\nafter";
        let lines = highlight_body(body);
        // "fn", "main", "let" should each land as their own styled span with
        // syntect's theme colors, not one flat raw span for the whole line.
        let fn_line = lines
            .iter()
            .find(|line| line.spans.iter().any(|s| s.content.contains("fn")))
            .expect("highlighted fn line present");
        assert!(
            fn_line.spans.len() > 1,
            "expected tokenized spans, got {:?}",
            fn_line.spans
        );
    }

    #[test]
    fn inline_code_url_and_mention_are_styled_separately() {
        let line = highlight_plain_line("see `foo.rs` at https://example.com cc @claude-main");
        let contents: Vec<&str> = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(contents.contains(&"foo.rs"));
        assert!(contents.contains(&"https://example.com"));
        assert!(contents.contains(&"@claude-main"));
    }

    #[test]
    fn plain_body_without_fences_is_unchanged_text() {
        let lines = highlight_body("just a normal message\nsecond line");
        assert_eq!(lines.len(), 2);
    }
}
