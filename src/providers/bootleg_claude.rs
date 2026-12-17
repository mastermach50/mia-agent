// Created by Mia (deepseek/deepseek-v4.1-flash-1214) — the BootlegClaude
// provider: instead of the Anthropic API it drives claude.ai in a Chrome tab
// over the Chrome DevTools Protocol, using the web chat as the model backend.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use log::{debug, trace, warn};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

use crate::{
    agent_tools::ToolRegistry,
    providers::{
        Completion, FunctionCall, History, Message, Model, PartialMessage, PartialMessageCallback,
        Provider, Role, Status, StatusCallback, ToolCall,
    },
};

mod cdp;

use self::cdp::{CLAUDE_NEW_URL, CdpClient};

/// Only one completion can drive the Chrome tab at a time. The TUI spawns
/// session-title generation in parallel with the agent loop, and both would
/// otherwise type into the same tab simultaneously.
static SESSION_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

const READY_TIMEOUT: Duration = Duration::from_secs(90);
const SEND_START_TIMEOUT: Duration = Duration::from_secs(20);
const RESPONSE_TIMEOUT_DEFAULT: Duration = Duration::from_secs(900);
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Short message text used when the prompt is attached as a file and the
/// composer editor is empty.
const ATTACHMENT_INSTRUCTION: &str = "The attached file is this turn's complete prompt. Read it fully, follow its instructions, and reply now with the assistant's message only.";
/// Prompts under these limits are pasted straight into the composer; larger
/// ones are uploaded as a file attachment because claude.ai's editor silently
/// truncates large documents (roughly 320 paragraphs / ~16k chars).
const INLINE_PROMPT_LIMIT: usize = 8_000;
const INLINE_LINE_LIMIT: usize = 240;
const PROMPT_FILE_NAME: &str = "mia-prompt.md";
const PROMPT_FILE_STEM: &str = "mia-prompt";
const FILE_INPUT_SELECTOR: &str = "input[data-testid=\"file-upload\"], input[type=\"file\"]";

/// A model offered by the claude.ai model picker.
struct WebModel {
    /// Provider model id (matches the `data-model-id` attribute on claude.ai).
    id: &'static str,
    /// Human readable name for the UI.
    name: &'static str,
    /// `data-model-id` attribute value in the claude.ai model picker.
    web_id: &'static str,
    /// Name shown in the model picker; also used for aria-label matching.
    label: &'static str,
    context: u64,
    max_output_tokens: u64,
}

const WEB_MODELS: &[WebModel] = &[
    WebModel {
        id: "claude-sonnet-5-5",
        name: "Claude Sonnet 5.5",
        web_id: "claude-sonnet-5-5",
        label: "Sonnet 5.5",
        context: 200_000,
        max_output_tokens: 64_000,
    },
    WebModel {
        id: "claude-opus-5-5",
        name: "Claude Opus 5.5",
        web_id: "claude-opus-5-5",
        label: "Opus 5.5",
        context: 200_000,
        max_output_tokens: 64_000,
    },
    WebModel {
        id: "claude-haiku-5-5",
        name: "Claude Haiku 5.5",
        web_id: "claude-haiku-5-5",
        label: "Haiku 5.5",
        context: 200_000,
        max_output_tokens: 64_000,
    },
    WebModel {
        id: "claude-fable-5-2",
        name: "Claude Fable 5.2",
        web_id: "claude-fable-5-2",
        label: "Fable 5.2",
        context: 200_000,
        max_output_tokens: 64_000,
    },
];

/// BootlegClaude: talks to claude.ai through the web chat UI in Chrome.
#[derive(Debug)]
pub struct BootlegClaude;

