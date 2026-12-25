use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout},
    style::Stylize,
    text::{Line, Span, Text},
    widgets::Paragraph,
};

use crate::tui::colors::{ACCENT0, ACCENT1};

pub fn draw_splash_screen(frame: &mut Frame) {
    let logo = format!(
        "██┐     ██┐ ██┐   ██┐
████┐ ████│ ██│ ██┌─██┐
██┌─██┌─██│ ██│ ██████│
██│ └─┘ ██│ ██│ ██┌─██│
└─┘     └─┘ └─┘ └─┘ └─┘"
    );

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut max_width: u16 = 0;

    for line in logo.lines() {
        let mut colored_line = Line::default();
        let line_width = line.chars().count() as u16;
        if line_width > max_width {
            max_width = line_width;
        }

        for ch in line.chars() {
            let colored_char: Span<'static> = if ['█', '▄', '▀'].contains(&ch) {
                ch.to_string().fg(ACCENT0)
            } else if ['─', '│', '┘', '└', '┌', '┐', '╷', '╶'].contains(&ch) {
                ch.to_string().fg(ACCENT1)
            } else {
                ch.to_string().into()
            };
            colored_line.push_span(colored_char);
        }
        lines.push(colored_line);
    }

    let height = lines.len() as u16;

    let [row] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(frame.area());
    let [area] = Layout::horizontal([Constraint::Length(max_width)])
        .flex(Flex::Center)
        .areas(row);

    let paragraph = Paragraph::new(Text::from(lines));
    frame.render_widget(paragraph, area);
}
