// Created by Mia (deepseek/deepseek-v4.1-flash-1214) — shell command highlighting
// for `Command` permission prompts in the TUI.
//
// Only command words and shell splitters/operators are styled; arguments, flags,
// strings, variables, keywords and comments are left plain.

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

const COMMAND: Style = Style::new()
    .fg(Color::LightGreen)
    .add_modifier(Modifier::BOLD);
const OPERATOR: Style = Style::new().fg(Color::Magenta);
/// Metadata lines appended by `exec_shell` (`[nix packages: ...]`, `[nix shell: ...]`).
const METADATA: Style = Style::new()
    .fg(Color::DarkGray)
    .add_modifier(Modifier::ITALIC);

const KEYWORDS_CONTINUING: &[&str] = &[
    "if", "then", "elif", "else", "do", "while", "until", "time", "!",
];
const KEYWORDS_ENDING: &[&str] = &["fi", "done", "esac", "for", "case", "select"];

/// Highlight shell commands and splitters in a `Command` permission prompt.
///
/// Each line is tokenized into shell words, strings, operators and comments.
/// Words in command position (line start, or after a command separator such as
/// `;`, `|`, `&&`, or inside `$(...)`) are styled as commands, and the
/// separators/redirection operators themselves are styled as operators.
/// Everything else is left unstyled. Metadata lines appended by `exec_shell`
/// (`[nix packages: ...]`, `[nix shell: ...]`) are rendered dimmed instead of
/// being parsed as shell syntax.
pub fn highlight_shell_commands(content: &str) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = content.lines().map(highlight_shell_line).collect();
    if lines.is_empty() {
        lines.push(Line::from(""));
    }
    lines
}

fn highlight_shell_line(line: &str) -> Line<'static> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("[nix packages:") || trimmed.starts_with("[nix shell:") {
        return Line::from(Span::styled(line.to_string(), METADATA));
    }

    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut expect_command = true;
    let mut in_backtick = false;
    let mut i = 0;

    while i < len {
        let c = chars[i];

        if c.is_whitespace() {
            let start = i;
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
            let text: String = chars[start..i].iter().copied().collect();
            spans.push(Span::raw(text));
            continue;
        }

        // Comments are left plain, but still terminate highlighting for the rest
        // of the line so operators inside them are not styled.
        if c == '#' {
            let text: String = chars[i..].iter().copied().collect();
            spans.push(Span::raw(text));
            break;
        }

        // `$(...)` starts a nested command; the introducer itself is plain.
        if c == '$' && i + 1 < len && chars[i + 1] == '(' {
            spans.push(Span::raw("$(".to_string()));
            i += 2;
            expect_command = true;
            continue;
        }

        // Backticks open/close a command substitution; both ticks are plain.
        if c == '`' {
            spans.push(Span::raw("`".to_string()));
            i += 1;
            if in_backtick {
                in_backtick = false;
                expect_command = false;
            } else {
                in_backtick = true;
                expect_command = true;
            }
            continue;
        }

        if c == '\'' || c == '"' {
            let end = scan_shell_quoted(&chars, i);
            let text: String = chars[i..end].iter().copied().collect();
            let style = if expect_command {
                expect_command = false;
                COMMAND
            } else {
                Style::new()
            };
            spans.push(Span::styled(text, style));
            i = end;
            continue;
        }

        if is_shell_operator_char(c) {
            let next = if i + 1 < len { chars[i + 1] } else { '\0' };
            let (op_len, new_expect) = match (c, next) {
                ('&', '&') | ('|', '|') | (';', ';') => (2, Some(true)),
                ('>', '>') | ('<', '<') | ('&', '>') | ('<', '&') | ('>', '&') => (2, Some(false)),
                ('|', _) | ('&', _) | (';', _) => (1, Some(true)),
                ('>', _) | ('<', _) => (1, Some(false)),
                ('(', _) | (')', _) => (1, None),
                _ => (1, None),
            };
            let op: String = chars[i..(i + op_len).min(len)].iter().copied().collect();
            spans.push(Span::styled(op, OPERATOR));
            if let Some(state) = new_expect {
                expect_command = state;
            }
            i += op_len.min(len - i);
            continue;
        }

        let end = scan_shell_word(&chars, i);
        if end == i {
            // Defensive: consume unknown characters as plain text.
            spans.push(Span::raw(chars[i].to_string()));
            i += 1;
            continue;
        }
        let word: String = chars[i..end].iter().copied().collect();
        let style = classify_shell_word(&word, &mut expect_command);
        spans.push(Span::styled(word, style));
        i = end;
    }

    Line::from(spans)
}

fn is_shell_operator_char(c: char) -> bool {
    matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')')
}

fn is_shell_word_delimiter(c: char) -> bool {
    c.is_whitespace() || is_shell_operator_char(c)
}