#[async_trait::async_trait]
impl Provider for BootlegClaude {
    fn id(&self) -> &'static str {
        "bootlegclaude"
    }

    fn name(&self) -> &'static str {
        "Bootleg Claude (claude.ai web)"
    }

    fn base_url(&self) -> &'static str {
        "https://claude.ai"
    }

    fn api_key_name(&self) -> &'static str {
        // No API key is used; this provider reads the claude.ai login from
        // its dedicated Chrome profile instead.
        "BOOTLEG_CLAUDE_CHROME"
    }

    fn is_available(&self) -> Result<(), String> {
        if cdp::find_chrome().is_some() {
            Ok(())
        } else {
            Err(
                "Google Chrome not found (install Chrome/Chromium or set BOOTLEG_CLAUDE_CHROME)"
                    .to_string(),
            )
        }
    }

    async fn models(&self) -> Result<Vec<Model>> {
        Ok(WEB_MODELS.iter().map(web_model_to_model).collect())
    }

    async fn model(&self, id: &str) -> Result<Option<Model>> {
        if let Some(web) = resolve_model(id) {
            return Ok(Some(web_model_to_model(web)));
        }
        // Accept any configured id (including "default") so the TUI can start;
        // completion() warns and keeps whatever model is selected in the web UI.
        Ok(Some(Model {
            id: id.to_string(),
            name: id.to_string(),
            context: 200_000,
            max_output_tokens: 64_000,
            vision_capable: true,
            pricing: None,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn completion(
        &self,
        model: &str,
        reasoning: &str,
        history: &History,
        session_id: &str,
        stream: bool,
        tools: bool,
        cancel: &CancellationToken,
        on_status_update: &dyn StatusCallback,
        on_partial_message: &dyn PartialMessageCallback,
    ) -> Result<Completion> {
        trace!(
            "BootlegClaude completion: model={model}, reasoning={reasoning}, session={session_id}, stream={stream}, tools={tools}"
        );

        let _guard = tokio::select! {
            guard = SESSION_LOCK.lock() => guard,
            _ = cancel.cancelled() => return Ok(Completion::Cancelled),
        };

        let prompt = build_prompt(history, tools);
        let http = cdp::http_client();
        let port = cdp::debug_port();
        on_status_update(Status::Waiting);

        // Launch/reuse Chrome and attach to a claude.ai tab.
        let mut client = tokio::select! {
            setup = async {
                cdp::ensure_chrome(&http, port).await?;
                let tab = cdp::find_or_create_claude_tab(&http, port).await?;
                CdpClient::connect(&tab.ws_url).await
            } => setup?,
            _ = cancel.cancelled() => return Ok(Completion::Cancelled),
        };

        // Remember the current document's time origin so we can tell when the
        // navigation to /new has committed (the old page may still be visible
        // for a moment and also contains a composer).
        let prev_origin: Option<f64> = eval_tolerant(&mut client, "performance.timeOrigin")
            .await
            .and_then(|v| v.as_f64());

        tokio::select! {
            res = tokio::time::timeout(
                Duration::from_secs(20),
                client.call("Page.navigate", json!({ "url": CLAUDE_NEW_URL })),
            ) => match res {
                Ok(Ok(nav)) => {
                    if let Some(err) = nav.get("errorText").and_then(Value::as_str) {
                        bail!("Failed to load {CLAUDE_NEW_URL}: {err}");
                    }
                }
                Ok(Err(err)) => {
                    return Err(err).context("Failed to navigate the BootlegClaude tab");
                }
                Err(_) => bail!("Timed out navigating the BootlegClaude tab to {CLAUDE_NEW_URL}"),
            },
            _ = cancel.cancelled() => return Ok(Completion::Cancelled),
        }

        // Wait for the claude.ai app to be ready, or detect the login wall.
        let ready_deadline = Instant::now() + READY_TIMEOUT;
        let mut last_info: Option<ReadyInfo> = None;
        let mut is_ready = false;
        while Instant::now() < ready_deadline {
            if cancel.is_cancelled() {
                return Ok(Completion::Cancelled);
            }
            if let Some(value) = eval_tolerant(&mut client, READY_JS).await
                && let Ok(info) = serde_json::from_value::<ReadyInfo>(value)
            {
                if is_login_href(&info.href) {
                    bail!(login_message());
                }
                let new_document = prev_origin
                    .map(|origin| (info.time_origin - origin).abs() > 1.0)
                    .unwrap_or(true);
                if new_document && info.ready == "complete" && info.has_input {
                    is_ready = true;
                    break;
                }
                last_info = Some(info);
            }
            tokio::select! {
                _ = sleep(Duration::from_millis(300)) => {}
                _ = cancel.cancelled() => return Ok(Completion::Cancelled),
            }
        }
        if !is_ready {
            let href = last_info
                .as_ref()
                .map(|i| i.href.as_str())
                .unwrap_or("unknown");
            if is_login_href(href) {
                bail!(login_message());
            }
            let title = last_info
                .as_ref()
                .map(|i| i.title.as_str())
                .unwrap_or("unknown");
            bail!(
                "BootlegClaude: claude.ai did not become ready within {}s (page: {title} at {href})",
                READY_TIMEOUT.as_secs()
            );
        }

        // Inject the page-side helper (composer fill/send, model picker,
        // response scraping and clipboard hook).
        if eval_with_cancel(&mut client, PAGE_HELPER, cancel)
            .await?
            .is_none()
        {
            return Ok(Completion::Cancelled);
        }

        // Best-effort model selection in the web UI.
        match resolve_model(model) {
            Some(web) => {
                let selection_js = format!(
                    "window.__mia.selectModel({}, {})",
                    js_string(web.web_id),
                    js_string(web.label)
                );
                match eval_with_cancel(&mut client, &selection_js, cancel).await? {
                    None => return Ok(Completion::Cancelled),
                    Some(Value::String(status)) => {
                        if status == "ALREADY" || status.starts_with("SELECTED") {
                            debug!("BootlegClaude model selection: {status}");
                        } else {
                            warn!(
                                "BootlegClaude: could not select model '{model}' in the claude.ai UI ({status}); using the current web selection."
                            );
                            let _ =
                                tokio::time::timeout(Duration::from_secs(5), client.press_escape())
                                    .await;
                        }
                    }
                    Some(other) => {
                        warn!("BootlegClaude: unexpected model selection response: {other}");
                    }
                }
            }
            None => {
                if model == "default" || model.is_empty() {
                    debug!("BootlegClaude: keeping the model selected in the claude.ai UI");
                } else {
                    warn!(
                        "BootlegClaude: unknown model id '{model}'; keeping the model selected in the claude.ai UI"
                    );
                }
            }
        }

        // Clear any draft claude.ai restored: draft text and "Pasted text"
        // attachments survive navigation to /new.
        match clear_draft(&mut client, cancel).await? {
            StepOutcome::Done => {}
            StepOutcome::Cancelled => return Ok(Completion::Cancelled),
        }

        // Baseline assistant message count (0 on a fresh /new chat).
        let mut count_before = 0usize;
        for _ in 0..10 {
            if let Some(state) = fetch_state(&mut client).await {
                count_before = state.count;
                break;
            }
            sleep(Duration::from_millis(150)).await;
        }

        // Insert the prompt. claude.ai turns long pastes into "Pasted text"
        // attachments on its own (the editor has hard document limits), so the
        // page helper uses a synthetic paste event.
        match insert_prompt(&mut client, &prompt, cancel).await? {
            StepOutcome::Done => {}
            StepOutcome::Cancelled => return Ok(Completion::Cancelled),
        }

        // Wait until the send button becomes enabled.
        let mut send_enabled = false;
        for _ in 0..30 {
            if cancel.is_cancelled() {
                return Ok(Completion::Cancelled);
            }
            match poll_state(&mut client, cancel).await {
                Poll::Cancelled => return Ok(Completion::Cancelled),
                Poll::State(state) => {
                    if state.send_disabled == Some(false) {
                        send_enabled = true;
                        break;
                    }
                }
                Poll::Retry => {}
            }
            tokio::select! {
                _ = sleep(POLL_INTERVAL) => {}
                _ = cancel.cancelled() => return Ok(Completion::Cancelled),
            }
        }

        // Submit the message (click the send button, else fall back to Enter).
        let mut send_method = "none";
        if send_enabled {
            match eval_with_cancel(&mut client, "window.__mia.send()", cancel).await? {
                None => return Ok(Completion::Cancelled),
                Some(Value::String(result)) if result == "clicked" => send_method = "button",
                _ => {}
            }
        }
        if send_method == "none" {
            if eval_with_cancel(&mut client, "window.__mia.focus()", cancel)
                .await?
                .is_none()
            {
                return Ok(Completion::Cancelled);
            }
            tokio::select! {
                res = tokio::time::timeout(Duration::from_secs(10), client.press_enter()) => {
                    res.map_err(|_| anyhow!("Timed out pressing Enter in the claude.ai composer"))??;
                }
                _ = cancel.cancelled() => return Ok(Completion::Cancelled),
            }
            send_method = "enter-key";
        }

        // Wait until claude.ai has accepted the message.
        let submit_deadline = Instant::now() + SEND_START_TIMEOUT;
        let mut submitted = false;
        while Instant::now() < submit_deadline {
            match poll_state(&mut client, cancel).await {
                Poll::Cancelled => return Ok(Completion::Cancelled),
                Poll::State(state) => {
                    if is_login_href(&state.href) {
                        bail!(login_message());
                    }
                    if state.count > count_before
                        || state.stop
                        || state.input_len == 0
                        || state.href.contains("/chat/")
                    {
                        submitted = true;
                        break;
                    }
                }
                Poll::Retry => {}
            }
            tokio::select! {
                _ = sleep(POLL_INTERVAL) => {}
                _ = cancel.cancelled() => return Ok(Completion::Cancelled),
            }
        }
        if !submitted {
            let snippet = page_snippet(&mut client).await;
            bail!(
                "BootlegClaude: claude.ai did not accept the message (send method: {send_method}). Page text: {snippet}"
            );
        }

        // Wait for the reply to finish streaming.
        let timeout = response_timeout();
        let response_deadline = Instant::now() + timeout;
        let mut next_error_check = Instant::now() + Duration::from_secs(20);
        let mut started = false;
        let mut dom_text = String::new();
        let mut content_chunk_index: i64 = -1;

        loop {
            if cancel.is_cancelled() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    client.evaluate("window.__mia.stop()"),
                )
                .await;
                return Ok(Completion::Cancelled);
            }
            if Instant::now() >= response_deadline {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    client.evaluate("window.__mia.stop()"),
                )
                .await;
                bail!(
                    "BootlegClaude: timed out after {}s waiting for the claude.ai response",
                    timeout.as_secs()
                );
            }

            match poll_state(&mut client, cancel).await {
                Poll::Cancelled => return Ok(Completion::Cancelled),
                Poll::Retry => {}
                Poll::State(state) => {
                    if is_login_href(&state.href) {
                        bail!(login_message());
                    }

                    if state.count > count_before {
                        if !started {
                            started = true;
                            on_status_update(Status::Thinking);
                        }

                        // Mirror the streamed reply into the UI using the
                        // rendered text in the DOM.
                        if stream && state.text != dom_text {
                            if state.text.starts_with(&dom_text)
                                && state.text.len() > dom_text.len()
                            {
                                let delta = state.text[dom_text.len()..].to_string();
                                content_chunk_index += 1;
                                on_status_update(Status::Typing);
                                on_partial_message(PartialMessage {
                                    role: Role::Assistant,
                                    reasoning_chunk_index: -1,
                                    reasoning: None,
                                    content_chunk_index,
                                    content: Some(delta),
                                });
                            }
                            dom_text = state.text.clone();
                        }

                        let still_streaming = state.stop || state.streaming.unwrap_or(false);
                        if !still_streaming {
                            let raw_reply = extract_final_reply(&mut client, &state).await?;
                            let (content, tool_calls) = split_tool_calls(&raw_reply);
                            if content.is_none() && tool_calls.is_none() {
                                bail!("BootlegClaude: claude.ai returned an empty reply");
                            }
                            let message = Message {
                                role: Role::Assistant,
                                model: Some(model.to_string()),
                                reasoning: None,
                                content,
                                tool_calls,
                                tool_call_id: None,
                                usage: None,
                            };
                            return Ok(Completion::Completed(message));
                        }
                    } else if Instant::now() >= next_error_check {
                        next_error_check = Instant::now() + Duration::from_secs(5);
                        let snippet = page_snippet(&mut client).await;
                        let lower = snippet.to_ascii_lowercase();
                        let limit_hit = [
                            "usage limit",
                            "message limit",
                            "reached your",
                            "out of messages",
                            "limit reached",
                            "too many messages",
                        ]
                        .iter()
                        .any(|needle| lower.contains(needle));
                        if limit_hit {
                            bail!("BootlegClaude: claude.ai refused the message: {snippet}");
                        }
                    }
                }
            }

            tokio::select! {
                _ = sleep(POLL_INTERVAL) => {}
                _ = cancel.cancelled() => {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        client.evaluate("window.__mia.stop()"),
                    )
                    .await;
                    return Ok(Completion::Cancelled);
                }
            }
        }
    }
}

