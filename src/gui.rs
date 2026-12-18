//! GPUI based GUI for Mia.
//!
//! Layout (see the design guide):
//!   - collapsible sidebar: logo, "New Chat", session list (untitled sessions show their id)
//!   - header with the session title (+ hamburger when the sidebar is collapsed)
//!   - chat column: user bubbles, assistant text, `[ icon tool ]` lines, spinner
//!   - input pill with attach (+) and send / stop button
//!   - footer: status, prompt / completion / total tokens, model + reasoning dropdowns
//!
//! The model / reasoning dropdowns are display-only for now.

use std::time::Duration;

use anyhow::Result;
use gpui_kit::gpui::{
    App, Bounds, Context, Div, FocusHandle, FontWeight, KeyDownEvent, Pixels, ScrollHandle,
    Stateful, TitlebarOptions, Window, WindowBounds, WindowOptions, div, linear_color_stop,
    linear_gradient, prelude::*, px, relative, rgb, rgba, size,
};
use gpui_kit::{IntoElement, Render};
use log::warn;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::agent_loop::{AgentEvent, AgentHandle, PermissionRequest, run_agent};
use crate::agent_tools::{PermissionClass, ToolRegistry};
use crate::config::AppConfig;
use crate::providers::{Message, Role, Status};
use crate::sessions::{Session, list_sessions};
use crate::system_prompt::get_system_prompt;

// ---------------------------------------------------------------------------
// Design tokens
// ---------------------------------------------------------------------------

/// The design guide is drawn at 1920x1200. Every dimension below is written in
/// design pixels and multiplied by this, so the whole UI can be resized from
/// this one constant.
const SCALE: f32 = 0.8;

fn s(v: f32) -> Pixels {
    px(v * SCALE)
}

const BG: u32 = 0x131313;
const SIDEBAR_TOP: u32 = 0x111118;
const SIDEBAR_BOTTOM: u32 = 0x2121a8;
const SELECTED_BG: u32 = 0x3a3a52;
const BUBBLE_BG: u32 = 0x242424;
const ACCENT: u32 = 0x2222b0;
const TOOL_BLUE: u32 = 0x2f7de1;
const MUTED: u32 = 0x8a8a8a;
const LINE: u32 = 0xffffff;
const SIDEBAR_LINE: u32 = 0x6a6a6a;
const STATUS_IDLE: u32 = 0xf5b800;
const STATUS_ACTIVE: u32 = 0x4ade80;
const STATUS_WARN: u32 = 0xfb923c;

const CONTENT_MAX_WIDTH: f32 = 1283.0;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const PLATFORM: &str = "gui";
const CHANNEL: &str = "main";

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

struct SessionEntry {
    id: String,
    title: String,
}

struct MiaGui {
    rt: Handle,

    session: Session,
    entries: Vec<SessionEntry>,

    /// Streamed assistant text that has not been committed to history yet
    partial: String,
    status: Status,
    /// Some(token) while an agent run is in flight
    run: Option<CancellationToken>,
    pending_permission: Option<PermissionRequest>,

    sidebar_open: bool,

    input: String,
    /// Byte offset into `input`
    cursor: usize,
    focus: FocusHandle,
    chat_scroll: ScrollHandle,
    spinner_frame: usize,
}

