use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use chrono::Local;
use log::{trace, warn};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::time::{interval, sleep};
use tokio_util::sync::CancellationToken;

use crate::agent_tools::{
    PermissionClass, PermissionPrompt, ToolContext, ToolRegistry, ToolStatus,
};
use crate::config::AppConfig;
use crate::providers::{
    Completion, History, Message, MessageImage, MessageTime, PartialMessage, ProviderRegistry, Role,
    Status,
};

/// A handle to the agent's thread.
///
/// Can be used to cancel execution and to queue prompts into the running turn.
#[derive(Debug, Clone)]
pub struct AgentHandle {
    pub tx: UnboundedSender<AgentEvent>,
    pub cancel: CancellationToken,
    /// Prompts queued while a turn is running.
    ///
    /// These are drained by `run_agent` and injected into the running turn's
    /// history as user messages instead of starting a new turn.
    queued_prompts: Arc<Mutex<VecDeque<String>>>,
}

pub struct PermissionRequest {
    pub permission_prompt: PermissionPrompt,
    pub response: oneshot::Sender<bool>,
}

/// An event sent from the agent's thread to any receiver
pub enum AgentEvent {
    AssistantMessage(Message),
    PartialAssistantMessage(PartialMessage),
    AssistantStatusUpdate(Status),
    ToolResponseMessage(Message),
    ToolOutput(Message),
    PartialToolOutput(String),
    HarnessMessage(String),
    UserMessage(Message),
    AttachmentMessage(Message),
    TitleUpdate(String),
    PermissionRequest(PermissionRequest),
    TurnFinished(Message, History),
}

impl AgentHandle {
    /// Create an agent handle and an event receiver.
    ///
    /// The agent handle needs to be passed to the `agent_loop::run_agent` when calling it.
    /// The event reciever will receive agent events from the agent while it is running.
    pub fn new() -> (Self, UnboundedReceiver<AgentEvent>) {
        let (tx, rx) = mpsc::unbounded_channel::<AgentEvent>();
        let cancel = CancellationToken::new();

        trace!("Agent handle created");

        (
            AgentHandle {
                tx,
                cancel,
                queued_prompts: Arc::new(Mutex::new(VecDeque::new())),
            },
            rx,
        )
    }

    /// Queue a prompt to be injected into the currently running turn.
    ///
    /// The queued prompt does not start a new turn. `run_agent` drains the
    /// queue at the next safe point and appends the prompt to the running
    /// turn's history as a user message.
    pub fn queue_prompt(&self, prompt: impl Into<String>) {
        self.queued_prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(prompt.into());

        trace!("Prompt queued");
    }

    /// Drain all queued prompts in FIFO order.
    pub fn drain_queued_prompts(&self) -> Vec<String> {
        let mut queue = self.queued_prompts.lock().unwrap_or_else(|e| e.into_inner());
        queue.drain(..).collect()
    }

    /// Discard all queued prompts.
    pub fn clear_queued_prompts(&self) {
        let mut queue = self.queued_prompts.lock().unwrap_or_else(|e| e.into_inner());
        queue.clear();
    }

