use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use anyhow::Result;
use chrono::Local;
use gpui_kit::base::StyledExt;
use gpui_kit::component::{
    ActiveTheme as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    spinner::Spinner,
};
use gpui_kit::*;
use tokio::runtime::Handle as TokioHandle;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{
    agent_loop::{self, AgentEvent, AgentHandle, PermissionRequest},
    agent_tools::ToolRegistry,
    config::AppConfig,
    providers::{History, Message, ProviderRegistry, Status, ToolCall},
    sessions::Session,
    system_prompt::get_system_prompt,
};

// Role & status palette (dark mode)
const COLOR_USER: u32 = 0x4ade80; // Green
const COLOR_AGENT: u32 = 0x60a5fa; // Blue
const COLOR_AGENT_BORDER: u32 = 0x3b82f6; // Deeper blue accent
const COLOR_HARNESS: u32 = 0x22d3ee; // Cyan
const COLOR_TOOL: u32 = 0xfbbf24; // Amber
const COLOR_ERROR: u32 = 0xf87171; // Red
const COLOR_WARN: u32 = 0xfb923c; // Orange
const COLOR_THINKING: u32 = 0xc084fc; // Purple

struct MetaTooltip {
    lines: Vec<String>,
}

impl Render for MetaTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(540.))
            .px_2p5()
            .py_1p5()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .font_family("monospace")
            .text_xs()
            .text_color(cx.theme().foreground)
            .flex()
            .flex_col()
            .gap_0p5()
            .children(self.lines.iter().cloned())
    }
}

fn meta_tooltip(lines: Vec<String>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| {
        let lines = lines.clone();
        cx.new(|_| MetaTooltip { lines }).into()
    }
}

fn message_tooltip_lines(timestamp: &str, msg: &Message, extra: &[String]) -> Vec<String> {
    let mut lines = vec![
        format!("Time: {timestamp}"),
        format!("Role: {:?}", msg.role),
    ];

    if let Some(model) = &msg.model {
        lines.push(format!("Model: {model}"));
    }
    if let Some(tool_call_id) = &msg.tool_call_id {
        lines.push(format!("Tool Call ID: {tool_call_id}"));
    }
    if let Some(usage) = &msg.usage {
        lines.push(format!(
            "Tokens: {} prompt / {} completion / {} total",
            usage.prompt_tokens, usage.completion_tokens, usage.total_tokens
        ));
    }
    if let Some(content) = &msg.content {
        lines.push(format!("Content: {} chars", content.chars().count()));
    }
    if let Some(reasoning) = &msg.reasoning {
        lines.push(format!("Reasoning: {} chars", reasoning.chars().count()));
    }
    if let Some(tool_calls) = &msg.tool_calls
        && !tool_calls.is_empty()
    {
        lines.push(format!("Tool Calls ({}):", tool_calls.len()));
        for tc in tool_calls {
            lines.push(format!(
                "  • [{}] {} (type: {})",
                tc.id, tc.function.name, tc.type_field
            ));
            lines.push(format!("    args: {}", tc.function.arguments));
        }
    }

    lines.extend(extra.iter().cloned());
    lines
}

enum ChatItem {
    User {
        timestamp: String,
        msg: Message,
    },
    Assistant {
        timestamp: String,
        msg: Message,
    },
    Tool {
        timestamp: String,
        tool_name: Option<String>,
        stdout: String,
        stderr: String,
        msg: Option<Message>,
    },
    Harness {
        timestamp: String,
        msg: Message,
    },
}