fn display_title(id: &str, title: &str) -> String {
    if title.trim().is_empty() {
        id.to_string()
    } else {
        title.to_string()
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn owner() -> String {
    AppConfig::config().tui.username
}

impl MiaGui {
    fn new(new: bool, rt: Handle, cx: &mut Context<Self>) -> Self {
        let owner = owner();
        let session = if new {
            Session::new(&owner, PLATFORM, CHANNEL)
        } else {
            Session::load_last_session(&owner, PLATFORM, CHANNEL)
                .unwrap_or_else(|_| Session::new(&owner, PLATFORM, CHANNEL))
        };

        let mut this = Self {
            rt,
            session,
            entries: Vec::new(),
            partial: String::new(),
            status: Status::Empty,
            run: None,
            pending_permission: None,
            sidebar_open: true,
            input: String::new(),
            cursor: 0,
            focus: cx.focus_handle(),
            chat_scroll: ScrollHandle::new(),
            spinner_frame: 0,
        };
        this.refresh_entries();

        // Spinner ticker, only repaints while a run is active
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.is_running() {
                            this.spinner_frame = this.spinner_frame.wrapping_add(1);
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        this.chat_scroll.scroll_to_bottom();
        this
    }

    fn is_running(&self) -> bool {
        self.run.is_some()
    }

    // --- Sessions ---------------------------------------------------------

    fn refresh_entries(&mut self) {
        let mut sessions = list_sessions(false).unwrap_or_default();
        sessions.sort_by(|a, b| b.modified.cmp(&a.modified));

        self.entries = sessions
            .into_iter()
            .map(|session| {
                let title = display_title(&session.id, &session.title);
                SessionEntry {
                    id: session.id,
                    title,
                }
            })
            .collect();

        // A brand new session is not on disk until the first message is sent
        if !self.entries.iter().any(|e| e.id == self.session.id) {
            self.entries.insert(
                0,
                SessionEntry {
                    id: self.session.id.clone(),
                    title: display_title(
                        &self.session.id,
                        &self.session.title.clone().unwrap_or_default(),
                    ),
                },
            );
        }
    }

    fn new_chat(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        self.session = Session::new(&owner(), PLATFORM, CHANNEL);
        self.partial.clear();
        self.refresh_entries();
        cx.notify();
    }

    fn select_session(&mut self, id: &str, cx: &mut Context<Self>) {
        // Switching mid-run would route agent events into the wrong session
        if self.is_running() || id == self.session.id {
            return;
        }
        match Session::load(id) {
            Ok(session) => {
                self.session = session;
                self.partial.clear();
                self.chat_scroll.scroll_to_bottom();
            }
            Err(err) => warn!("Failed to load session {id}: {err:#}"),
        }
        cx.notify();
    }

    fn token_totals(&self) -> (u64, u64, u64) {
        self.session
            .history
            .messages
            .iter()
            .filter_map(|m| m.usage.as_ref())
            .fold((0, 0, 0), |(p, c, t), u| {
                (
                    p + u.prompt_tokens,
                    c + u.completion_tokens,
                    t + u.total_tokens,
                )
            })
    }

    // --- Agent ------------------------------------------------------------

    fn send(&mut self, cx: &mut Context<Self>) {
        let text = self.input.trim().to_string();
        if text.is_empty() || self.is_running() {
            return;
        }

        match get_system_prompt() {
            Ok(prompt) => self.session.history.set_system_prompt(prompt),
            Err(err) => {
                self.session
                    .history
                    .add_message(Message::new_harness_message(format!(
                        "Failed to build system prompt:\n\t{err:#}"
                    )));
                cx.notify();
                return;
            }
        }

        self.input.clear();
        self.cursor = 0;
        self.session
            .history
            .add_message(Message::new_user_message(text));
        if let Err(err) = self.session.save() {
            warn!("Failed to save session: {err:#}");
        }
        self.refresh_entries();
        self.start_agent(cx);
    }

    fn start_agent(&mut self, cx: &mut Context<Self>) {
        let (handle, mut rx) = AgentHandle::new();
        self.run = Some(handle.cancel.clone());
        self.partial.clear();
        self.status = Status::Waiting;

        let history = self.session.history.clone();
        let session_id = self.session.get_extended_session_id();
        self.rt.spawn(async move {
            if let Err(err) =
                run_agent(history, &session_id, true, PermissionClass::ALL, handle).await
            {
                warn!("Agent run failed: {err:#}");
            }
        });

        // The agent drops its handle (and so the sender) when it finishes,
        // which ends this loop.
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                if this
                    .update(cx, |this, cx| this.on_event(event, cx))
                    .is_err()
                {
                    return;
                }
            }
            this.update(cx, |this, cx| this.finish_run(cx)).ok();
        })
        .detach();

        self.chat_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn on_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        match event {
            AgentEvent::TurnFinished => {}
            AgentEvent::AssistantMessage(msg) => {
                self.partial.clear();
                self.session.history.add_message(msg);
            }
            AgentEvent::PartialAssistantMessage(partial) => {
                if let Some(chunk) = partial.content {
                    self.partial.push_str(&chunk);
                }
            }
            AgentEvent::AssistantStatusUpdate(status) => self.status = status,
            AgentEvent::ToolResponseMessage(msg) => self.session.history.add_message(msg),
            AgentEvent::HarnessMessage(text) => self
                .session
                .history
                .add_message(Message::new_harness_message(text)),
            AgentEvent::HistoryUpdate(history) => {
                self.session.history = history;
                if let Err(err) = self.session.save() {
                    warn!("Failed to save session: {err:#}");
                }
            }
            AgentEvent::TitleUpdate(title) => {
                self.session.title = Some(title);
            }
            AgentEvent::PermissionRequest(request) => {
                self.pending_permission = Some(request);
                self.status = Status::PermissionRequired;
            }
            AgentEvent::PartialToolOutput { .. } | AgentEvent::ToolOutput { .. } => {}
        }
        self.chat_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn finish_run(&mut self, cx: &mut Context<Self>) {
        self.run = None;
        self.pending_permission = None;
        self.partial.clear();
        self.status.clear();
        self.refresh_entries();
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = &self.run {
            token.cancel();
        }
        cx.notify();
    }

    fn answer_permission(&mut self, allow: bool, cx: &mut Context<Self>) {
        if let Some(request) = self.pending_permission.take() {
            let _ = request.response.send(allow);
            self.status = if allow {
                Status::CallingTools
            } else {
                Status::PermissionDenied
            };
            cx.notify();
        }
    }

    // --- Input ------------------------------------------------------------

    fn prev_boundary(&self) -> Option<usize> {
        self.input[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
    }

    fn next_boundary(&self) -> Option<usize> {
        self.input[self.cursor..]
            .chars()
            .next()
            .map(|c| self.cursor + c.len_utf8())
    }

    fn insert(&mut self, text: &str) {
        self.input.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = &key.modifiers;

        match key.key.as_str() {
            "enter" => {
                self.send(cx);
                return;
            }
            "escape" => {
                self.stop(cx);
                return;
            }
            "backspace" => {
                if let Some(prev) = self.prev_boundary() {
                    self.input.replace_range(prev..self.cursor, "");
                    self.cursor = prev;
                }
            }
            "delete" => {
                if let Some(next) = self.next_boundary() {
                    self.input.replace_range(self.cursor..next, "");
                }
            }
            "left" => {
                if let Some(prev) = self.prev_boundary() {
                    self.cursor = prev;
                }
            }
            "right" => {
                if let Some(next) = self.next_boundary() {
                    self.cursor = next;
                }
            }
            "home" => self.cursor = 0,
            "end" => self.cursor = self.input.len(),
            "v" if modifiers.control || modifiers.platform => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let flat = text.replace(['\r', '\n'], " ");
                    self.insert(&flat);
                }
            }
            _ => {
                if modifiers.control || modifiers.platform {
                    return;
                }
                match &key.key_char {
                    Some(ch) if !ch.chars().any(char::is_control) => self.insert(ch),
                    _ => return,
                }
            }
        }
        cx.notify();
    }
}