    /// Number of prompts currently waiting to be injected.
    pub fn queued_prompt_count(&self) -> usize {
        self.queued_prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn assistant_msg(&self, msg: &Message) {
        self.tx
            .send(AgentEvent::AssistantMessage(msg.clone()))
            .unwrap();

        trace!("Assistant message sent");
    }

    fn partial_assistant_msg(&self, msg: PartialMessage) {
        self.tx
            .send(AgentEvent::PartialAssistantMessage(msg))
            .unwrap();

        // trace!("Partial assistant message sent")
    }

    fn assistant_status_update(&self, status: Status) {
        self.tx
            .send(AgentEvent::AssistantStatusUpdate(status))
            .unwrap();

        trace!("Assistant status update sent ({})", status);
    }

    fn tool_response_msg(&self, msg: &Message) {
        self.tx
            .send(AgentEvent::ToolResponseMessage(msg.clone()))
            .unwrap();

        trace!("Tool call response message sent");
    }

    fn harness_msg(&self, content: impl ToString) {
        self.tx
            .send(AgentEvent::HarnessMessage(content.to_string()))
            .unwrap();

        trace!("Harness message sent ({})", content.to_string());
    }

    pub async fn ask_permission(&self, prompt: PermissionPrompt) -> bool {
        let (respond, rx) = oneshot::channel();
        let sent = self
            .tx
            .send(AgentEvent::PermissionRequest(PermissionRequest {
                permission_prompt: prompt,
                response: respond,
            }));

        if sent.is_err() {
            return false;
        }

        rx.await.unwrap_or(false)
    }

    fn partial_tool_output(&self, output: String) {
        self.tx.send(AgentEvent::PartialToolOutput(output)).unwrap();

        trace!("Partial tool output sent");
    }

    fn tool_output(&self, msg: &Message) {
        self.tx.send(AgentEvent::ToolOutput(msg.clone())).unwrap();

        trace!("Tool output sent");
    }

    fn user_msg(&self, msg: &Message) {
        self.tx.send(AgentEvent::UserMessage(msg.clone())).unwrap();

        trace!("Queued user message injected");
    }

    fn attachment_msg(&self, msg: &Message) {
        self.tx
            .send(AgentEvent::AttachmentMessage(msg.clone()))
            .unwrap();

        trace!("Attachment message sent");
    }

    fn turn_finished(&self, msg: &Message, history: History) {
        self.tx
            .send(AgentEvent::TurnFinished(msg.clone(), history))
            .unwrap();

        trace!("Agent turn finished");
    }
}

const MAX_TRIES: u32 = 10;

/// Append every queued prompt to the history as a user message and notify the UI.
///
/// Returns `true` if at least one prompt was injected.
fn inject_queued_prompts(handle: &AgentHandle, history: &mut History) -> bool {
    let queued = handle.drain_queued_prompts();
    if queued.is_empty() {
        return false;
    }

    for prompt in queued {
        let msg = Message::new_user_message(prompt);
        handle.user_msg(&msg);
        history.add_message(msg);
    }

    true
}

/// Takes in a message history that includes the next prompt from the user and returns
/// a new history that includes the assistant's response and any tools calls processed.
/// `tools` lists the permission classes of tools offered to the model for this run.
pub async fn run_agent(
    history: History,
    session_id: &str,
    stream: bool,
    tools: &[PermissionClass],
    handle: AgentHandle,
) -> Result<()> {
    // Take note of the turn start time
    let turn_start_time = Local::now();

    // Make history mutable
    let mut history = history;

    // Limit how many turns can happen per second for better readablility
    let mut interval = interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Max number of iterations is configurable
    // All activity happens in an iteration limited loop
    'agent_iteration: for iterations in 1..=AppConfig::config().agent.max_iterations {
        // Check if the request is cancelled
        if handle.cancel.is_cancelled() {
            break 'agent_iteration;
        }

        // The speed limiter
        interval.tick().await;

        // Initially mark the assistant as waiting
        handle.assistant_status_update(Status::Waiting);

        // Send a message if the agent does a lot of iterations
        if iterations >= 3
            && (iterations % 10 == 0
                || iterations == 3
                || iterations == AppConfig::config().agent.max_iterations)
        {
            let hmsg = format!(
                "🔁 Iteration {}/{}",
                iterations,
                AppConfig::config().agent.max_iterations
            );
            handle.harness_msg(&hmsg);
            history.add_message(Message::new_harness_message(hmsg));
        }

        // Completion calling happens within a retry loop
        let mut assistant_msg_mut: Option<Message> = None;
        'retry_loop: for tries in 1..=MAX_TRIES {
            // Inject any prompts queued by the UI while this turn is running
            inject_queued_prompts(&handle, &mut history);

            handle.assistant_status_update(Status::Waiting);
            match ProviderRegistry::current()
                .completion(
                    &AppConfig::config().model.name,
                    &AppConfig::config().model.reasoning,
                    &history,
                    session_id,
                    stream,
                    tools,
                    &handle.cancel,
                    &|status: Status| handle.assistant_status_update(status),
                    &|msg: PartialMessage| handle.partial_assistant_msg(msg),
                )
                .await
            {
                Ok(completion) => match completion {
                    Completion::Completed(msg) => {
                        assistant_msg_mut = Some(msg);
                        break 'retry_loop;
                    }
                    Completion::Cancelled => {
                        handle.harness_msg("Assistant turn cancelled.");
                        history
                            .add_message(Message::new_harness_message("Assistant turn cancelled."));
                        handle.assistant_status_update(Status::Empty);
                        break 'agent_iteration;
                    }
                    Completion::RateLimited => {
                        let exp_delay = 5 * 2_u64.saturating_pow(tries);
                        let capped_delay = exp_delay.min(60);
                        let wait_time = rand::random_range(1..=capped_delay);
                        let hmsg = format!("Rate limited, retrying in {wait_time}s ({tries}/10)");
                        handle.harness_msg(&hmsg);
                        history.add_message(Message::new_harness_message(hmsg));
                        for to_wait in (1..=wait_time).rev() {
                            handle.assistant_status_update(Status::WaitingOutRateLimit(
                                to_wait, tries, MAX_TRIES,
                            ));
                            sleep(Duration::from_secs(1)).await;
                        }
                        continue 'retry_loop;
                    }
                },
                Err(err) => {
                    let hmsg = format!("Assistant returned error:\n\t{err}");
                    handle.harness_msg(&hmsg);
                    history.add_message(Message::new_harness_message(hmsg));
                    handle.assistant_status_update(Status::Empty);
                    break 'agent_iteration;
                }
            };
        }