struct ChatApp {
    rt_handle: TokioHandle,
    session: Session,
    history: History,
    items: Vec<ChatItem>,
    tool_call_names: HashMap<String, String>,
    pending_tool_names: VecDeque<String>,
    streaming_started_at: Option<String>,
    streaming_reasoning: String,
    streaming_content: String,
    status: Status,
    is_running: bool,
    is_cancelling: bool,
    cancel_token: Option<CancellationToken>,
    agent_task: Option<JoinHandle<()>>,
    pending_permission: Option<PermissionRequest>,
    input: Entity<InputState>,
    scroll_handle: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ChatApp {
    fn new(rt_handle: TokioHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = AppConfig::config();
        let session = Session::new(&cfg.tui.username, "desktop", "gui");
        let mut history = History::new();
        if let Ok(prompt) = get_system_prompt() {
            history.set_system_prompt(prompt);
        }

        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Send a message..."));
        let sub = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter {
                secondary: false,
                shift: false,
            } = event
                && !this.is_running
            {
                this.submit_prompt(window, cx);
            }
        });

        Self {
            rt_handle,
            session,
            history,
            items: Vec::new(),
            tool_call_names: HashMap::new(),
            pending_tool_names: VecDeque::new(),
            streaming_started_at: None,
            streaming_reasoning: String::new(),
            streaming_content: String::new(),
            status: Status::Empty,
            is_running: false,
            is_cancelling: false,
            cancel_token: None,
            agent_task: None,
            pending_permission: None,
            input,
            scroll_handle: ScrollHandle::new(),
            _subscriptions: vec![sub],
        }
    }

    fn now_timestamp() -> String {
        Local::now().format("%H:%M:%S").to_string()
    }

    fn total_token_usage(&self) -> (u64, u64, u64) {
        self.items
            .iter()
            .fold((0, 0, 0), |(prompt, completion, total), item| {
                if let ChatItem::Assistant {
                    msg: Message {
                        usage: Some(u), ..
                    },
                    ..
                } = item
                {
                    (
                        prompt + u.prompt_tokens,
                        completion + u.completion_tokens,
                        total + u.total_tokens,
                    )
                } else {
                    (prompt, completion, total)
                }
            })
    }

    fn status_indicator(&self) -> (&'static str, String, Rgba) {
        if self.is_cancelling {
            return ("■", "Stopping...".to_string(), rgb(COLOR_ERROR));
        }

        match self.status {
            Status::Empty if self.is_running => ("◉", "Running".to_string(), rgb(COLOR_HARNESS)),
            Status::Empty => ("●", "Idle".to_string(), rgb(COLOR_USER)),
            Status::Waiting => ("◉", self.status.to_string(), rgb(COLOR_HARNESS)),
            Status::WaitingOutRateLimit(..) => ("▲", self.status.to_string(), rgb(COLOR_WARN)),
            Status::Thinking => ("◈", self.status.to_string(), rgb(COLOR_THINKING)),
            Status::Typing => ("◉", self.status.to_string(), rgb(COLOR_AGENT)),
            Status::GeneratingToolCalls => ("◈", self.status.to_string(), rgb(COLOR_AGENT)),
            Status::CallingTools => ("⚙", self.status.to_string(), rgb(COLOR_TOOL)),
        }
    }

    fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }

        let prompt = self.input.read(cx).value().trim().to_string();
        if prompt.is_empty() {
            return;
        }

        self.input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });

        let user_msg = Message::new_user_message(prompt);
        self.items.push(ChatItem::User {
            timestamp: Self::now_timestamp(),
            msg: user_msg.clone(),
        });
        self.history.add_message(user_msg);
        self.streaming_started_at = None;
        self.streaming_reasoning.clear();
        self.streaming_content.clear();
        self.status = Status::Waiting;
        self.is_running = true;
        self.is_cancelling = false;

        let (mut rx, handle) = AgentHandle::new();
        self.cancel_token = Some(handle.cancel.clone());

        let history_snapshot = self.history.clone();
        let session_id = self.session.get_extended_session_id();
        let stream = AppConfig::config().tui.streaming;

        let join_handle = self.rt_handle.spawn(async move {
            if let Err(err) =
                agent_loop::run_agent(history_snapshot, &session_id, stream, handle).await
            {
                log::error!("Agent loop failed: {err}");
            }
        });
        self.agent_task = Some(join_handle);

        cx.spawn(async move |this, cx: &mut AsyncApp| {
            while let Some(event) = rx.recv().await {
                if this
                    .update(cx, |view, cx| view.on_agent_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }

            let _ = this.update(cx, |view, cx| {
                if view.is_cancelling {
                    let already_logged = matches!(
                        view.items.last(),
                        Some(ChatItem::Harness { msg, .. })
                            if msg.content.as_deref().is_some_and(|c| c.contains("cancelled"))
                    );
                    if !already_logged {
                        view.items.push(ChatItem::Harness {
                            timestamp: Self::now_timestamp(),
                            msg: Message::new_harness_message("Assistant turn cancelled."),
                        });
                    }
                    let _ = view.session.save();
                }
                view.is_running = false;
                view.is_cancelling = false;
                view.status = Status::Empty;
                view.cancel_token = None;
                view.agent_task = None;
                view.pending_permission = None;
                view.streaming_started_at = None;
                cx.notify();
            });
        })
        .detach();

        self.scroll_handle.scroll_to_bottom();
        cx.notify();
    }

    fn stop_agent(&mut self, cx: &mut Context<Self>) {
        if !self.is_running {
            return;
        }

        if let Some(req) = self.pending_permission.take() {
            let _ = req.response.send(false);
        }

        // Second click forces immediate task abort if cooperative cancellation hasn't completed.
        if self.is_cancelling {
            if let Some(task) = self.agent_task.take() {
                task.abort();
            }
            cx.notify();
            return;
        }

        self.is_cancelling = true;
        if let Some(cancel) = &self.cancel_token {
            cancel.cancel();
        }

        // Give the agent loop a brief window to unwind cleanly before aborting blocking HTTP/sleeps.
        if let Some(task) = &self.agent_task {
            let abort_handle = task.abort_handle();
            self.rt_handle.spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                if !abort_handle.is_finished() {
                    abort_handle.abort();
                }
            });
        }

        cx.notify();
    }

    fn respond_permission(&mut self, allow: bool, cx: &mut Context<Self>) {
        if let Some(req) = self.pending_permission.take() {
            let _ = req.response.send(allow);
            cx.notify();
        }
    }

    fn on_agent_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        match event {
            AgentEvent::PartialAssistantMessage(partial) => {
                if self.streaming_started_at.is_none() {
                    self.streaming_started_at = Some(Self::now_timestamp());
                }
                if let Some(reasoning) = partial.reasoning {
                    self.streaming_reasoning.push_str(&reasoning);
                }
                if let Some(content) = partial.content {
                    self.streaming_content.push_str(&content);
                }
            }
            AgentEvent::AssistantMessage(msg) => {
                let timestamp = self
                    .streaming_started_at
                    .take()
                    .unwrap_or_else(Self::now_timestamp);
                self.streaming_reasoning.clear();
                self.streaming_content.clear();

                if let Some(tool_calls) = &msg.tool_calls {
                    for tc in tool_calls {
                        self.tool_call_names
                            .insert(tc.id.clone(), tc.function.name.clone());
                        self.pending_tool_names.push_back(tc.function.name.clone());
                    }
                }

                self.items.push(ChatItem::Assistant { timestamp, msg });
            }
            AgentEvent::AssistantStatusUpdate(status) => {
                self.status = status;
            }
            AgentEvent::PartialToolOutput { stdout, stderr } => {
                let entry = self.ensure_open_tool_item();
                if let Some(out) = stdout {
                    entry.0.push_str(&out);
                }
                if let Some(err) = stderr {
                    entry.1.push_str(&err);
                }
            }
            AgentEvent::ToolOutput { stdout, stderr } => {
                let entry = self.ensure_open_tool_item();
                *entry.0 = stdout;
                *entry.1 = stderr;
            }
            AgentEvent::ToolResponseMessage(msg) => {
                let popped_name = self.pending_tool_names.pop_front();
                let resolved_name = msg
                    .tool_call_id
                    .as_ref()
                    .and_then(|id| self.tool_call_names.get(id).cloned())
                    .or(popped_name);

                if let Some(ChatItem::Tool {
                    tool_name,
                    msg: existing_msg,
                    ..
                }) = self.items.last_mut()
                    && existing_msg.is_none()
                {
                    if resolved_name.is_some() {
                        *tool_name = resolved_name;
                    }
                    *existing_msg = Some(msg);
                } else {
                    self.items.push(ChatItem::Tool {
                        timestamp: Self::now_timestamp(),
                        tool_name: resolved_name,
                        stdout: String::new(),
                        stderr: String::new(),
                        msg: Some(msg),
                    });
                }
            }
            AgentEvent::HarnessMessage(text) => {
                self.items.push(ChatItem::Harness {
                    timestamp: Self::now_timestamp(),
                    msg: Message::new_harness_message(text),
                });
            }
            AgentEvent::HistoryUpdate(history) => {
                self.history = history.clone();
                self.session.history = history;
                let _ = self.session.save();
            }
            AgentEvent::PermissionRequest(req) => {
                self.pending_permission = Some(req);
            }
        }

        self.scroll_handle.scroll_to_bottom();
        cx.notify();
    }

    fn ensure_open_tool_item(&mut self) -> (&mut String, &mut String) {
        let needs_new = !matches!(
            self.items.last(),
            Some(ChatItem::Tool { msg: None, .. })
        );
        if needs_new {
            let next_tool_name = self.pending_tool_names.front().cloned();
            self.items.push(ChatItem::Tool {
                timestamp: Self::now_timestamp(),
                tool_name: next_tool_name,
                stdout: String::new(),
                stderr: String::new(),
                msg: None,
            });
        }
        match self.items.last_mut() {
            Some(ChatItem::Tool { stdout, stderr, .. }) => (stdout, stderr),
            _ => unreachable!(),
        }
    }

    fn render_tool_call(id: SharedString, tc: &ToolCall) -> impl IntoElement {
        let icon = ToolRegistry::tool_icon(&tc.function.name);
        let summary = ToolRegistry::tool_short(&tc.function.name, &tc.function.arguments);
        let tooltip_lines = vec![
            format!("Tool: {}", tc.function.name),
            format!("Type: {}", tc.type_field),
            format!("Call ID: {}", tc.id),
            format!("Summary: {summary}"),
            format!("Arguments: {}", tc.function.arguments),
        ];

        div()
            .id(id)
            .pl_3()
            .border_l_2()
            .border_color(rgb(COLOR_AGENT_BORDER))
            .text_xs()
            .font_semibold()
            .text_color(rgb(COLOR_AGENT))
            .tooltip(meta_tooltip(tooltip_lines))
            .child(format!("{icon} {} — {summary}", tc.function.name))
    }

    fn render_item(
        &self,
        ix: usize,
        item: &ChatItem,
        username: &str,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        match item {
            ChatItem::User { timestamp, msg } => {
                let text = msg.content.clone().unwrap_or_default();
                let tooltip_lines =
                    message_tooltip_lines(timestamp, msg, &[format!("User: {username}")]);

                div()
                    .id(("chat-item", ix))
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_2()
                    .text_sm()
                    .tooltip(meta_tooltip(tooltip_lines))
                    .child(
                        div()
                            .font_semibold()
                            .text_color(rgb(COLOR_USER))
                            .child(format!("❯ {username}")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_color(cx.theme().foreground)
                            .child(text),
                    )
            }

            ChatItem::Assistant { timestamp, msg } => {
                let tooltip_lines = message_tooltip_lines(timestamp, msg, &[]);

                let mut block = div()
                    .id(("chat-item", ix))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .tooltip(meta_tooltip(tooltip_lines))
                    .child(
                        div()
                            .font_semibold()
                            .text_color(rgb(COLOR_AGENT))
                            .child("✦ Mia"),
                    );

                if let Some(reasoning) = &msg.reasoning
                    && !reasoning.trim().is_empty()
                {
                    block = block.child(
                        div()
                            .pl_3()
                            .border_l_2()
                            .border_color(rgb(COLOR_AGENT_BORDER))
                            .flex()
                            .flex_col()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(rgb(COLOR_THINKING))
                                    .child("💭 reasoning"),
                            )
                            .child(reasoning.clone()),
                    );
                }

                if let Some(content) = &msg.content
                    && !content.trim().is_empty()
                {
                    block = block.child(
                        div()
                            .pl_3()
                            .text_color(cx.theme().foreground)
                            .child(content.clone()),
                    );
                }

                if let Some(tool_calls) = &msg.tool_calls {
                    for (tc_ix, tc) in tool_calls.iter().enumerate() {
                        let tc_id = SharedString::from(format!("tc-{ix}-{tc_ix}"));
                        block = block.child(Self::render_tool_call(tc_id, tc));
                    }
                }

                block
            }

            ChatItem::Tool {
                timestamp,
                tool_name,
                stdout,
                stderr,
                msg,
            } => {
                let mut extra = Vec::new();
                if let Some(name) = tool_name {
                    extra.push(format!("Tool: {name}"));
                }
                if !stdout.is_empty() {
                    extra.push(format!("Stdout: {} chars", stdout.chars().count()));
                }
                if !stderr.is_empty() {
                    extra.push(format!("Stderr: {} chars", stderr.chars().count()));
                }

                let tooltip_lines = match msg {
                    Some(m) => message_tooltip_lines(timestamp, m, &extra),
                    None => {
                        let mut lines = vec![
                            format!("Time: {timestamp}"),
                            "Status: Executing".to_string(),
                        ];
                        lines.extend(extra);
                        lines
                    }
                };

                let header_label = match tool_name {
                    Some(name) => format!("{} {name}", ToolRegistry::tool_icon(name)),
                    None => "🛠 tool".to_string(),
                };

                let mut block = div()
                    .id(("chat-item", ix))
                    .w_full()
                    .pl_3()
                    .border_l_2()
                    .border_color(rgb(COLOR_TOOL))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_xs()
                    .tooltip(meta_tooltip(tooltip_lines))
                    .child(
                        div()
                            .font_semibold()
                            .text_color(rgb(COLOR_TOOL))
                            .child(header_label),
                    );

                if !stdout.is_empty() {
                    block = block.child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("▸ stdout"),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().foreground)
                                    .child(stdout.clone()),
                            ),
                    );
                }
                if !stderr.is_empty() {
                    block = block.child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(rgb(COLOR_ERROR))
                                    .child("✖ stderr"),
                            )
                            .child(
                                div()
                                    .text_color(rgb(COLOR_ERROR))
                                    .child(stderr.clone()),
                            ),
                    );
                }
                if let Some(resp) = msg.as_ref().and_then(|m| m.content.as_ref())
                    && !resp.is_empty()
                {
                    block = block.child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("↩ result"),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(resp.clone()),
                            ),
                    );
                }

                block
            }

            ChatItem::Harness { timestamp, msg } => {
                let text = msg.content.clone().unwrap_or_default();
                let tooltip_lines = message_tooltip_lines(timestamp, msg, &[]);

                div()
                    .id(("chat-item", ix))
                    .w_full()
                    .text_xs()
                    .text_color(rgb(COLOR_HARNESS))
                    .tooltip(meta_tooltip(tooltip_lines))
                    .child(format!("⚡ {text}"))
            }
        }
    }
}