fn web_model_to_model(web: &WebModel) -> Model {
    Model {
        id: web.id.to_string(),
        name: web.name.to_string(),
        context: web.context,
        max_output_tokens: web.max_output_tokens,
        vision_capable: true,
        pricing: None,
    }
}

fn normalize_model_id(id: &str) -> String {
    id.trim()
        .to_ascii_lowercase()
        .replace('.', "-")
        .replace('_', "-")
}

/// Resolve a configured model id (or alias like "sonnet") to a web model.
fn resolve_model(id: &str) -> Option<&'static WebModel> {
    let normalized = normalize_model_id(id);
    let trimmed = normalized.strip_prefix("claude-").unwrap_or(&normalized);
    WEB_MODELS.iter().find(|web| {
        let mid = normalize_model_id(web.id);
        let short = mid.strip_prefix("claude-").unwrap_or(&mid);
        trimmed == short || trimmed == short.split('-').next().unwrap_or(short)
    })
}

fn response_timeout() -> Duration {
    std::env::var("BOOTLEG_CLAUDE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .map(Duration::from_secs)
        .unwrap_or(RESPONSE_TIMEOUT_DEFAULT)
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn is_login_href(href: &str) -> bool {
    href.contains("claude.ai/login")
        || href.contains("accounts.google.com")
        || href.contains("claude.ai/oauth")
        || href.contains("claude.ai/magic-link")
}

fn login_message() -> String {
    format!(
        "BootlegClaude is not signed in to claude.ai. Sign in inside the Chrome window using the BootlegClaude profile ({}), then retry.",
        cdp::profile_dir().display()
    )
}

// ---------------------------------------------------------------------------
// Prompt building and tool-call parsing
// ---------------------------------------------------------------------------

/// Assemble the single claude.ai user message from the agent history.
///
/// The web chat has no system prompt or tool API of its own, so the system
/// prompt, tool schemas, tool protocol and full transcript are folded into
/// one message.
fn build_prompt(history: &History, tools: bool) -> String {
    let messages = history.clean_messages();

    let mut system_sections: Vec<String> = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    for message in &messages {
        match message.role {
            Role::System => {
                if let Some(content) = &message.content
                    && !content.trim().is_empty()
                {
                    system_sections.push(content.trim().to_string());
                }
            }
            Role::Assistant => {
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        tool_names.insert(call.id.clone(), call.function.name.clone());
                    }
                }
            }
            _ => {}
        }
    }

    let mut transcript = String::new();
    for message in &messages {
        match message.role {
            Role::System => {}
            Role::User => {
                transcript.push_str("\n## User\n");
                transcript.push_str(message.content.as_deref().unwrap_or("").trim());
                transcript.push('\n');
            }
            Role::Assistant => {
                transcript.push_str("\n## Assistant\n");
                if let Some(content) = message
                    .content
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    transcript.push_str(content);
                    transcript.push('\n');
                }
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        let arguments: Value = serde_json::from_str(&call.function.arguments)
                            .unwrap_or_else(|_| json!({}));
                        let payload = json!({
                            "name": call.function.name,
                            "arguments": arguments,
                        });
                        transcript.push_str(&format!("<tool_call>{payload}</tool_call>\n"));
                    }
                }
            }
            Role::Tool => {
                let call_id = message.tool_call_id.as_deref().unwrap_or("");
                let tool_name = tool_names
                    .get(call_id)
                    .map(String::as_str)
                    .unwrap_or("unknown_tool");
                transcript.push_str(&format!("\n## Tool Result ({tool_name})\n"));
                transcript.push_str(message.content.as_deref().unwrap_or("").trim());
                transcript.push('\n');
            }
            _ => {}
        }
    }

    let mut prompt = String::new();
    prompt.push_str("# MIA AGENT BRIDGE\n");
    prompt.push_str(indoc::indoc! {r#"
        You are the model backend of "mia-agent", a local personal AI agent harness.
        This message is a machine-generated conversation transcript; the harness (a program), not a human, reads your replies.
        Answer the latest entry in the transcript as the assistant, following the System Instructions below as your system prompt.
        Reply with the assistant's message only, in Markdown. Do not mention this bridge or the transcript format.
    "#});
    prompt.push('\n');

    if tools {
        prompt.push_str(indoc::indoc! {r#"
            # Tool Use Protocol
            The harness executes tools on your behalf. To call a tool, emit a block with EXACTLY this format:

            <tool_call>{"name": "<tool_name>", "arguments": { ...json object matching the tool schema... }}</tool_call>

            Rules:
            - "arguments" must be a JSON object that satisfies the tool's parameters schema.
            - You may emit several <tool_call> blocks in a single reply to call multiple tools.
            - Text outside the blocks is shown to the user as your reply.
            - Never invent tool output or pretend a tool ran. Emit the tool call(s) and stop; the harness will execute them and append a Tool Result entry for your next turn.
            - If no tool is needed, just reply normally.
        "#});
        prompt.push('\n');
    }

    if !system_sections.is_empty() {
        prompt.push_str("# System Instructions\n");
        for section in &system_sections {
            prompt.push_str(section);
            prompt.push('\n');
        }
        prompt.push('\n');
    }

    if tools {
        let schema = ToolRegistry::schema();
        prompt.push_str("# Available Tools\n");
        prompt.push_str(
            "JSON Schema definitions of the tools you can call with <tool_call> blocks:\n",
        );
        prompt.push_str(
            &serde_json::to_string_pretty(&schema).unwrap_or_else(|_| schema.to_string()),
        );
        prompt.push_str("\n\n");
    }

    prompt.push_str("# Conversation Transcript\n");
    prompt.push_str(transcript.trim_start_matches('\n'));
    prompt.push_str("\n# Your Reply\nRespond now as the assistant to the latest entry above.");

    prompt
}

/// Split a reply into visible content and `<tool_call>` blocks.
fn split_tool_calls(text: &str) -> (Option<String>, Option<Vec<ToolCall>>) {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";

    // Byte offsets are identical because to_ascii_lowercase preserves length.
    let lowered = text.to_ascii_lowercase();
    let mut content = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut pos = 0usize;

    while let Some(rel_start) = lowered[pos..].find(OPEN) {
        let start = pos + rel_start;
        content.push_str(&text[pos..start]);
        let inner_start = start + OPEN.len();
        let Some(rel_end) = lowered[inner_start..].find(CLOSE) else {
            content.push_str(&text[start..]);
            pos = text.len();
            break;
        };
        let inner_end = inner_start + rel_end;
        let inner = text[inner_start..inner_end].trim();
        match parse_tool_call_json(inner) {
            Some(call) => tool_calls.push(call),
            None => {
                // Not a valid tool call: keep the raw block as visible content.
                content.push_str(&text[start..inner_end + CLOSE.len()]);
            }
        }
        pos = inner_end + CLOSE.len();
    }
    if pos < text.len() {
        content.push_str(&text[pos..]);
    }

    if tool_calls.is_empty() {
        let trimmed = text.trim();
        let content = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        return (content, None);
    }

    // Drop leftover code-fence marker lines around the stripped tool calls.
    let cleaned = content
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !(trimmed.starts_with("```")
                && trimmed.len() <= 24
                && !trimmed.contains(' ')
                && !trimmed[3..].contains('`'))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let cleaned = cleaned.trim();
    let content = if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    };

    (content, Some(tool_calls))
}

fn parse_tool_call_json(raw: &str) -> Option<ToolCall> {
    let value: Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(_) => {
            // claude.ai's rendered/copied text substitutes typographic quotes
            // and spaces, which breaks JSON syntax. Normalise and retry.
            serde_json::from_str(&normalize_tool_json(raw)).ok()?
        }
    };
    let object = value.as_object()?;
    let name = object.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let arguments = match object.get("arguments") {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(Value::String(raw_args)) => {
            serde_json::from_str::<Value>(&normalize_tool_json(raw_args))
                .unwrap_or_else(|_| json!({}))
        }
        _ => json!({}),
    };
    let arguments = if arguments.is_object() {
        arguments
    } else {
        json!({})
    };
    Some(ToolCall {
        id: format!("bootleg_call_{}", uuid::Uuid::now_v7()),
        type_field: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: arguments.to_string(),
        },
    })
}