// ---------------------------------------------------------------------------
// Small element helpers
// ---------------------------------------------------------------------------

fn icon_button(id: &'static str, glyph: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(s(50.))
        .rounded(s(10.))
        .border_1()
        .border_color(rgb(LINE))
        .text_size(s(26.))
        .cursor_pointer()
        .hover(|st| st.bg(rgba(0xffffff22)))
        .child(glyph)
}

fn text_button(id: &'static str, label: &'static str, filled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px(s(22.))
        .py(s(8.))
        .rounded_full()
        .text_size(s(15.))
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if filled { ACCENT } else { LINE }))
        .when(filled, |d| d.bg(rgb(ACCENT)))
        .hover(|st| st.opacity(0.8))
        .child(label)
}

fn user_bubble(text: String, first: bool) -> Div {
    div()
        .flex()
        .flex_row()
        .justify_end()
        .when(!first, |d| d.mt(s(40.)))
        .child(
            div()
                .max_w(relative(0.7))
                .px(s(21.))
                .py(s(14.))
                .bg(rgb(BUBBLE_BG))
                .rounded_tl(s(28.))
                .rounded_bl(s(28.))
                .rounded_br(s(28.))
                .text_size(s(16.))
                .child(text),
        )
}

fn assistant_text(text: String) -> Div {
    div().text_size(s(16.)).child(text)
}

fn tool_line(name: &str) -> Div {
    div()
        .text_size(s(16.))
        .text_color(rgb(TOOL_BLUE))
        .child(format!("[ {} {} ]", ToolRegistry::tool_icon(name), name))
}

