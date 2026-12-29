use std::{
    borrow::Cow,
    io::Cursor,
    time::{Duration, Instant},
};

use ansi_to_tui::IntoText;
use anyhow::{Context, Result, bail};
use arboard::Clipboard;
use chrono::Local;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseEventKind,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::supports_keyboard_enhancement,
};
use image::{ImageBuffer, ImageFormat, Rgba};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Style, Stylize},
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
        Widget, Wrap,
    },
};
use ratatui_textarea::{TextArea, WrapMode};
use rust_decimal::Decimal;
use termimad::MadSkin;
use textwrap::WordSplitter;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::{
    agent_loop::{AgentEvent, AgentHandle, PermissionRequest},
    agent_tools::{PermissionClass, PermissionPromptContentType, ToolRegistry},
    config::AppConfig,
    providers::{Message, MessageImage, MessageTime, Model, ProviderRegistry, Role, Status},
    sessions::Session,
    system_prompt::tui_system_prompt,
    tui::{
        colors::{BLUE, GREEN, HARNESS, MIA, PURPLE, RED, USER, YELLOW},
        logo::get_logo,
        splash_screen::draw_splash_screen,
        statusbar::{SPINNER_FRAMES, create_bottom_statusbar, create_top_statusbar},
    },
};

mod colors;
mod commands;
mod logo;
mod shell_highlight;
pub(crate) mod splash_screen;
mod statusbar;
mod tui_history;

const PLACEHOLDER: &str = "Type something...";
const PLACEHOLDER_BUSY: &str = "Executing... Enter queues prompt, Ctrl+C cancels";

pub enum StartType {
    New,
    Last,
    Resume(String),
}

pub async fn run(start_type: StartType, no_tools: bool, no_system_prompt: bool) -> Result<()> {
    let mut state = AppState::new()?;
    state.no_tools = no_tools;
    state.no_system_prompt = no_system_prompt;

    let mut terminal = ratatui::init();
    execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture)
        .context("Failed to enable bracketed paste")?;

    terminal.draw(draw_splash_screen)?;

    if supports_keyboard_enhancement()? {
        execute!(
            std::io::stdout(),
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
            ),
        )
        .context("Failed to push keyboard enhancement flags")?;
    }

    // Model details were resolved and cached by `AppConfig::validate_config`
    state.model = ProviderRegistry::current_model()
        .context("Model details not resolved; validate config first")?;

    match start_type {
        StartType::New => {
            state.reset_tui()?;
            state.send_harness_message("New session created")?;
        }
        StartType::Last => {
            match Session::load_last_session("user", "tui", "tui") {
                Ok(session) => {
                    state.session = session;
                    state.re_render_messages()?;
                    if let Some(title) = &state.session.title {
                        execute!(std::io::stdout(), crossterm::terminal::SetTitle(&title))?;
                    }
                    state.send_harness_message("Loaded last session")?;
                }
                Err(_) => {
                    state.reset_tui()?;
                    state.send_harness_message("No previous session found")?;
                    state.send_harness_message("New session created")?;
                }
            };
        }
        StartType::Resume(id) => {
            let id = Session::resolve_id(&id)?;
            match Session::load(&id) {
                Ok(session) => {
                    state.session = session;
                    state.re_render_messages()?;
                    if let Some(title) = &state.session.title {
                        execute!(std::io::stdout(), crossterm::terminal::SetTitle(&title))?;
                    }
                    state.send_harness_message(&format!("Loaded session: {}", id))?;
                }
                Err(e) => bail!(e),
            }
        }
    }

    while !state.exit {
        state.handle_agent_events()?;
        state.handle_input_events().await?;

        if state.redraw {
            terminal.clear()?;
            state.redraw = false;
        }

        state.recalc();
        terminal.draw(|f| state.draw_frame(f))?;
    }

    state.session.save()?;
    execute!(
        std::io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture
    )
    .context("Failed to disable bracketed paste")?;
    if supports_keyboard_enhancement()? {
        execute!(std::io::stdout(), PopKeyboardEnhancementFlags)
            .context("Failed to pop keyboard enhancement flags")?;
    }
    ratatui::restore();

    Ok(())
}

enum PastedItem {
    Text(String),
    Image(MessageImage),
}

struct AppState {
    exit: bool,
    redraw: bool,

    no_tools: bool,
    no_system_prompt: bool,

    /// (width, height)
    term_size: (u16, u16),