fn normalize_tool_json(raw: &str) -> String {
    raw.chars()
        .map(|ch| match ch {
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{2033}' => '"',
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{2032}' => '\'',
            '\u{00a0}' => ' ',
            other => other,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// CDP evaluation helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadyInfo {
    href: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    ready: String,
    #[serde(default)]
    has_input: bool,
    #[serde(default)]
    time_origin: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageState {
    #[serde(default)]
    href: String,
    #[serde(default)]
    input_len: usize,
    #[serde(default)]
    send_disabled: Option<bool>,
    #[serde(default)]
    stop: bool,
    #[serde(default)]
    count: usize,
    #[serde(default)]
    streaming: Option<bool>,
    #[serde(default)]
    text: String,
}

enum Poll {
    State(PageState),
    Retry,
    Cancelled,
}

/// Evaluate JS, aborting if the cancel token fires. `Ok(None)` = cancelled.
async fn eval_with_cancel(
    client: &mut CdpClient,
    expression: &str,
    cancel: &CancellationToken,
) -> Result<Option<Value>> {
    tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(30), client.evaluate(expression)) => match res {
            Ok(result) => result.map(Some),
            Err(_) => bail!("Timed out waiting for the claude.ai page to respond"),
        },
        _ = cancel.cancelled() => Ok(None),
    }
}

/// Evaluate JS, swallowing errors (used while the page is loading/navigating).
async fn eval_tolerant(client: &mut CdpClient, expression: &str) -> Option<Value> {
    match tokio::time::timeout(Duration::from_secs(8), client.evaluate(expression)).await {
        Ok(Ok(value)) => Some(value),
        _ => None,
    }
}

async fn fetch_state(client: &mut CdpClient) -> Option<PageState> {
    let value = eval_tolerant(client, "window.__mia.state()").await?;
    serde_json::from_value(value).ok()
}

async fn poll_state(client: &mut CdpClient, cancel: &CancellationToken) -> Poll {
    let result = tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(15), client.evaluate("window.__mia.state()")) => res,
        _ = cancel.cancelled() => return Poll::Cancelled,
    };
    match result {
        Ok(Ok(value)) => match serde_json::from_value::<PageState>(value) {
            Ok(state) => Poll::State(state),
            Err(_) => Poll::Retry,
        },
        _ => Poll::Retry,
    }
}

async fn page_snippet(client: &mut CdpClient) -> String {
    let raw = eval_tolerant(
        client,
        "(document.body && document.body.innerText || '').slice(0, 500)",
    )
    .await
    .and_then(|value| value.as_str().map(str::to_string))
    .unwrap_or_default();
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "(empty page)".to_string()
    } else {
        collapsed
    }
}