impl Render for ChatApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cfg = AppConfig::config();
        let username = cfg.tui.username.clone();
        let provider_name = ProviderRegistry::current().name();
        let provider_id = cfg.model.provider;
        let model_name = cfg.model.name;
        let reasoning_level = cfg.model.reasoning;
        let (prompt_tokens, completion_tokens, total_tokens) = self.total_token_usage();
        let (status_symbol, status_label, status_color) = self.status_indicator();

        let status_text = if self.is_cancelling {
            "Stopping...".to_string()
        } else {
            self.status.to_string()
        };
        let has_streaming =
            !self.streaming_reasoning.is_empty() || !self.streaming_content.is_empty();

        let mut chat_feed = div()
            .id("chat-scroll")
            .flex_1()
            .w_full()
            .track_scroll(&self.scroll_handle)
            .overflow_y_scrollbar()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .font_family("monospace")
            .children(
                self.items
                    .iter()
                    .enumerate()
                    .map(|(ix, item)| self.render_item(ix, item, &username, cx)),
            );

        if has_streaming {
            let mut stream_block = div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .text_sm()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .font_semibold()
                        .text_color(rgb(COLOR_AGENT))
                        .child("✦ Mia")
                        .child(Spinner::new()),
                );

            if !self.streaming_reasoning.is_empty() {
                stream_block = stream_block.child(
                    div()
                        .pl_3()
                        .border_l_2()
                        .border_color(rgb(COLOR_AGENT_BORDER))
                        .flex()
                        .flex_col()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            div()
                                .font_semibold()
                                .text_color(rgb(COLOR_THINKING))
                                .child("💭 reasoning"),
                        )
                        .child(self.streaming_reasoning.clone()),
                );
            }
            if !self.streaming_content.is_empty() {
                stream_block = stream_block.child(
                    div()
                        .pl_3()
                        .text_color(cx.theme().foreground)
                        .child(self.streaming_content.clone()),
                );
            }
            chat_feed = chat_feed.child(stream_block);
        }

        if let Some(req) = &self.pending_permission {
            chat_feed = chat_feed.child(
                div()
                    .w_full()
                    .p_2()
                    .border_1()
                    .border_color(rgb(COLOR_TOOL))
                    .bg(cx.theme().secondary)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(COLOR_TOOL))
                            .child(format!("⚠ Permission Required — {}", req.header)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .child(req.content.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                Button::new("perm-allow")
                                    .primary()
                                    .label("✓ Allow")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.respond_permission(true, cx);
                                    })),
                            )
                            .child(
                                Button::new("perm-deny")
                                    .danger()
                                    .label("✕ Deny")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.respond_permission(false, cx);
                                    })),
                            ),
                    ),
            );
        }

        if !status_text.is_empty() {
            chat_feed = chat_feed.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(COLOR_HARNESS))
                    .child(Spinner::new())
                    .child(status_text),
            );
        }

        let action_button = if self.is_running {
            let stop_label = if self.is_cancelling {
                "⏳ Stopping..."
            } else {
                "■ Stop"
            };
            Button::new("stop")
                .danger()
                .label(stop_label)
                .on_click(cx.listener(|this, _, _, cx| this.stop_agent(cx)))
        } else {
            Button::new("send")
                .primary()
                .label("➤ Send")
                .on_click(cx.listener(|this, _, window, cx| this.submit_prompt(window, cx)))
        };

        let input_bar = div()
            .w_full()
            .px_3()
            .pt_2()
            .pb_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(div().flex_1().child(Input::new(&self.input)))
            .child(action_button);

        let status_indicator_el = if self.is_running {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .font_semibold()
                .text_color(status_color)
                .child(Spinner::new())
                .child(status_label)
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .font_semibold()
                .text_color(status_color)
                .child(status_symbol)
                .child(status_label)
        };

        let status_bar = div()
            .w_full()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .font_family("monospace")
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(status_indicator_el)
                    .child(format!(
                        "| ⇅ {prompt_tokens} in / {completion_tokens} out ({total_tokens} total)"
                    )),
            )
            .child(format!(
                "☁ {provider_name} ({provider_id}) | 🧠 {model_name} | ⚡ {reasoning_level}"
            ));

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(cx.theme().background)
            .child(chat_feed)
            .child(input_bar)
            .child(status_bar)
    }
}

pub async fn run() -> Result<()> {
    let rt_handle = TokioHandle::current();

    application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let rt = rt_handle.clone();
            open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| ChatApp::new(rt, window, cx))
            })
            .expect("Failed to open window");
        });

    Ok(())
}