    plan_mode: bool,
    session: Session,
    model: Model,
    agent_handle: AgentHandle,
    agent_event_rx: UnboundedReceiver<AgentEvent>,
    bg_event_tx: UnboundedSender<AgentEvent>,
    bg_event_rx: UnboundedReceiver<AgentEvent>,

    rendered_messages: Vec<Vec<Line<'static>>>,
    partial_message: Option<Message>,
    rendered_partial_message: Option<Vec<Line<'static>>>,
    partial_tool_output: Option<Message>,
    rendered_partial_tool_output: Option<Vec<Line<'static>>>,
    permission_request: Option<PermissionRequest>,
    rendered_permission_prompt: Option<Vec<Line<'static>>>,
    scroll_offset: usize,
    auto_scroll: bool,

    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    total_cost: Decimal,

    agent_turn_start_time: Option<Instant>,

    status: Status,
    spinner_idx: usize,
    pastebar: Vec<PastedItem>,
    input: TextArea<'static>,
    tui_history: tui_history::TuiHistory,

    yolo: bool,
}

impl AppState {
    fn new() -> Result<Self> {
        let (agent_handle, agent_event_rx) = AgentHandle::new();
        let (bg_event_tx, bg_event_rx) = mpsc::unbounded_channel();
        let term_size = crossterm::terminal::size().expect("Failed to get terminal size");

        let mut input = TextArea::default();
        input.set_wrap_mode(WrapMode::WordOrGlyph);
        input.set_placeholder_text(PLACEHOLDER);

        let history = tui_history::TuiHistory::load()?;

        Ok(Self {
            exit: false,
            redraw: false,
            no_tools: false,
            no_system_prompt: false,
            term_size,
            plan_mode: false,
            session: Session::default(),
            model: Model::default(),
            agent_handle,
            agent_event_rx,
            bg_event_tx,
            bg_event_rx,
            rendered_messages: Vec::new(),
            partial_message: None,
            rendered_partial_message: None,
            partial_tool_output: None,
            rendered_partial_tool_output: None,
            permission_request: None,
            rendered_permission_prompt: None,
            scroll_offset: 0,
            auto_scroll: true,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            total_cost: Decimal::ZERO,
            agent_turn_start_time: None,
            status: Status::Empty,
            spinner_idx: 0,
            pastebar: Vec::new(),
            input,
            tui_history: history,
            yolo: false,
        })
    }