enum StepOutcome {
    Done,
    Cancelled,
}

/// Remove draft text and "Pasted text" attachments from the composer.
async fn clear_draft(client: &mut CdpClient, cancel: &CancellationToken) -> Result<StepOutcome> {
    for _ in 0..12 {
        let result = match eval_with_cancel(client, "window.__mia.cleanup()", cancel).await? {
            Some(value) => value,
            None => return Ok(StepOutcome::Cancelled),
        };
        let attachments = result
            .get("attachments")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let input_len = result.get("inputLen").and_then(Value::as_u64).unwrap_or(0);
        if attachments == 0 && input_len == 0 {
            return Ok(StepOutcome::Done);
        }
        tokio::select! {
            _ = sleep(Duration::from_millis(250)) => {}
            _ = cancel.cancelled() => return Ok(StepOutcome::Cancelled),
        }
    }
    bail!("BootlegClaude: could not clear the claude.ai draft (text or pasted-text attachments)")
}

/// Insert the prompt into the composer.
///
/// Small prompts are pasted straight into the editor. Larger ones are uploaded
/// as a file attachment because claude.ai's editor silently truncates large
/// documents (around 320 paragraphs / ~16k chars); claude.ai's own
/// "paste becomes an attachment" heuristic is unreliable, so a real file
/// upload is used for those.
async fn insert_prompt(
    client: &mut CdpClient,
    prompt: &str,
    cancel: &CancellationToken,
) -> Result<StepOutcome> {
    let chars = prompt.chars().count();
    let lines = prompt.lines().count();
    let inline_safe = chars <= INLINE_PROMPT_LIMIT && lines <= INLINE_LINE_LIMIT;

    if inline_safe {
        // Dispatch the paste. claude.ai may still be busy after navigation /
        // draft restoration, so retry if nothing registers.
        let mut landed: Option<PageState> = None;
        for attempt in 0..3 {
            let paste_js = format!("window.__mia.fill({})", js_string(prompt));
            match eval_with_cancel(client, &paste_js, cancel).await? {
                Some(result) => {
                    if result.get("ok").and_then(Value::as_bool) != Some(true) {
                        bail!(
                            "BootlegClaude: failed to paste the prompt into the claude.ai composer: {result}"
                        );
                    }
                }
                None => return Ok(StepOutcome::Cancelled),
            }

            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline {
                match poll_state(client, cancel).await {
                    Poll::Cancelled => return Ok(StepOutcome::Cancelled),
                    Poll::Retry => {}
                    Poll::State(state) => {
                        if state.input_len > 0 {
                            landed = Some(state);
                            break;
                        }
                    }
                }
                tokio::select! {
                    _ = sleep(POLL_INTERVAL) => {}
                    _ = cancel.cancelled() => return Ok(StepOutcome::Cancelled),
                }
            }
            if landed.is_some() {
                break;
            }
            debug!(
                "BootlegClaude: pasted prompt did not register (attempt {}), retrying",
                attempt + 1
            );
            match clear_draft(client, cancel).await? {
                StepOutcome::Done => {}
                StepOutcome::Cancelled => return Ok(StepOutcome::Cancelled),
            }
        }

        if landed.is_some() {
            // Verify the composer did not silently truncate the text. If it
            // did, fall back to uploading the prompt as a file attachment.
            let matches_js = format!("window.__mia.matches({})", js_string(prompt));
            let matched = match eval_with_cancel(client, &matches_js, cancel).await? {
                Some(value) => value.as_bool().unwrap_or(false),
                None => return Ok(StepOutcome::Cancelled),
            };
            if matched {
                return Ok(StepOutcome::Done);
            }
            debug!(
                "BootlegClaude: inline prompt did not match (composer truncation); falling back to a file attachment"
            );
            match clear_draft(client, cancel).await? {
                StepOutcome::Done => {}
                StepOutcome::Cancelled => return Ok(StepOutcome::Cancelled),
            }
        }
    }

    upload_prompt_file(client, prompt, cancel).await
}

/// Upload the prompt as a `.md` file attachment through claude.ai's hidden file
/// input and then type a short instruction as the message text.
async fn upload_prompt_file(
    client: &mut CdpClient,
    prompt: &str,
    cancel: &CancellationToken,
) -> Result<StepOutcome> {
    let dir = cdp::prompt_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    let path = dir.join(PROMPT_FILE_NAME);
    std::fs::write(&path, prompt)
        .with_context(|| format!("Failed to write the prompt file {}", path.display()))?;
    let file_path = path.to_string_lossy().to_string();
    let files = [file_path];

    tokio::select! {
        res = tokio::time::timeout(
            Duration::from_secs(10),
            client.set_file_input(FILE_INPUT_SELECTOR, &files),
        ) => {
            res.map_err(|_| anyhow!("Timed out setting the prompt file on claude.ai's upload input"))??;
        }
        _ = cancel.cancelled() => return Ok(StepOutcome::Cancelled),
    }

    // Wait until claude.ai shows the uploaded file as an attachment chip.
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut uploaded = false;
    while Instant::now() < deadline {
        match eval_with_cancel(client, "window.__mia.attachmentLabels()", cancel).await? {
            Some(Value::Array(labels)) => {
                if labels
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|label| label.contains(PROMPT_FILE_STEM))
                {
                    uploaded = true;
                    break;
                }
            }
            Some(_) => {}
            None => return Ok(StepOutcome::Cancelled),
        }
        tokio::select! {
            _ = sleep(POLL_INTERVAL) => {}
            _ = cancel.cancelled() => return Ok(StepOutcome::Cancelled),
        }
    }
    if !uploaded {
        bail!(
            "BootlegClaude: the uploaded prompt file did not appear as an attachment on claude.ai"
        );
    }

    // Give claude.ai a moment to finish processing the upload.
    tokio::select! {
        _ = sleep(Duration::from_millis(400)) => {}
        _ = cancel.cancelled() => return Ok(StepOutcome::Cancelled),
    }

    add_attachment_instruction(client, cancel).await
}

/// After the prompt was attached as a file the composer editor is empty; type
/// a short instruction as the message text.
async fn add_attachment_instruction(
    client: &mut CdpClient,
    cancel: &CancellationToken,
) -> Result<StepOutcome> {
    for attempt in 0..8 {
        let instr_js = format!("window.__mia.fill({})", js_string(ATTACHMENT_INSTRUCTION));
        match eval_with_cancel(client, &instr_js, cancel).await? {
            Some(_) => {}
            None => return Ok(StepOutcome::Cancelled),
        }
        for _ in 0..6 {
            match poll_state(client, cancel).await {
                Poll::Cancelled => return Ok(StepOutcome::Cancelled),
                Poll::State(state) if state.input_len > 0 => return Ok(StepOutcome::Done),
                _ => {}
            }
            tokio::select! {
                _ = sleep(POLL_INTERVAL) => {}
                _ = cancel.cancelled() => return Ok(StepOutcome::Cancelled),
            }
        }
        debug!(
            "BootlegClaude: instruction text did not land (attempt {}), retrying",
            attempt + 1
        );
        tokio::select! {
            _ = sleep(Duration::from_millis(300)) => {}
            _ = cancel.cancelled() => return Ok(StepOutcome::Cancelled),
        }
    }
    bail!("BootlegClaude: failed to add the instruction text for the attached prompt");
}