fn status_view(status: Status) -> (String, u32) {
    match status {
        Status::Empty => ("Idle".to_string(), STATUS_IDLE),
        Status::Waiting | Status::Thinking | Status::Typing | Status::GeneratingToolCalls => {
            ("Generating".to_string(), STATUS_ACTIVE)
        }
        Status::PermissionRequired | Status::PermissionDenied | Status::WaitingOutRateLimit(..) => {
            (status.to_string(), STATUS_WARN)
        }
        Status::CallingTools => (status.to_string(), STATUS_ACTIVE),
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl MiaGui {
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.session.id.clone();

        let items = self.entries.iter().enumerate().map(|(i, entry)| {
            let is_selected = entry.id == selected;
            let id = entry.id.clone();
            // Fall back to the session id when the title is empty or whitespace
            let label = if entry.title.trim().is_empty() {
                entry.id.clone()
            } else {
                entry.title.clone()
            };

            div()
                .id(("session", i))
                .w_full()
                .px(s(16.))
                .py(s(8.))
                .rounded(s(12.))
                .border_2()
                .border_color(rgba(0x00000000))
                .cursor_pointer()
                .when(is_selected, |d| {
                    d.bg(rgb(SELECTED_BG)).border_color(rgb(0xe0e0e0))
                })
                .when(!is_selected, |d| d.hover(|st| st.bg(rgba(0xffffff14))))
                .on_click(cx.listener(move |this, _, _, cx| this.select_session(&id, cx)))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(s(26.))
                        .text_color(rgb(0xffffff))
                        .child(label),
                )
        });

        div()
            .w(s(476.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(s(40.))
            .px(s(38.))
            .pt(s(20.))
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgb(SIDEBAR_TOP), 0.),
                linear_color_stop(rgb(SIDEBAR_BOTTOM), 1.),
            ))
            .border_r_1()
            .border_color(rgb(SIDEBAR_LINE))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .pl(s(16.))
                    .child(
                        div()
                            .text_size(s(56.))
                            .font_weight(FontWeight::BLACK)
                            .child("MIA"),
                    )
                    .child(icon_button("collapse-sidebar", "«").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.sidebar_open = false;
                            cx.notify();
                        },
                    ))),
            )
            .child(
                div()
                    .id("new-chat")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(s(24.))
                    .px(s(16.))
                    .text_size(s(34.))
                    .cursor_pointer()
                    .hover(|st| st.opacity(0.8))
                    .on_click(cx.listener(|this, _, _, cx| this.new_chat(cx)))
                    .child("💬")
                    .child("New Chat"),
            )
            .child(
                div()
                    .id("session-list")
                    .flex()
                    .flex_col()
                    .gap(s(10.))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(items),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = display_title(
            &self.session.id,
            &self.session.title.clone().unwrap_or_default(),
        );

        div()
            .w_full()
            .h(s(88.))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(s(32.))
            .px(s(28.))
            .border_b_1()
            .border_color(rgb(LINE))
            .when(!self.sidebar_open, |d| {
                d.child(
                    icon_button("open-sidebar", "☰").on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_open = true;
                        cx.notify();
                    })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(s(34.))
                    .truncate()
                    .child(title),
            )
    }

    fn render_chat(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut column = div()
            .w_full()
            .max_w(s(CONTENT_MAX_WIDTH))
            .mx_auto()
            .px(s(24.))
            .pt(s(90.))
            .pb(s(24.))
            .flex()
            .flex_col()
            .gap(s(10.));

        let mut first = true;
        for message in &self.session.history.messages {
            match message.role {
                Role::User => {
                    if let Some(content) = &message.content {
                        column = column.child(user_bubble(content.clone(), first));
                        first = false;
                    }
                }
                Role::Assistant => {
                    if let Some(content) = &message.content
                        && !content.trim().is_empty()
                    {
                        column = column.child(assistant_text(content.clone()));
                    }
                    if let Some(calls) = &message.tool_calls {
                        for call in calls {
                            column = column.child(tool_line(&call.function.name));
                        }
                    }
                    first = false;
                }
                Role::Harness => {
                    if let Some(content) = &message.content {
                        column = column.child(
                            div()
                                .text_size(s(14.))
                                .text_color(rgb(MUTED))
                                .child(content.clone()),
                        );
                    }
                }
                Role::ToolOutput => {
                    if let Some(content) = &message.content {
                        column = column.child(
                            div()
                                .text_size(s(14.))
                                .text_color(rgb(MUTED))
                                .child(content.clone()),
                        );
                    }
                }
                Role::System | Role::Tool => {}
            }
        }

        if !self.partial.is_empty() {
            column = column.child(assistant_text(self.partial.clone()));
        }

        if let Some(request) = &self.pending_permission {
            column = column.child(
                div()
                    .mt(s(10.))
                    .flex()
                    .flex_col()
                    .gap(s(10.))
                    .p(s(16.))
                    .rounded(s(12.))
                    .border_1()
                    .border_color(rgb(STATUS_WARN))
                    .child(
                        div()
                            .text_size(s(16.))
                            .font_weight(FontWeight::BOLD)
                            .child(request.permission_prompt.header.clone()),
                    )
                    .child(
                        div()
                            .id("permission-content")
                            .max_h(s(240.))
                            .overflow_y_scroll()
                            .font_family("monospace")
                            .text_size(s(13.))
                            .text_color(rgb(0xcccccc))
                            .child(request.permission_prompt.content.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(s(10.))
                            .child(text_button("permission-allow", "Allow", true).on_click(
                                cx.listener(|this, _, _, cx| this.answer_permission(true, cx)),
                            ))
                            .child(text_button("permission-deny", "Deny", false).on_click(
                                cx.listener(|this, _, _, cx| this.answer_permission(false, cx)),
                            )),
                    ),
            );
        } else if self.is_running() && self.partial.is_empty() {
            column = column.child(
                div()
                    .mt(s(14.))
                    .text_size(s(34.))
                    .text_color(rgb(TOOL_BLUE))
                    .child(SPINNER[self.spinner_frame % SPINNER.len()]),
            );
        }

        div()
            .id("chat")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.chat_scroll)
            .child(column)
    }

    fn render_footer(&self, focused: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.is_running();
        let (status_text, status_color) = status_view(self.status);
        let (prompt, completion, total) = self.token_totals();
        let config = AppConfig::config();

        let caret = || {
            div()
                .flex_none()
                .w(px(1.5))
                .h(s(24.))
                .when(!focused, |d| d.opacity(0.))
                .bg(rgb(LINE))
        };

        let input_body = if self.input.is_empty() {
            div().flex().flex_row().items_center().child(caret()).child(
                div()
                    .ml(s(4.))
                    .italic()
                    .text_color(rgb(MUTED))
                    .child("Type something..."),
            )
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .child(
                    div()
                        .whitespace_nowrap()
                        .child(self.input[..self.cursor].to_string()),
                )
                .child(caret())
                .child(
                    div()
                        .whitespace_nowrap()
                        .child(self.input[self.cursor..].to_string()),
                )
        };

        let pill = div()
            .id("input")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_click(cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)))
            .w_full()
            .h(s(56.))
            .flex()
            .flex_row()
            .items_center()
            .gap(s(12.))
            .pl(s(12.))
            .pr(s(4.))
            .rounded_full()
            .border_2()
            .border_color(rgb(LINE))
            .text_size(s(20.))
            .child(
                div()
                    .flex_none()
                    .w(s(40.))
                    .text_size(s(40.))
                    .text_color(rgb(LINE))
                    .child("+"),
            )
            .child(div().flex_1().min_w_0().overflow_hidden().child(input_body))
            .child(
                div()
                    .id("send")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(s(48.))
                    .rounded_full()
                    .bg(rgb(ACCENT))
                    .text_size(s(22.))
                    .cursor_pointer()
                    .hover(|st| st.opacity(0.85))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.is_running() {
                            this.stop(cx);
                        } else {
                            this.send(cx);
                        }
                    }))
                    .child(if running { "■" } else { "➤" }),
            );

        let dropdown = |label: String| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(s(8.))
                .cursor_pointer()
                .child(label)
                .child("⌄")
        };

        let status_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(s(28.))
            .text_size(s(14.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(s(10.))
                    .text_color(rgb(status_color))
                    .child(div().size(s(8.)).rounded_full().bg(rgb(status_color)))
                    .child(status_text),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(s(24.))
                    .child(format!("↑{prompt} ↓{completion} ↕{total}"))
                    .child(dropdown(config.model.name))
                    .child(dropdown(capitalize(&config.model.reasoning))),
            );

        div()
            .w_full()
            .max_w(s(CONTENT_MAX_WIDTH))
            .mx_auto()
            .flex_none()
            .px(s(24.))
            .pb(s(10.))
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(pill)
            .child(status_row)
    }
}

impl Render for MiaGui {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);

        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(BG))
            .text_color(rgb(0xffffff))
            .font_family("Inter")
            .when(self.sidebar_open, |d| d.child(self.render_sidebar(cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.render_header(cx))
                    .child(self.render_chat(cx))
                    .child(self.render_footer(focused, cx)),
            )
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Run the GUI. Blocks until the window is closed.
///
/// `new` starts a fresh session instead of resuming the last GUI session.
pub async fn run(new: bool) -> Result<()> {
    // gpui owns the main thread; agent work is spawned onto the tokio runtime
    // that is already running us.
    let rt = Handle::current();

    gpui_kit::application().run(move |cx: &mut App| {
        // Must be called before using any gpui_kit features
        gpui_kit::init(cx);

        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Mia".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let _ = gpui_kit::open_window(options, cx, |window, cx| {
            let view = cx.new(|cx| MiaGui::new(new, rt.clone(), cx));
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
            view
        });

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.activate(true);
    });

    Ok(())
}
