use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::Local;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use log::{trace, warn};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    config::AppConfig,
    providers::{
        Completion, FunctionCall, Message, MessageTime, PartialMessage, PartialMessageCallback,
        Role, Status, StatusCallback, TokenUsage, ToolCall,
    },
};

/// An OpenAI API compatible chat completion request handler
///
/// Can be used as required by any provider who uses an OpenAI compatible API
pub async fn chat_completion(
    client: Client,
    request_url: String,
    payload: serde_json::Value,
    stream: bool,
    cancel: &CancellationToken,
    on_status_update: &dyn StatusCallback,
    on_partial_message: &dyn PartialMessageCallback,
) -> Result<Completion> {
    let completion_start_time = Local::now();

    // Cancellation can be made while waiting for response header
    let response = tokio::select! {
        res = client.post(request_url).json(&payload).send() => {
            res.context("Failed to send streaming chat completion request")?
        },
        _ = cancel.cancelled() => {
            return Ok(Completion::Cancelled);
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Ok(Completion::RateLimited);
        }

        let json = response.json::<Value>().await?;
        anyhow::bail!(
            "API request failed ({}):\n{}",
            status,
            json["error"]["message"]
        );
    }

    on_status_update(Status::Thinking);

    if !stream {
        // Cancellation can be made during json parsing
        let content = tokio::select! {
            res = response.json::<serde_json::Value>() => {
                res.context("Failed to read response body")?
            },
            _ = cancel.cancelled() => {
                return Ok(Completion::Cancelled);
            }
        };

        trace!("Response Content: {:?}", content);

        // Decode the message into a Message struct and return it
        let message: Message = serde_json::from_value(content["choices"][0]["message"].clone())
            .context("Failed to decode assistant message")?;

        // Decode the usage as option
        let usage = serde_json::from_value::<TokenUsage>(content["usage"].clone()).ok();

        let message = Message {
            model: Some(AppConfig::config().model.name),
            usage,
            time: Some(MessageTime::Range(completion_start_time, Local::now())),
            ..message
        };

        return Ok(Completion::Completed(message));
    }

    // Define some variables to accumulate the streamed data
    let mut full_content = String::new();
    let mut full_reasoning = String::new();
    let mut tool_calls_map: HashMap<usize, ToolCall> = HashMap::new();
    let mut usage: Option<TokenUsage> = None;

    // Get the eventstream
    let mut event_stream = response.bytes_stream().eventsource();

    // Keep track of the chunk index
    let mut reasoning_chunk_index = -1;
    let mut content_chunk_index = -1;

    // Loop until the whole response has been received
    loop {
        // Check for cancellation before processing
        let event = tokio::select! {
            event = event_stream.next() => event,
            _ = cancel.cancelled() => return Ok(Completion::Cancelled),
        };

        // Break if event is None
        let Some(event) = event else {
            break;
        };

        let event = event.context("Failed to read stream event")?;
        let data = event.data.as_str();

        trace!("SSE: {:?}", data);

        // If "[DONE]" is received that means the stream is done, break out of the stream loop
        if data == "[DONE]" {
            break;
        }

        // If the data could not be parsed as json, skip processing
        let Ok(chunk_json) = serde_json::from_str::<Value>(data) else {
            warn!("Could not parse streamed data as JSON: {:?}", data);
            continue;
        };

        if chunk_json["usage"].is_object()
            && let Ok(u) = serde_json::from_value::<TokenUsage>(chunk_json["usage"].clone())
        {
            usage = Some(u);
        }

        // Get the delta section of the streamed data
        let delta = &chunk_json["choices"][0]["delta"];

        // If there is some reasoning data then append it to the full reasoning
        // and do any processing necessary
        if let Some(reasoning) = delta["reasoning"].as_str().filter(|s| !s.is_empty()) {
            reasoning_chunk_index += 1;

            let reasoning = if reasoning_chunk_index == 0 {
                on_status_update(Status::Thinking);
                reasoning.trim_start_matches('\n')
            } else {
                reasoning
            };

            full_reasoning.push_str(reasoning);

            on_partial_message(PartialMessage {
                role: Role::Assistant,
                reasoning_chunk_index,
                reasoning: Some(reasoning.to_string()),
                content_chunk_index,
                content: None,
            });
        }

        // If there is some content then append it to the full content
        // and do any processing necessary
        if let Some(content) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            content_chunk_index += 1;

            let content = if content_chunk_index == 0 {
                on_status_update(Status::Typing);
                content.trim_start_matches('\n')
            } else {
                content
            };

            full_content.push_str(content);

            on_partial_message(PartialMessage {
                role: Role::Assistant,
                reasoning_chunk_index,
                reasoning: None,
                content_chunk_index,
                content: Some(content.to_string()),
            });
        }

        // If there are any tool calls then accumulate it
        if let Some(tc_deltas) = delta["tool_calls"].as_array() {
            on_status_update(Status::GeneratingToolCalls);
            for tc_delta in tc_deltas {
                let index = tc_delta["index"].as_u64().unwrap_or(0) as usize;
                let entry = tool_calls_map.entry(index).or_insert_with(|| ToolCall {
                    id: String::new(),
                    type_field: "function".to_string(),
                    function: FunctionCall {
                        name: String::new(),
                        arguments: String::new(),
                    },
                });

                if let Some(id) = tc_delta["id"].as_str() {
                    entry.id.push_str(id);
                }
                if let Some(name) = tc_delta["function"]["name"].as_str() {
                    entry.function.name.push_str(name);
                }
                if let Some(args) = tc_delta["function"]["arguments"].as_str() {
                    entry.function.arguments.push_str(args);
                }
            }
        }
    }

    // After streaming is finished assemble the tool calls
    let full_tool_calls = if tool_calls_map.is_empty() {
        None
    } else {
        let mut sort_buffer: Vec<(usize, ToolCall)> = tool_calls_map.into_iter().collect();
        sort_buffer.sort_by_key(|(i, _)| *i);
        Some(sort_buffer.into_iter().map(|(_, tc)| tc).collect())
    };

    let message = Message {
        role: Role::Assistant,
        model: Some(AppConfig::config().model.name),
        reasoning: if full_reasoning.is_empty() {
            None
        } else {
            Some(full_reasoning)
        },
        content: if full_content.is_empty() {
            None
        } else {
            Some(full_content)
        },
        tool_calls: full_tool_calls,
        tool_call_id: None,
        usage,
        time: Some(MessageTime::Range(completion_start_time, Local::now())),
    };

    Ok(Completion::Completed(message))
}
