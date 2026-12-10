use ratatui::Frame;

pub fn draw_splash_screen(frame: &mut Frame) {
    use ratatui::{
        layout::{Constraint, Flex, Layout},
        style::{Color, Style},
        text::Text,
        widgets::Paragraph,
    };

    const LOGO: [&str; 5] = [
        "██┐     ██┐ ██┐   ██┐  ",
        "████┐ ████│ ██│ ██┌─██┐",
        "██┌─██┌─██│ ██│ ██████│",
        "██│ └─┘ ██│ ██│ ██┌─██│",
        "└─┘     └─┘ └─┘ └─┘ └─┘",
    ];

    const PINK: Color = Color::Rgb(245, 194, 231);

    let width = LOGO[0].chars().count() as u16;

    let [row] = Layout::vertical([Constraint::Length(LOGO.len() as u16)])
        .flex(Flex::Center)
        .areas(frame.area());
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(row);

    let logo = Paragraph::new(Text::from_iter(LOGO)).style(Style::new().fg(PINK));
    frame.render_widget(logo, area);
}