    fn draw_frame(&self, frame: &mut Frame) {
        let area = frame.area();

        let chunks = Layout::default()
            .constraints([
                Constraint::Min(3),                                // Chat
                Constraint::Length(1),                             // Statusbar Top
                Constraint::Length(self.pastebar_height() as u16), // Pastebar
                Constraint::Length(self.input_height() as u16),    // Input
                Constraint::Length(1),                             // Statusbar Bottom
            ])
            .split(area);

        let chat_chunk = chunks[0];
        let chat_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(chat_chunk);
        let chat_area = chat_chunks[0];
        let scrollbar_area = chat_chunks[1];

        let top_statusbar_area = chunks[1];
        let pasted_area = chunks[2];
        let input_area = chunks[3];
        let bottom_statusbar_area = chunks[4];

        // Chat
        let visible: Vec<Line> = self
            .rendered_messages
            .iter()
            .flatten()
            .chain(self.rendered_partial_message.iter().flatten())
            .chain(self.rendered_partial_tool_output.iter().flatten())
            .chain(self.rendered_permission_prompt.iter().flatten())
            .skip(self.scroll_offset)
            .take(chat_area.height as usize)
            .cloned()
            .collect();
        frame.render_widget(Paragraph::new(visible), chat_area);

        // Scrollbar
        let mut scrollbar_state = ScrollbarState::new(self.max_scroll() + 1)
            .position(self.scroll_offset)
            .viewport_content_length(chat_area.height as usize);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight).track_symbol(Some("│")),
            scrollbar_area,
            &mut scrollbar_state,
        );

        // Top Statusbar
        let statusbar = create_top_statusbar(self);
        frame.render_widget(statusbar, top_statusbar_area);

        // Pastebar
        let paste_line = self
            .pastebar
            .iter()
            .map(|i| match i {
                PastedItem::Text(text) => format!("[󰊄 {} lines] ", text.lines().count()).fg(PURPLE),
                PastedItem::Image(image) => {
                    let approx_bytes = (image.data_base64.len() as u64) * 3 / 4;
                    format!(
                        "[  {}, {:.1} KB] ",
                        image.mime,
                        approx_bytes as f64 / 1024.0
                    )
                    .fg(PURPLE)
                }
            })
            .collect::<Line<'static>>();
        frame.render_widget(paste_line, pasted_area);

        // Input Area
        if self.permission_request.is_none() {
            frame.render_widget(&self.input, input_area);
        } else {
            let keys = Line::from(vec![
                "[y Approve]".bg(GREEN).black(),
                " ".into(),
                "[n Reject]".bg(RED).black(),
                " ".into(),
                "[Ctrl-c Cancel]".fg(YELLOW),
            ]);
            frame.render_widget(keys, input_area);
        }

        // Bottom Statusbar
        let statusbar = create_bottom_statusbar(self);
        frame.render_widget(statusbar, bottom_statusbar_area);
    }

    fn recalc(&mut self) {
        self.spinner_idx = (self.spinner_idx + 1) % SPINNER_FRAMES.len();
        self.recalculate_scroll_offset();

        // Update time range on partial message since if no chunks are received
        // for a long time then the time range on the message becomes outdated
        if let Some(partial_message) = &mut self.partial_message
            && let Some(time) = &partial_message.time
            && let MessageTime::Range(start, _) = time
        {
            partial_message.time = Some(MessageTime::Range(*start, Local::now()));
        }

        if let Some(partial_message) = &self.partial_message
            && let rendered = self.render_message(partial_message)
        {
            self.rendered_partial_message = Some(rendered)
        }
    }

    fn input_height(&self) -> usize {
        let width = (self.term_size.0 as usize).max(1);
        let opts = textwrap::Options::new(width)
            .word_splitter(WordSplitter::NoHyphenation)
            .break_words(true);

        let lines: usize = self
            .input
            .lines()
            .iter()
            .map(|l| textwrap::wrap(l, &opts).len().max(1))
            .sum();

        let cap = (self.term_size.1 as usize / 3).max(1);
        lines.clamp(1, cap)
    }

    fn pastebar_height(&self) -> usize {
        if self.pastebar.is_empty() { 0 } else { 1 }
    }

    async fn submit(&mut self) -> Result<()> {
        if self.input.is_empty() && self.pastebar.is_empty() {
            self.tui_history.reset_navigation();
            return Ok(());
        }

        let content = self.input.lines().join("\n");

        if let Some(command) = commands::is_command(&self.input) {
            self.tui_history.add(&content)?;
            commands::execute_command(self, command).await?;
            self.input.clear();
            self.input.set_style(Style::default());
            return Ok(());
        }

        // Record the prompt in the TUI history and clear the input
        self.tui_history.add(&content)?;
        self.input.clear();
        self.input.set_style(Style::default());

        let mut message = Message::new_user_message(content);
        for item in self.pastebar.drain(..).collect::<Vec<_>>() {
            match item {
                PastedItem::Text(text) => {
                    let content = message.content.get_or_insert(String::new());
                    content.push_str("\n");
                    content.push_str(&text);
                }
                PastedItem::Image(image) => {
                    message.images.push(image);
                }
            }
        }

        // If a turn is running, queue the prompt so the agent loop injects
        // it into the running turn instead of starting a new one
        if self.agent_turn_start_time.is_some() {
            self.agent_handle.queue_message(message);
            self.auto_scroll = true;
            let count = self.agent_handle.queued_prompt_count();
            self.send_harness_message(&format!(
                "Prompt queued ({count} queued, will be injected into the current turn)"
            ))?;
            return Ok(());
        }

        self.start_turn(message)
    }

    /// Start a new turn with the given prompt content.
    fn start_turn(&mut self, message: Message) -> Result<()> {
        // Cancel the current turn and detach from it
        self.cancel_turn()?;
        let (agent_handle, agent_event_rx) = AgentHandle::new();
        self.agent_handle = agent_handle;
        self.agent_event_rx = agent_event_rx;

        // Add the message to history and also render it
        self.rendered_messages.push(self.render_message(&message));
        self.session.history.add_message(message);
        self.session.save()?;

        // Generate title
        if self.session.title.is_none() {
            self.session
                .spawn_title_generation(self.bg_event_tx.clone());
        }

        // Snap to the end of the chat
        self.auto_scroll = true;

        // Call the agent
        self.agent_turn_start_time = Some(Instant::now());
        let history = self.session.history.clone();
        let session_id = self.session.get_extended_session_id();
        let stream = AppConfig::config().tui.streaming;
        let tools: &'static [PermissionClass] = if self.no_tools {
            &[]
        } else {
            if self.plan_mode {
                // Plan mode only allows read-only tools in the schema
                &[PermissionClass::ReadOnly]
            } else {
                PermissionClass::ALL
            }
        };
        let handle = self.agent_handle.clone();
        let tx = handle.tx.clone();
        tokio::spawn(async move {
            if let Err(e) =
                crate::agent_loop::run_agent(history, &session_id, stream, tools, handle).await
            {
                let _ = tx.send(AgentEvent::HarnessMessage(format!("Agent error: {e:#}")));
                let _ = tx.send(AgentEvent::AssistantStatusUpdate(Status::Empty));
            }
        });

        Ok(())
    }

    fn history_prev(&mut self) {
        let current_input = self.input.lines().join("\n");
        if let Some(entry) = self.tui_history.prev(&current_input) {
            self.set_input(&entry);
        }
    }

    fn history_next(&mut self) {
        if let Some(entry) = self.tui_history.next() {
            self.set_input(&entry);
        }
    }

    fn set_input(&mut self, content: &str) {
        self.input.clear();
        self.input.insert_str(content);
        self.update_input_style();
    }

    fn update_input_style(&mut self) {
        if commands::is_command(&self.input).is_some() {
            self.input.set_style(Style::new().green());
        } else {
            self.input.set_style(Style::default());
        }
    }

    fn send_harness_message(&mut self, content: &str) -> Result<()> {
        let msg = Message::new_harness_message(content);
        // Harness messages sent by the tui do not need to be added
        // to the message history

        let rendered = self.render_message(&msg);
        self.rendered_messages.push(rendered);

        Ok(())
    }

    fn render_permission_prompt(&self) -> Vec<Line<'static>> {
        let mut output: Vec<Line<'static>> = Vec::new();

        let width = self.chat_width();
        if let Some(permission_request) = &self.permission_request {
            let prompt = &permission_request.permission_prompt;
            let title = format!(" {} ", prompt.header).reset().bold();
            let content: Text<'static> = match prompt.content_type {
                PermissionPromptContentType::Command => {
                    Text::from(shell_highlight::highlight_shell_commands(&prompt.content))
                }
                PermissionPromptContentType::Code | PermissionPromptContentType::Text => {
                    Text::from(prompt.content.clone())
                }
            };
            let paragraph = Paragraph::new(content).wrap(Wrap { trim: false }).block(
                Block::bordered()
                    .border_type(BorderType::Double)
                    .title_top(title.clone())
                    .title_bottom(title)
                    .border_style(Style::new().yellow())
                    .padding(Padding::horizontal(1)),
            );
            let height = paragraph.line_count(width as u16);
            let area = Rect::new(0, 0, width as u16, height as u16);
            let mut buf = Buffer::empty(area);
            paragraph.render(area, &mut buf);

            output = buf
                .content
                .chunks(width as usize)
                .map(|row| {
                    row.iter()
                        .map(|c| Span::styled(c.symbol().to_owned(), c.style()))
                        .collect::<Vec<_>>()
                        .into()
                })
                .collect();
        }

        output
    }

    fn render_message(&self, msg: &Message) -> Vec<Line<'static>> {
        let mut header_lines: Vec<Line<'static>> = Vec::new();
        let mut content_lines: Vec<Line<'static>> = Vec::new();
        let mut footer_lines: Vec<Line<'static>> = Vec::new();

        let username = match msg.role {
            Role::Assistant => "Mia".fg(MIA),
            Role::Harness => "Harness".fg(HARNESS),
            Role::User => AppConfig::config().tui.username.fg(USER),
            Role::ImageAttachment => {
                let mut lines = Vec::new();
                if let Some(content) = &msg.content
                    && !content.is_empty()
                {
                    lines.push(Line::from(content.clone()).dark_gray());
                }
                for image in &msg.images {
                    let approx_bytes = (image.data_base64.len() as u64) * 3 / 4;
                    lines.push(
                        Line::from(format!(
                            "󰋩 [image: {}, {:.1} KB]",
                            image.mime,
                            approx_bytes as f64 / 1024.0
                        ))
                        .fg(BLUE),
                    );
                }
                return lines;
            }
            Role::ToolOutput => {
                if !AppConfig::config().tui.show_tool_output {
                    return Vec::new();
                }
                return split_by_width(&msg.content.clone().unwrap_or_default(), self.chat_width())
                    .into_iter()
                    .map(Line::from)
                    .collect();
            }
            Role::System | Role::Tool => {
                return Vec::new();
            }
            Role::Marker => {
                if let Some(content) = &msg.content
                    && content == "EOT"
                    && let Some(secs) = msg.duration_secs()
                {
                    let time = humantime::format_duration(Duration::from_secs(secs)).to_string();
                    let bar_width = self.chat_width() - time.len() - 1;
                    let bar = "─".repeat(bar_width);
                    return vec![Line::from(format!("{} {}", bar, time).dark_gray())];
                } else {
                    return Vec::new();
                }
            }
        };

        // For short messages
        // if msg.reasoning.is_none()
        //     && let Some(content) = &msg.content
        //     && content.len() < self.chat_width().saturating_sub(username.content.len() + 3)
        // {
        //     return vec![Line::from(vec![
        //         username.into(),
        //         " ⯈ ".into(),
        //         content.clone().into(),
        //     ])];
        // }

        header_lines.push(vec![username, " ▼".into()].into());
        for image in &msg.images {
            let approx_bytes = (image.data_base64.len() as u64) * 3 / 4;
            header_lines.push(
                Line::from(format!(
                    "󰋩 [image: {}, {:.1} KB]",
                    image.mime,
                    approx_bytes as f64 / 1024.0
                ))
                .fg(BLUE),
            )
        }

        if let Some(reasoning) = msg.reasoning.clone()
            && !reasoning.is_empty()
        {
            if AppConfig::config().tui.show_reasoning {
                let chunks = split_by_width(&reasoning, self.chat_width().saturating_sub(2));

                for chunk in chunks {
                    content_lines.push(Line::from(vec!["┃ ".fg(MIA), chunk.dark_gray().italic()]));
                }
            } else {
                header_lines[0].push_span(" Thinking...".dark_gray().italic());
            }
        }

        if let Some(content) = msg.content.clone()
            && !content.is_empty()
        {
            if AppConfig::config().tui.render_markdown {
                let ansi = MadSkin::default()
                    .text(&content, Some(self.chat_width()))
                    .to_string();

                content_lines.extend(
                    ansi.into_text()
                        .expect("Failed to convert ansi to text")
                        .lines,
                );
            } else {
                let chunks = split_by_width(&content, self.chat_width());
                content_lines.extend(chunks.into_iter().map(Line::from));
            }
        }

        if let Some(tool_calls) = msg.tool_calls.clone() {
            for tool_call in tool_calls {
                let name = tool_call.function.name;
                let args = tool_call.function.arguments;
                let icon = ToolRegistry::tool_icon(&name);
                let short = ToolRegistry::tool_short(&name, &args);
                content_lines.push(Line::from(format!("[ {icon} {name}: {short} ]")).fg(BLUE));
            }
        }

        if let Some(secs) = msg.duration_secs() {
            let mut footer: Vec<Span> = vec!["└ ".into()];

            let time = humantime::format_duration(Duration::from_secs(secs)).to_string();
            footer.push(format!("{time} ").into());

            if msg.role == Role::Assistant
                && let Some(usage) = msg.usage.clone()
            {
                let tps = (usage.completion_tokens as f64) / (secs as f64);
                footer.push(format!("{tps:.2}tps ").into());
            }

            if let Some(cost) = msg.cost {
                footer.push(format!("${}", cost.normalize()).into());
            }

            footer_lines.push(Line::from(footer).dark_gray());
        }

        let mut output = vec![];
        output.extend(header_lines);
        output.extend(content_lines);
        output.extend(footer_lines);
        output
    }

    fn re_render_messages(&mut self) -> Result<()> {
        self.rendered_messages.clear();
        self.prompt_tokens = 0;
        self.completion_tokens = 0;
        self.total_tokens = 0;
        self.total_cost = Decimal::ZERO;

        self.rendered_messages.push(get_logo(self));
        for message in &self.session.history.messages {
            self.rendered_messages.push(self.render_message(message));

            if let Some(usage) = &message.usage {
                self.prompt_tokens = usage.prompt_tokens;
                self.completion_tokens += usage.completion_tokens;
                self.total_tokens = usage.total_tokens;
            }

            if let Some(cost) = &message.cost {
                self.total_cost += cost;
            }
        }

        Ok(())
    }

    fn content_height(&self) -> usize {
        self.rendered_messages.iter().map(Vec::len).sum::<usize>()
            + self.rendered_partial_message.as_ref().map_or(0, Vec::len)
            + self
                .rendered_partial_tool_output
                .as_ref()
                .map_or(0, Vec::len)
            + self.rendered_permission_prompt.as_ref().map_or(0, Vec::len)
    }

    fn viewport_height(&self) -> usize {
        // statusbar top (1) + pastebar + input + statusbar bottom (1)
        (self.term_size.1 as usize).saturating_sub(self.input_height() + self.pastebar_height() + 2)
    }

    fn max_scroll(&self) -> usize {
        self.content_height().saturating_sub(self.viewport_height())
    }

    fn chat_width(&self) -> usize {
        (self.term_size.0 as usize).saturating_sub(1).max(1)
    }

    fn reset_temporary_buffers(&mut self) {
        self.partial_message = None;
        self.rendered_partial_message = None;
        self.partial_tool_output = None;
        self.rendered_partial_tool_output = None;
        self.permission_request = None;
        self.rendered_permission_prompt = None;
        self.agent_turn_start_time = None;
    }

    /// Resets the TUI back to a clean slate with a fresh session.
    ///
    /// Cancels any in-flight turn, detaches from the old agent, creates a
    /// new session with a fresh system prompt, and resets all render, usage,
    /// scroll and input state.
    fn reset_tui(&mut self) -> Result<()> {
        // Cancel any in-flight turn and persist the outgoing session
        self.agent_handle.cancel.cancel();
        if !self.session.id.is_empty() {
            self.session.save()?;
        }

        // Detach from the old agent; replacing the receiver drops any
        // buffered events from the previous turn
        let (agent_handle, agent_event_rx) = AgentHandle::new();
        self.agent_handle = agent_handle;
        self.agent_event_rx = agent_event_rx;

        // Start a new session with a fresh system prompt
        self.session = Session::new("user", "tui", "tui");
        self.session
            .history
            .set_system_prompt(tui_system_prompt(None, self.no_system_prompt)?);

        // Reset transcript and in-progress render state
        self.rendered_messages.clear();
        self.rendered_messages.push(get_logo(self));
        self.reset_temporary_buffers();

        // Reset usage counters and scroll position
        self.prompt_tokens = 0;
        self.completion_tokens = 0;
        self.total_tokens = 0;
        self.total_cost = Decimal::ZERO;
        self.scroll_offset = 0;
        self.auto_scroll = true;

        // Reset status, spinner and input
        self.status = Status::Empty;
        self.spinner_idx = 0;
        self.pastebar.clear();
        self.input.clear();
        self.input.set_style(Style::default());
        self.input.set_placeholder_text(PLACEHOLDER);
        self.tui_history.reset_navigation();

        Ok(())
    }

    fn cancel_turn(&mut self) -> Result<()> {
        self.agent_handle.cancel.cancel();
        // Drop anything that was queued for the cancelled turn
        self.agent_handle.clear_queued_prompts();
        self.reset_temporary_buffers();
        self.input.set_placeholder_text(PLACEHOLDER);
        self.redraw = true;
        self.status.clear();
        self.session.save()
    }

    fn handle_clipboard_paste(&mut self) -> Result<()> {
        let mut clipboard = Clipboard::new()?;
        if let Ok(image) = clipboard.get_image() {
            let img = ImageBuffer::<Rgba<u8>, _>::from_raw(
                image.width as u32,
                image.height as u32,
                image.bytes,
            )
            .context("Failed to create imagebuffer")?;

            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, ImageFormat::Png)?;
            let bytes = out.into_inner();
            self.pastebar
                .push(PastedItem::Image(MessageImage::from_bytes(
                    "image/png",
                    &bytes,
                )));
        }

        if let Ok(text) = clipboard.get_text() {
            if text.len() < 1000 {
                self.input.insert_str(text);
            } else {
                self.pastebar.push(PastedItem::Text(text));
            }
        }

        Ok(())
    }

    fn respond_permission(&mut self, approved: bool) {
        if let Some(request) = self.permission_request.take() {
            // The agent may already be gone, so don't unwrap
            let _ = request.response.send(approved);

            if approved {
                self.status = Status::CallingTools;
            } else {
                self.status = Status::PermissionDenied;
            }
        }
        self.rendered_permission_prompt = None;
        self.permission_request = None;
        self.redraw = true;
    }

    fn recalculate_scroll_offset(&mut self) {
        let max_scroll = self.max_scroll();

        if self.auto_scroll {
            self.scroll_offset = max_scroll;
        }

        if self.scroll_offset >= max_scroll {
            self.scroll_offset = max_scroll;
            self.auto_scroll = true;
        }
    }

    fn handle_agent_events(&mut self) -> Result<()> {
        while let Ok(event) = self
            .agent_event_rx
            .try_recv()
            .or_else(|_| self.bg_event_rx.try_recv())
        {
            match event {
                AgentEvent::AssistantMessage(msg) => {
                    // Add it to the history
                    self.session.history.add_message(msg.clone());
                    self.session.save()?;

                    // Clear Partial message and tool output
                    self.partial_message = None;
                    self.rendered_partial_message = None;
                    self.partial_tool_output = None;
                    self.rendered_partial_tool_output = None;

                    // Clear permission request
                    self.permission_request = None;

                    // Update Usage
                    if let Some(usage) = &msg.usage {
                        self.prompt_tokens = usage.prompt_tokens;
                        self.completion_tokens += usage.completion_tokens;
                        self.total_tokens = usage.total_tokens;
                    }

                    // Update Cost
                    if let Some(cost) = &msg.cost {
                        self.total_cost += cost;
                    }

                    self.rendered_messages.push(self.render_message(&msg))
                }
                AgentEvent::PartialAssistantMessage(par_msg) => {
                    let partial = self.partial_message.get_or_insert_with(|| Message {
                        role: par_msg.role.clone(),
                        model: None,
                        reasoning: Some(String::new()),
                        content: Some(String::new()),
                        images: Vec::new(),
                        tool_calls: None,
                        tool_call_id: None,
                        usage: None,
                        cost: None,
                        time: Some(MessageTime::Range(Local::now(), Local::now())),
                    });

                    if let Some(time) = partial.time.take()
                        && let MessageTime::Range(s, _) = time
                    {
                        partial.time = Some(MessageTime::Range(s, Local::now()));
                    }

                    if let Some(r) = &par_msg.reasoning {
                        partial
                            .reasoning
                            .get_or_insert_with(String::new)
                            .push_str(r);
                    }
                    if let Some(c) = &par_msg.content {
                        partial.content.get_or_insert_with(String::new).push_str(c);
                    }

                    if let Some(m) = &self.partial_message {
                        self.rendered_partial_message = Some(self.render_message(m));
                    }
                }
                AgentEvent::AssistantStatusUpdate(status) => {
                    self.status = status;

                    if status.is_empty() {
                        self.input.set_placeholder_text(PLACEHOLDER);
                    } else {
                        self.input.set_placeholder_text(PLACEHOLDER_BUSY)
                    }
                }
                AgentEvent::ToolResponseMessage(msg) => {
                    self.session.history.add_message(msg);
                    self.session.save()?;
                }
                AgentEvent::ToolOutput(msg) => {
                    self.partial_tool_output = None;
                    self.rendered_partial_tool_output = None;
                    let rendered = self.render_message(&msg);

                    self.session.history.add_message(msg);
                    self.session.save()?;
                    self.rendered_messages.push(rendered);
                }
                AgentEvent::PartialToolOutput(par_str) => {
                    let partial = self
                        .partial_tool_output
                        .get_or_insert(Message::new_basic_message(Role::ToolOutput, String::new()));

                    partial
                        .content
                        .get_or_insert(String::new())
                        .push_str(&par_str);

                    let rendered = self.render_message(self.partial_tool_output.as_ref().unwrap());
                    self.rendered_partial_tool_output = Some(rendered);
                }
                AgentEvent::HarnessMessage(content) => {
                    self.send_harness_message(&content)?;
                }
                AgentEvent::UserMessage(msg) => {
                    // A queued prompt was injected into the running turn
                    self.session.history.add_message(msg.clone());
                    self.session.save()?;
                    self.rendered_messages.push(self.render_message(&msg));
                    self.auto_scroll = true;
                }
                AgentEvent::AttachmentMessage(msg) => {
                    // Images attached by a tool call
                    self.session.history.add_message(msg.clone());
                    self.session.save()?;
                    self.rendered_messages.push(self.render_message(&msg));
                }
                AgentEvent::TitleUpdate(title) => {
                    execute!(std::io::stdout(), crossterm::terminal::SetTitle(&title))?;
                    self.session.title = Some(title);
                    self.session.save()?;
                }
                AgentEvent::PermissionRequest(request) => {
                    // Dropping the request denies it
                    if self.agent_handle.cancel.is_cancelled() {
                        continue;
                    }

                    if self.yolo {
                        let _ = request.response.send(true);
                        continue;
                    }

                    self.permission_request = Some(request);
                    self.rendered_permission_prompt = Some(self.render_permission_prompt());
                    self.status = Status::PermissionRequired;
                }
                AgentEvent::TurnFinished(msg, history) => {
                    self.rendered_messages.push(self.render_message(&msg));
                    self.session.history.add_message(msg);

                    self.reset_temporary_buffers();
                    self.status.clear();
                    self.session.history = history;
                    self.session.save()?;
                }
            }
        }

        Ok(())
    }

    async fn handle_input_events(&mut self) -> Result<()> {
        let timeout = Duration::from_millis(10);
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key_event) if key_event.kind != KeyEventKind::Release => {
                    let permission_pending = self.permission_request.is_some();
                    let multiline_input = self.input.lines().len() > 1;
                    match (key_event.modifiers, key_event.code) {
                        // Permission Request
                        (KeyModifiers::NONE, KeyCode::Char('y')) if permission_pending => {
                            self.respond_permission(true)
                        }
                        (KeyModifiers::NONE, KeyCode::Char('n')) if permission_pending => {
                            self.respond_permission(false)
                        }

                        // Toggles
                        (KeyModifiers::ALT, KeyCode::Char('y')) => self.yolo = !self.yolo,
                        (KeyModifiers::ALT, KeyCode::Char('p')) => {
                            if self.agent_turn_start_time.is_some() {
                                self.send_harness_message(
                                    "Cannot toggle tool mode while agent is running",
                                )?;
                            } else {
                                self.plan_mode = !self.plan_mode
                            }
                        }

                        // Stop / Exit
                        (KeyModifiers::CONTROL, KeyCode::Char('c')) => {
                            if self.status.is_empty() {
                                self.exit = true;
                            } else {
                                self.cancel_turn()?;
                            }
                        }

                        // Redraw
                        (KeyModifiers::NONE, KeyCode::F(5)) => self.redraw = true,

                        // Scrolling
                        (KeyModifiers::NONE, KeyCode::Home) if !multiline_input => {
                            self.scroll_offset = 0;
                            self.auto_scroll = false;
                        }
                        (KeyModifiers::NONE, KeyCode::End) if !multiline_input => {
                            self.scroll_offset = self.max_scroll();
                            self.auto_scroll = true;
                        }
                        (KeyModifiers::NONE, KeyCode::PageUp) if !multiline_input => {
                            self.scroll_offset =
                                self.scroll_offset.saturating_sub(self.viewport_height());
                            self.auto_scroll = false;
                        }
                        (KeyModifiers::NONE, KeyCode::PageDown) if !multiline_input => {
                            let max = self.max_scroll();
                            self.scroll_offset =
                                (self.scroll_offset + self.viewport_height()).min(max);
                            if self.scroll_offset >= max {
                                self.auto_scroll = true;
                            }
                        }

                        // During permission prompt don't send keys to input
                        _ if permission_pending => {}

                        // Input
                        (KeyModifiers::NONE, KeyCode::Enter) => self.submit().await?,
                        (KeyModifiers::SHIFT | KeyModifiers::ALT, KeyCode::Enter) => {
                            self.input.insert_newline()
                        }
                        (KeyModifiers::ALT, KeyCode::Up) => self.history_prev(),
                        (KeyModifiers::ALT, KeyCode::Down) => self.history_next(),
                        (KeyModifiers::CONTROL, KeyCode::Char('v')) => {
                            self.handle_clipboard_paste()?;
                        }
                        _ => {
                            self.input.input(key_event);
                            self.update_input_style();
                        }
                    }
                }

                Event::Mouse(mouse_event) => match mouse_event.kind {
                    MouseEventKind::ScrollUp => {
                        self.auto_scroll = false;
                        self.scroll_offset = self.scroll_offset.saturating_sub(2);
                    }
                    MouseEventKind::ScrollDown => {
                        let max = self.max_scroll();
                        self.scroll_offset = (self.scroll_offset + 2).min(max);
                        if self.scroll_offset >= max {
                            self.auto_scroll = true;
                        }
                    }
                    _ => {}
                },

                Event::Paste(_) => {
                    self.handle_clipboard_paste()?;
                }
                Event::Resize(width, height) => {
                    self.term_size = (width, height);
                    self.re_render_messages()?;
                }

                _ => {}
            }
        }
        Ok(())
    }
}

pub fn split_by_width(content: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let content = content.replace('\r', "").replace('\t', "    ");

    let opts = textwrap::Options::new(width).word_splitter(WordSplitter::NoHyphenation);

    textwrap::wrap(&content, opts)
        .into_iter()
        .map(Cow::into_owned)
        .collect()
}