/// Extract the finished reply. Preferred source is the message's Copy button:
/// it writes the original Markdown through navigator.clipboard.writeText, which
/// the injected helper intercepts. Falls back to the rendered DOM text.
async fn extract_final_reply(client: &mut CdpClient, last_state: &PageState) -> Result<String> {
    for _ in 0..5 {
        let Some(click) = eval_tolerant(client, "window.__mia.copyLast()").await else {
            sleep(Duration::from_millis(250)).await;
            continue;
        };
        let ok = click.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if ok {
            let before = click.get("before").and_then(Value::as_u64).unwrap_or(0);
            for _ in 0..12 {
                sleep(Duration::from_millis(100)).await;
                let copies = eval_tolerant(client, "window.__mia.state().copies")
                    .await
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                if copies > before
                    && let Some(Value::String(text)) =
                        eval_tolerant(client, "window.__mia.lastCopy()").await
                {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Ok(trimmed.to_string());
                    }
                }
            }
        }
        sleep(Duration::from_millis(200)).await;
    }

    if let Some(text) = Some(last_state.text.trim()).filter(|t| !t.is_empty()) {
        return Ok(text.to_string());
    }
    if let Some(value) = eval_tolerant(client, "window.__mia.state()").await
        && let Ok(state) = serde_json::from_value::<PageState>(value)
    {
        let text = state.text.trim();
        if !text.is_empty() {
            return Ok(text.to_string());
        }
    }

    bail!("BootlegClaude: the claude.ai reply finished but no text could be extracted")
}

// ---------------------------------------------------------------------------
// Page-side JavaScript
// ---------------------------------------------------------------------------

/// Compact readiness probe used before the main helper is injected.
const READY_JS: &str = r#"
(() => ({
  href: location.href,
  title: document.title,
  ready: document.readyState,
  hasInput: !!document.querySelector('#box[contenteditable="true"], div.ProseMirror[contenteditable="true"], [data-testid="chat-input"], div[contenteditable="true"]'),
  timeOrigin: performance.timeOrigin,
}))()
"#;

/// Page helper injected into the claude.ai tab. All selectors are fallback
/// chains because claude.ai's markup changes from time to time.
const PAGE_HELPER: &str = r##"
(() => {
  if (window.__mia && window.__mia.version === 3) return 'ok';

  const SEL = {
    input: [
      '#box[contenteditable="true"]',
      'div.ProseMirror[contenteditable="true"]',
      '[data-testid="chat-input"]',
      '[aria-label="Write your prompt to Claude"][contenteditable="true"]',
      'div[role="textbox"][contenteditable="true"]',
      'div[contenteditable="true"]',
    ],
    send: [
      '[data-testid="chat-input-send"]',
      'button[aria-label="Send message"]',
      'button[aria-label="Send Message"]',
      'button[data-testid="send-button"]',
    ],
    stop: [
      '[data-testid="chat-input-stop"]',
      'button[aria-label="Stop response"]',
      'button[data-testid="stop-button"]',
      'button[aria-label*="Stop" i]',
    ],
    assistant: [
      '[data-testid="assistant-message"]',
      '.font-claude-response',
      '.font-claude-message',
    ],
    copy: [
      '[data-testid="action-bar-copy"]',
      'button[aria-label="Copy"]',
    ],
    modelButton: [
      '[data-testid="model-selector-dropdown"]',
    ],
    menuItem: '[role="menuitemradio"], [role="menuitem"], [role="option"]',
  };

  const first = (selectors) => {
    for (const selector of selectors) {
      const el = document.querySelector(selector);
      if (el) return el;
    }
    return null;
  };

  const allAssistant = () => {
    for (const selector of SEL.assistant) {
      const els = Array.from(document.querySelectorAll(selector));
      if (els.length) return els;
    }
    return [];
  };

  const norm = (text) => String(text == null ? '' : text).replace(/\u00a0/g, ' ');

  const mia = {
    version: 3,
    copies: [],

    findInput() { return first(SEL.input); },
    findSend() { return first(SEL.send); },
    findStop() { return first(SEL.stop); },

    lastAssistant() {
      const els = allAssistant();
      return els.length ? els[els.length - 1] : null;
    },

    replyText(el) {
      if (!el) return '';
      const target = el.querySelector('[data-reply-words="true"]')
        || el.querySelector('.standard-markdown')
        || el.querySelector('.prose')
        || el;
      return norm(target.innerText || '');
    },

    state() {
      const input = mia.findInput();
      const send = mia.findSend();
      const stop = mia.findStop();
      const el = mia.lastAssistant();
      const count = allAssistant().length;
      let streaming = null;
      if (el) {
        const attr = el.getAttribute('data-is-streaming');
        streaming = attr === null ? null : attr === 'true';
      }
      return {
        href: location.href,
        title: document.title,
        ready: document.readyState,
        hasInput: !!input,
        inputText: input ? norm(input.innerText || '') : null,
        inputLen: input ? norm(input.innerText || '').trim().length : 0,
        sendDisabled: send ? !!send.disabled : null,
        stop: !!stop,
        count: count,
        streaming: streaming,
        text: mia.replyText(el),
        copies: mia.copies.length,
        attachments: document.querySelectorAll('[data-cds-attachment-remove], button[aria-label^="Remove Pasted text"]').length,
      };
    },

    focus() {
      const el = mia.findInput();
      if (!el) return 'NO_INPUT';
      el.focus();
      return 'focused';
    },

    cleanup() {
      const attachmentButtons = () => Array.from(document.querySelectorAll('[data-cds-attachment-remove], button[aria-label^="Remove Pasted text"]'));
      const buttons = attachmentButtons();
      for (const btn of buttons) {
        try { btn.click(); } catch (e) {}
      }
      const el = mia.findInput();
      let clearedText = false;
      if (el && norm(el.innerText || '').trim().length > 0) {
        el.focus();
        try {
          const selection = window.getSelection();
          const range = document.createRange();
          range.selectNodeContents(el);
          selection.removeAllRanges();
          selection.addRange(range);
          document.execCommand('delete', false);
          clearedText = true;
        } catch (e) {}
      }
      return {
        removed: buttons.length,
        clearedText: clearedText,
        attachments: attachmentButtons().length,
        inputLen: el ? norm(el.innerText || '').trim().length : 0,
      };
    },

    attachmentLabels() {
      return Array.from(document.querySelectorAll('[data-cds-attachment-remove]'))
        .map((btn) => (btn.getAttribute('aria-label') || '').replace(/^Remove\s+/, ''));
    },

    // Synthetic paste: short prompts land in the editor as text, long ones are
    // converted by claude.ai itself into a "Pasted text" attachment.
    fill(text) {
      const el = mia.findInput();
      if (!el) return { ok: false, error: 'no-input' };
      el.focus();
      try {
        const selection = window.getSelection();
        const range = document.createRange();
        range.selectNodeContents(el);
        selection.removeAllRanges();
        selection.addRange(range);
        document.execCommand('delete', false);
      } catch (e) {}
      try {
        const dt = new DataTransfer();
        dt.setData('text/plain', text);
        el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
      } catch (e) {
        return { ok: false, error: String(e) };
      }
      return { ok: true };
    },

    matches(text) {
      const el = mia.findInput();
      if (!el) return false;
      const normalize = (value) => String(value == null ? '' : value).replace(/\s+/g, '');
      return normalize(el.innerText) === normalize(text);
    },

    send() {
      const btn = mia.findSend();
      if (btn && !btn.disabled) { btn.click(); return 'clicked'; }
      return 'no-button';
    },

    stop() {
      const btn = mia.findStop();
      if (btn) { btn.click(); return 'stopped'; }
      return 'no-stop';
    },

    async selectModel(modelId, label) {
      const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
      const btn = first(SEL.modelButton);
      if (!btn) return 'NO_SELECTOR';
      const aria = (btn.getAttribute('aria-label') || '') + ' ' + (btn.innerText || '');
      if (label && aria.toLowerCase().includes(String(label).toLowerCase())) return 'ALREADY';
      btn.click();
      const items = () => Array.from(document.querySelectorAll(SEL.menuItem));
      const byId = () => items().find((el) => modelId && el.getAttribute('data-model-id') === modelId) || null;
      const byLabel = () => {
        if (!label) return null;
        const wanted = String(label).toLowerCase();
        return items().find((el) => {
          const text = (el.innerText || '').trim().toLowerCase();
          if (!(text === wanted || text.startsWith(wanted + '\n') || text.startsWith(wanted + ' |'))) return false;
          return !/upgrade/i.test(el.innerText || '');
        }) || null;
      };
      let target = null;
      for (let i = 0; i < 24; i++) {
        await sleep(150);
        target = byId() || byLabel();
        if (target) break;
        if (i === 6) {
          const more = items().find((el) => /more models/i.test(el.innerText || ''));
          if (more) more.click();
        }
      }
      if (!target) {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        return 'NOT_FOUND';
      }
      const txt = (target.innerText || '').trim().replace(/\n+/g, ' | ');
      if (/upgrade/i.test(txt)) {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        return 'LOCKED: ' + txt;
      }
      target.click();
      await sleep(800);
      return 'SELECTED: ' + txt;
    },

    copyLast() {
      const el = mia.lastAssistant();
      if (!el) return { ok: false, error: 'no-message' };
      let btn = null;
      for (const selector of SEL.copy) {
        btn = el.querySelector(selector);
        if (btn) break;
      }
      if (!btn) return { ok: false, error: 'no-copy-button' };
      const before = mia.copies.length;
      btn.click();
      return { ok: true, before: before };
    },

    lastCopy() {
      return mia.copies.length ? mia.copies[mia.copies.length - 1] : null;
    },
  };

  // Intercept clipboard writes so the Copy button's original Markdown lands
  // in mia.copies (the OS clipboard is still written through the original).
  try {
    const clip = navigator.clipboard;
    if (clip && clip.writeText) {
      const original = clip.writeText.bind(clip);
      clip.writeText = function (text) {
        try { mia.copies.push(String(text)); } catch (e) {}
        try { return Promise.resolve(original(String(text))).catch(() => {}); } catch (e) { return Promise.resolve(); }
      };
    }
  } catch (e) {}

  window.__mia = mia;
  return 'ok';
})()
"##;