fn scan_shell_word(chars: &[char], mut i: usize) -> usize {
    let len = chars.len();
    let mut quote: Option<char> = None;
    while i < len {
        let c = chars[i];
        if let Some(q) = quote {
            if q == '"' && c == '\\' && i + 1 < len {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            i += 1;
        } else if c == '\\' && i + 1 < len {
            i += 2;
        } else if c == '$' && i + 1 < len && chars[i + 1] == '{' {
            i += 2;
            while i < len && chars[i] != '}' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
        } else if c == '$' && i + 1 < len && chars[i + 1] == '(' {
            break;
        } else if is_shell_word_delimiter(c) || c == '`' {
            break;
        } else {
            i += 1;
        }
    }
    i
}

fn scan_shell_quoted(chars: &[char], start: usize) -> usize {
    let quote = chars[start];
    let mut i = start + 1;
    while i < chars.len() {
        let c = chars[i];
        if quote == '"' && c == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if c == quote {
            return i + 1;
        }
        i += 1;
    }
    chars.len()
}

fn is_assignment_word(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_alphabetic() => {
            chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
        }
        _ => false,
    }
}

/// Classify a shell word. Only command words and the `{`/`}` grouping tokens
/// receive a style; keywords still drive command-position tracking so the
/// command after `if`/`then`/`do` etc. is highlighted, but are themselves plain.
fn classify_shell_word(word: &str, expect_command: &mut bool) -> Style {
    if word == "{" {
        *expect_command = true;
        return OPERATOR;
    }
    if word == "}" {
        *expect_command = false;
        return OPERATOR;
    }

    // Assignment prefixes (`FOO=bar cmd`) don't consume the command position.
    if is_assignment_word(word) {
        return Style::new();
    }

    if *expect_command {
        if KEYWORDS_ENDING.contains(&word) {
            *expect_command = false;
            return Style::new();
        }
        if KEYWORDS_CONTINUING.contains(&word) {
            return Style::new();
        }
        *expect_command = false;
        return COMMAND;
    }

    Style::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn highlighted_commands(line: &Line<'_>) -> Vec<String> {
        let command_style = COMMAND;
        line.spans
            .iter()
            .filter(|span| span.style == command_style)
            .map(|span| span.content.to_string())
            .collect()
    }

    fn highlighted_operators(line: &Line<'_>) -> Vec<String> {
        line.spans
            .iter()
            .filter(|span| span.style == OPERATOR)
            .map(|span| span.content.to_string())
            .collect()
    }

    fn styled_spans(line: &Line<'_>) -> Vec<(String, Style)> {
        line.spans
            .iter()
            .filter(|span| span.style != Style::new())
            .map(|span| (span.content.to_string(), span.style))
            .collect()
    }

    #[test]
    fn command_content_highlights_every_command() {
        let lines = highlight_shell_commands(
            "cd /tmp && echo hi | grep h; exit 0\nnix build .#pkg # build it",
        );

        assert_eq!(
            lines.iter().map(line_text).collect::<Vec<_>>(),
            [
                "cd /tmp && echo hi | grep h; exit 0".to_string(),
                "nix build .#pkg # build it".to_string(),
            ]
        );
        assert_eq!(
            highlighted_commands(&lines[0]),
            [
                "cd".to_string(),
                "echo".to_string(),
                "grep".to_string(),
                "exit".to_string(),
            ]
        );
        assert_eq!(
            highlighted_operators(&lines[0]),
            ["&&".to_string(), "|".to_string(), ";".to_string()]
        );
        assert_eq!(highlighted_commands(&lines[1]), ["nix".to_string()]);
        // The trailing comment must stay plain.
        assert_eq!(highlighted_operators(&lines[1]), Vec::<String>::new());
    }

    #[test]
    fn command_content_highlights_keywords_and_substitutions() {
        let lines = highlight_shell_commands("if true; then echo $(date) | tr a b; fi");
        assert_eq!(
            highlighted_commands(&lines[0]),
            [
                "true".to_string(),
                "echo".to_string(),
                "date".to_string(),
                "tr".to_string()
            ]
        );
        assert_eq!(
            highlighted_operators(&lines[0]),
            [
                ";".to_string(),
                ")".to_string(),
                "|".to_string(),
                ";".to_string()
            ]
        );
        // Keywords themselves are plain, not specially styled.
        for span in &lines[0].spans {
            if matches!(span.content.as_ref(), "if" | "then" | "fi") {
                assert_eq!(span.style, Style::new());
            }
        }
    }

    #[test]
    fn only_commands_and_operators_are_styled() {
        let lines = highlight_shell_commands(
            "FOO=1 nix flake check --extra-experimental-features 'nix-command flakes' && cat > out.txt | tee -a log # done",
        );

        assert_eq!(
            highlighted_commands(&lines[0]),
            ["nix".to_string(), "cat".to_string(), "tee".to_string()]
        );
        assert_eq!(
            highlighted_operators(&lines[0]),
            ["&&".to_string(), ">".to_string(), "|".to_string()]
        );

        // Every styled span must be either a command or an operator-style splitter.
        for (text, style) in styled_spans(&lines[0]) {
            assert!(
                style == COMMAND || style == OPERATOR,
                "unexpected style for span `{text}`: {style:?}"
            );
        }
    }

    #[test]
    fn command_content_leaves_metadata_lines_dimmed() {
        let lines = highlight_shell_commands("echo hi\n[nix packages: jq]\n[nix shell: ./dev]");
        assert!(highlighted_commands(&lines[1]).is_empty());
        assert!(highlighted_commands(&lines[2]).is_empty());
        assert_eq!(lines[1].spans[0].style, METADATA);
    }
}