        let Some(assistant_msg) = assistant_msg_mut else {
            handle.harness_msg("Exhausted all retries due to rate limits.");
            history.add_message(Message::new_harness_message(
                "Exhausted all retries due to rate limits.",
            ));
            handle.assistant_status_update(Status::Empty);
            break 'agent_iteration;
        };

        // Forward the assistant's message and also append it to history
        handle.assistant_msg(&assistant_msg);
        history.add_message(assistant_msg.clone());

        // If the assistant requested tool calls then do the tool calls
        // Append the result of the tool calls to the history and continue the loop
        if let Some(tool_calls) = assistant_msg.tool_calls {
            handle.assistant_status_update(Status::CallingTools);
            // Images attached by the tool calls in this assistant message are
            // collected here and injected after all tool responses.
            let mut pending_images: Vec<MessageImage> = Vec::new();
            let mut attachment_notes: Vec<String> = Vec::new();
            for tool_call in tool_calls {
                let tool_name = tool_call.function.name.clone();
                let tool_args = tool_call.function.arguments.clone();
                let mut ctx = ToolContext::with_callbacks(
                    &handle,
                    session_id,
                    Arc::new({
                        let handle = handle.clone();
                        move |output| handle.partial_tool_output(output)
                    }),
                    Box::new(|message: &Message| {
                        handle.tool_output(message);
                        history.add_message(message.to_owned());
                    }),
                );
                // The output callback borrows the history, so drop the context
                // before touching the history again below.
                let tc_start_time = Local::now();
                let call_result = tokio::select! {
                    result = ToolRegistry::call(
                        &mut ctx,
                        &tool_name,
                        &tool_args
                    ) => {
                        Some(result)
                    }
                    _ = handle.cancel.cancelled() => {
                        None
                    }
                };
                let tool_images = ctx.take_images();
                drop(ctx);

                let (status, payload) = match call_result {
                    Some(result) => result,
                    None => {
                        // Even if the tool call is cancelled generate a tool response message so that
                        // every tool call has a corresponding tool response message
                        let tool_call_cancelled_message = Message::new_tool_call_response_message(
                            tool_call.id.clone(),
                            "Assistant turn cancelled during tool call.".to_string(),
                            MessageTime::Range(tc_start_time, Local::now()),
                        );
                        handle.tool_response_msg(&tool_call_cancelled_message);
                        history.add_message(tool_call_cancelled_message);

                        handle.harness_msg("Assistant turn cancelled during tool call.");
                        history.add_message(Message::new_harness_message(
                            "Assistant turn cancelled during tool call.",
                        ));
                        handle.assistant_status_update(Status::Empty);
                        break 'agent_iteration;
                    }
                };
                match &status {
                    ToolStatus::Success => trace!("Tool {tool_name} succeeded"),
                    ToolStatus::Error(reason) => {
                        warn!("Tool {tool_name} failed: {reason}");
                    }
                    ToolStatus::Denied => warn!("Tool {tool_name} denied by user"),
                }
                let tc_response = Message::new_tool_call_response_message(
                    tool_call.id.clone(),
                    payload.to_string(),
                    MessageTime::Range(tc_start_time, Local::now()),
                );
                handle.tool_response_msg(&tc_response);
                history.add_message(tc_response);

                if matches!(&status, ToolStatus::Success) && !tool_images.is_empty() {
                    pending_images.extend(tool_images);
                    attachment_notes.push(format!(
                        "`{tool_name}` (tool call id `{}`)",
                        tool_call.id
                    ));
                }
            }
            // Inject attached images as a single message after all tool
            // responses so every tool call stays paired with its response.
            if !pending_images.is_empty() {
                let note = format!(
                    "Attached {} image(s) from tool call(s): {}.",
                    pending_images.len(),
                    attachment_notes.join(", ")
                );
                let attachment_message =
                    Message::new_image_attachment_message(pending_images, note);
                handle.attachment_msg(&attachment_message);
                history.add_message(attachment_message);
            }
            continue 'agent_iteration;
        }

        // If the assistant did not request any more tool calls the turn is about
        // to end. If a prompt was queued in the meantime, inject it into this
        // turn and keep going instead of ending the turn.
        if iterations < AppConfig::config().agent.max_iterations
            && inject_queued_prompts(&handle, &mut history)
        {
            continue 'agent_iteration;
        }

        // Clear the status and break the loop
        handle.assistant_status_update(Status::Empty);
        break;
    }

    // End the turn
    handle.assistant_status_update(Status::Empty);
    let turn_end_message = Message {
        role: Role::Marker,
        model: None,
        content: Some("EOT".to_string()), // End of Turn
        reasoning: None,
        images: Vec::new(),
        tool_calls: None,
        tool_call_id: None,
        usage: None,
        cost: None,
        time: Some(MessageTime::Range(turn_start_time, Local::now())),
    };
    history.add_message(turn_end_message.clone());
    handle.turn_finished(&turn_end_message, history);

    Ok(())
}