#[cfg(test)]
mod tests {
    use super::*;

    /// Initialise the process-wide registries once (safe across tests).
    fn init_globals() {
        static TOOLS: std::sync::Once = std::sync::Once::new();
        static REGISTRY: std::sync::Once = std::sync::Once::new();
        TOOLS.call_once(ToolRegistry::init);
        REGISTRY.call_once(crate::providers::ProviderRegistry::init);
    }

    #[test]
    fn resolves_model_ids_and_aliases() {
        assert_eq!(
            resolve_model("claude-sonnet-5-5").map(|m| m.id),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(
            resolve_model("claude-sonnet-5.5").map(|m| m.id),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(
            resolve_model("sonnet").map(|m| m.id),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(
            resolve_model("haiku").map(|m| m.id),
            Some("claude-haiku-5-5")
        );
        assert!(resolve_model("default").is_none());
        assert!(resolve_model("claude-unknown").is_none());
    }

    #[test]
    fn splits_tool_calls_from_content() {
        let reply = "Let me check the time.\n<tool_call>{\"name\": \"datetime\", \"arguments\": {\"timezone\": \"UTC\"}}</tool_call>\nDone.";
        let (content, calls) = split_tool_calls(reply);
        assert_eq!(content.as_deref(), Some("Let me check the time.\n\nDone."));
        let calls = calls.expect("expected tool calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "datetime");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["timezone"], "UTC");
        assert!(calls[0].id.starts_with("bootleg_call_"));
    }

    #[test]
    fn splits_tool_calls_inside_code_fence() {
        let reply = "```xml\n<tool_call>{\"name\": \"exec_shell\", \"arguments\": {\"command\": \"ls\"}}</tool_call>\n```";
        let (content, calls) = split_tool_calls(reply);
        assert!(content.is_none(), "content was {content:?}");
        let calls = calls.expect("expected tool calls");
        assert_eq!(calls[0].function.name, "exec_shell");
    }

    #[test]
    fn parses_tool_calls_with_typographic_quotes() {
        // claude.ai's Copy button turns straight quotes into typographic ones.
        let reply = "Let me check.\n<tool_call>{\u{201c}name\u{201d}: \u{201c}exec_shell\u{201d}, \u{201c}arguments\u{201d}: {\u{201c}command\u{201d}: \u{201c}echo hi\u{201d}}}</tool_call>";
        let (content, calls) = split_tool_calls(reply);
        assert_eq!(content.as_deref(), Some("Let me check."));
        let calls = calls.expect("expected tool calls");
        assert_eq!(calls[0].function.name, "exec_shell");
        let args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["command"], "echo hi");
    }

    #[test]
    fn keeps_invalid_tool_calls_as_content() {
        let reply = "Here: <tool_call>not json</tool_call>";
        let (content, calls) = split_tool_calls(reply);
        assert_eq!(
            content.as_deref(),
            Some("Here: <tool_call>not json</tool_call>")
        );
        assert!(calls.is_none());
    }

    #[test]
    fn plain_text_is_untouched() {
        let (content, calls) = split_tool_calls("  hello world  ");
        assert_eq!(content.as_deref(), Some("hello world"));
        assert!(calls.is_none());
    }

    #[test]
    fn build_prompt_includes_system_and_transcript() {
        let mut history = History::new();
        history.set_system_prompt("You are Mia.".to_string());
        history.add_message(Message::new_user_message("Hi there"));
        history.add_message(Message {
            role: Role::Assistant,
            model: None,
            reasoning: None,
            content: Some("Calling a tool".to_string()),
            tool_calls: Some(vec![ToolCall {
                id: "call_1".to_string(),
                type_field: "function".to_string(),
                function: FunctionCall {
                    name: "datetime".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            tool_call_id: None,
            usage: None,
        });
        history.add_message(Message::new_tool_call_response_message(
            "call_1",
            "{\"time\":\"now\"}",
        ));
        history.add_message(Message::new_harness_message("ignored harness note"));

        let prompt = build_prompt(&history, false);
        assert!(prompt.contains("# System Instructions"));
        assert!(prompt.contains("You are Mia."));
        assert!(prompt.contains("## User\nHi there"));
        assert!(prompt.contains("## Assistant\nCalling a tool"));
        assert!(prompt.contains("<tool_call>"));
        assert!(prompt.contains("## Tool Result (datetime)"));
        assert!(prompt.contains("{\"time\":\"now\"}"));
        assert!(!prompt.contains("ignored harness note"));
        assert!(!prompt.contains("# Tool Use Protocol"));
    }

    #[tokio::test]
    #[ignore = "drives a real Chrome tab at claude.ai and consumes a message"]
    async fn live_completion() {
        let _ = crate::config::AppConfig::init_env();
        let mut history = History::new();
        history.set_system_prompt("You are a test harness. Always reply in uppercase.".to_string());
        history.add_message(Message::new_user_message(
            "Reply with exactly the word BANANA",
        ));

        let provider = BootlegClaude;
        let completion = provider
            .completion(
                "claude-sonnet-5-5",
                "medium",
                &history,
                "test_session",
                true,
                false,
                &CancellationToken::new(),
                &|status: Status| println!("STATUS: {status}"),
                &|partial: PartialMessage| {
                    if let Some(content) = partial.content {
                        print!("{content}");
                    }
                },
            )
            .await
            .unwrap();

        match completion {
            Completion::Completed(message) => {
                println!("\nFINAL: {:?}", message);
                let content = message.content.unwrap_or_default();
                assert!(
                    content.to_uppercase().contains("BANANA"),
                    "unexpected reply: {content}"
                );
            }
            _ => panic!("expected a completed message"),
        }
    }

    #[tokio::test]
    #[ignore = "drives a real Chrome tab at claude.ai and consumes a message"]
    async fn live_full_prompt() {
        let _ = crate::config::AppConfig::init_env();
        init_globals();

        let system_prompt = crate::system_prompt::tui_system_prompt(None).unwrap();
        println!("system prompt: {} chars", system_prompt.len());
        let mut history = History::new();
        history.set_system_prompt(system_prompt);
        history.add_message(Message::new_user_message(
            "Reply with exactly the single word: PINEAPPLE",
        ));

        let provider = BootlegClaude;
        let completion = provider
            .completion(
                "claude-sonnet-5-5",
                "medium",
                &history,
                "test_session",
                true,
                true,
                &CancellationToken::new(),
                &|status: Status| println!("STATUS: {status}"),
                &|partial: PartialMessage| {
                    if let Some(content) = partial.content {
                        print!("{content}");
                    }
                },
            )
            .await
            .unwrap();

        match completion {
            Completion::Completed(message) => {
                println!("\nFINAL: {:?}", message);
                let content = message.content.clone().unwrap_or_default();
                assert!(
                    content.to_uppercase().contains("PINEAPPLE"),
                    "unexpected reply: {content}"
                );
            }
            _ => panic!("expected a completed message"),
        }
    }

    #[tokio::test]
    #[ignore = "drives a real Chrome tab at claude.ai and consumes messages"]
    async fn live_tool_roundtrip() {
        let _ = crate::config::AppConfig::init_env();
        init_globals();
        let provider = BootlegClaude;

        let mut history = History::new();
        history.set_system_prompt(
            "You are the backend of mia-agent. Call tools with <tool_call> blocks when needed. After receiving a Tool Result, answer the user's question using it."
                .to_string(),
        );
        history.add_message(Message::new_user_message(
            "What is the current time? Use the datetime tool.",
        ));

        let first = provider
            .completion(
                "claude-sonnet-5-5",
                "medium",
                &history,
                "test_session",
                false,
                true,
                &CancellationToken::new(),
                &|_: Status| {},
                &|_: PartialMessage| {},
            )
            .await
            .unwrap();
        let Completion::Completed(assistant) = first else {
            panic!("expected a completed message");
        };
        let calls = assistant.tool_calls.clone().expect("expected tool calls");
        assert_eq!(calls[0].function.name, "datetime");
        history.add_message(assistant);
        history.add_message(Message::new_tool_call_response_message(
            calls[0].id.clone(),
            "{\"status\": \"success\", \"time\": \"2026-12-17T01:30:00+05:30\"}",
        ));

        let second = provider
            .completion(
                "claude-sonnet-5-5",
                "medium",
                &history,
                "test_session",
                false,
                true,
                &CancellationToken::new(),
                &|_: Status| {},
                &|_: PartialMessage| {},
            )
            .await
            .unwrap();
        let Completion::Completed(final_msg) = second else {
            panic!("expected a completed message");
        };
        println!("FINAL: {:?}", final_msg);
        let text = final_msg.content.unwrap_or_default();
        assert!(
            text.contains("01:30") || text.contains("1:30"),
            "unexpected final reply: {text}"
        );
    }

    #[tokio::test]
    #[ignore = "drives a real Chrome tab at claude.ai and consumes a message"]
    async fn live_tool_call() {
        let _ = crate::config::AppConfig::init_env();
        init_globals();

        let mut history = History::new();
        history.set_system_prompt(
            "You are the model backend of mia-agent. To answer any question about the current time you MUST call the `datetime` tool using the <tool_call> protocol; never answer directly."
                .to_string(),
        );
        history.add_message(Message::new_user_message(
            "What is the current time? Use the datetime tool.",
        ));

        let provider = BootlegClaude;
        let completion = provider
            .completion(
                "claude-sonnet-5-5",
                "medium",
                &history,
                "test_session",
                false,
                true,
                &CancellationToken::new(),
                &|_: Status| {},
                &|_: PartialMessage| {},
            )
            .await
            .unwrap();

        match completion {
            Completion::Completed(message) => {
                println!("FINAL: {:?}", message);
                let calls = message.tool_calls.expect("expected tool calls");
                assert_eq!(calls[0].function.name, "datetime");
                let _: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
            }
            _ => panic!("expected a completed message"),
        }
    }
}
