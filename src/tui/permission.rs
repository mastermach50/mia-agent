use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{
        Block, Clear, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    },
};

use super::split_by_width;
use crate::agent_loop::PermissionRequest;

/// Blank separator (1) + keybind lines (2)
const FOOTER_HEIGHT: u16 = 3;

pub enum PopupAction {
    Allow,
    Deny,
    CancelTurn,
    None,
}

pub struct PermissionPopup {
    request: PermissionRequest,
    /// Content wrapped to `wrapped_width`, cached so it isn't rewrapped every frame
    lines: Vec<String>,
    wrapped_width: usize,
    scroll: usize,
    viewport_height: usize,
}

impl PermissionPopup {
    pub fn new(request: PermissionRequest) -> Self {
        Self {
            request,
            lines: Vec::new(),
            wrapped_width: 0,
            scroll: 0,
            viewport_height: 0,
        }
    }

    pub fn respond(self, allow: bool) {
        // The agent may have gone away, which is fine
        let _ = self.request.response.send(allow);
    }

    fn popup_width(term_width: u16) -> u16 {
        let preferred = (u32::from(term_width) * 4 / 5) as u16;
        preferred.max(60).min(term_width)
    }

    /// Call before drawing. Handles wrapping, resizes and scroll clamping.
    pub fn update_layout(&mut self, term_size: (u16, u16)) {
        let (term_width, term_height) = term_size;

        // borders (2) + padding (2) + scrollbar (1)
        let text_width = (Self::popup_width(term_width).saturating_sub(5) as usize).max(1);
        if text_width != self.wrapped_width {
            self.lines = split_by_width(&self.request.content, text_width);
            self.wrapped_width = text_width;
        }

        let height = self.popup_height(term_height);
        self.viewport_height = height.saturating_sub(2 + FOOTER_HEIGHT) as usize;
        self.scroll = self.scroll.min(self.max_scroll());
    }

    fn popup_height(&self, term_height: u16) -> u16 {
        let max = (u32::from(term_height) * 4 / 5) as u16;
        let wanted = self.lines.len().min(u16::MAX as usize) as u16;
        wanted
            .saturating_add(2 + FOOTER_HEIGHT)
            .min(max.max(8))
            .min(term_height)
    }

    fn max_scroll(&self) -> usize {
        self.lines.len().saturating_sub(self.viewport_height)
    }

    pub fn scroll_up(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    pub fn scroll_down(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_add(n).min(self.max_scroll());
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PopupAction {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => PopupAction::CancelTurn,
                _ => PopupAction::None,
            };
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return PopupAction::None;
        }

        let page = self.viewport_height.max(1);
        match key.code {
            KeyCode::Char('y' | 'Y') => return PopupAction::Allow,
            KeyCode::Char('n' | 'N') => return PopupAction::Deny,
            KeyCode::Up | KeyCode::Char('k') => self.scroll_up(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(page),
            KeyCode::PageDown => self.scroll_down(page),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.max_scroll(),
            _ => {}
        }
        PopupAction::None
    }

    pub fn draw(&self, frame: &mut Frame) {
        let screen = frame.area();
        let width = Self::popup_width(screen.width);
        let height = self.popup_height(screen.height);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );

        let block = Block::bordered()
            .title(format!(" {} ", self.request.header).bold())
            .border_style(Style::new().yellow())
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);

        // Wipe whatever is underneath
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);

        let [body, _, footer] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(2),
        ])
        .areas(inner);
        let [text_area, scrollbar_area] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(1)]).areas(body);

        let visible: Vec<Line> = self
            .lines
            .iter()
            .skip(self.scroll)
            .take(text_area.height as usize)
            .map(|l| Line::from(l.as_str()))
            .collect();
        frame.render_widget(Paragraph::new(visible), text_area);

        if self.max_scroll() > 0 {
            let mut state = ScrollbarState::new(self.max_scroll() + 1)
                .position(self.scroll)
                .viewport_content_length(self.viewport_height);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight).track_symbol(Some("│")),
                scrollbar_area,
                &mut state,
            );
        }

        let keybinds = vec![
            Line::from(vec![
                "[y]".green().bold(),
                " Allow  ".into(),
                "[n]".red().bold(),
                " Deny  ".into(),
                "[Ctrl+C]".yellow().bold(),
                " Cancel turn".into(),
            ]),
            Line::from("[↑↓/jk] Scroll  [PgUp/PgDn] Page  [Home/End] Jump".dark_gray()),
        ];
        frame.render_widget(Paragraph::new(keybinds), footer);
    }
}