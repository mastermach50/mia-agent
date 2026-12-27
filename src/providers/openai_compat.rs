use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::Local;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use log::{trace, warn};
use reqwest::{Client, StatusCode};
use rust_decimal::{Decimal, prelude::FromPrimitive};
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

    // The response header was received and it is success so set the status to
    // thinking
    on_status_update(Status::Thinking);

    // ---
    // Everything till here is common to all APIs
    // ---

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

        let message_data = &content["choices"][0]["message"];

        let message = Message {
            role: Role::Assistant,
            model: content["model"].as_str().map(String::from),
            reasoning: parse_reasoning(&message_data),
            content: parse_content(&message_data),
            images: Vec::new(),
            tool_calls: parse_tool_calls(&message_data),
            tool_call_id: None,
            usage: parse_usage(&content),
            cost: parse_cost(&content),
            time: Some(MessageTime::Range(completion_start_time, Local::now())),
        };

        return Ok(Completion::Completed(message));
    }

    // Define some variables to accumulate the streamed data
    let mut full_content = String::new();
    let mut full_reasoning = String::new();
    let mut tool_calls_map: HashMap<usize, ToolCall> = HashMap::new();
    let mut usage: Option<TokenUsage> = None;
    let mut cost: Option<Decimal> = None;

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

        if let Some(u) = parse_usage(&chunk_json) {
            usage = Some(u);
        }
        
        if let Some(c) = parse_cost(&chunk_json) {
            cost = Some(c);
        }

        // Skip chunks without choices (e.g. the usage-only final chunk)
        let Some(delta) = chunk_json["choices"]
            .as_array()
            .and_then(|choices| choices.first())
            .map(|choice| &choice["delta"])
        else {
            continue;
        };

        // If there is some reasoning data then append it to the full reasoning
        // and do any processing necessary
        if let Some(reasoning) = parse_reasoning(delta) {
            reasoning_chunk_index += 1;

            let reasoning = if reasoning_chunk_index == 0 {
                on_status_update(Status::Thinking);
                reasoning.trim_start_matches('\n').to_string()
            } else {
                reasoning
            };

            full_reasoning.push_str(&reasoning);

            on_partial_message(PartialMessage {
                role: Role::Assistant,
                reasoning_chunk_index,
                reasoning: Some(reasoning),
                content_chunk_index,
                content: None,
            });
        }

        // If there is some content then append it to the full content
        // and do any processing necessary
        if let Some(content) = parse_content(delta) {
            content_chunk_index += 1;

            let content = if content_chunk_index == 0 {
                on_status_update(Status::Typing);
                content.trim_start_matches('\n').to_string()
            } else {
                content
            };

            full_content.push_str(&content);

            on_partial_message(PartialMessage {
                role: Role::Assistant,
                reasoning_chunk_index,
                reasoning: None,
                content_chunk_index,
                content: Some(content),
            });
        }

        // If there are any tool calls then accumulate it
        if parse_tool_call_deltas(delta, &mut tool_calls_map) {
            on_status_update(Status::GeneratingToolCalls);
        }
    }

    let message = Message {
        role: Role::Assistant,
        model: Some(AppConfig::config().model.name),
        reasoning: (!full_reasoning.is_empty()).then_some(full_reasoning),
        content: (!full_content.is_empty()).then_some(full_content),
        images: Vec::new(),
        tool_calls: collect_tool_calls(tool_calls_map),
        tool_call_id: None,
        usage,
        cost,
        time: Some(MessageTime::Range(completion_start_time, Local::now())),
    };

    Ok(Completion::Completed(message))
}

fn parse_reasoning(message_data: &Value) -> Option<String> {
    if let Some(reasoning) = message_data["reasoning"].as_str()
        && !reasoning.is_empty()
    {
        Some(reasoning.to_string())
    } else if let Some(reasoning) = message_data["reasoning_content"].as_str()
        && !reasoning.is_empty()
    {
        Some(reasoning.to_string())
    } else {
        None
    }
}

fn parse_content(message_data: &Value) -> Option<String> {
    if let Some(content) = message_data["content"].as_str()
        && !content.is_empty()
    {
        Some(content.to_string())
    } else {
        None
    }
}

fn parse_tool_calls(message_data: &Value) -> Option<Vec<ToolCall>> {
    let mut tool_calls_map = HashMap::new();
    parse_tool_call_deltas(message_data, &mut tool_calls_map);
    collect_tool_calls(tool_calls_map)
}

fn parse_tool_call_deltas(
    message_data: &Value,
    tool_calls_map: &mut HashMap<usize, ToolCall>,
) -> bool {
    let Some(tc_deltas) = message_data["tool_calls"]
        .as_array()
        .filter(|arr| !arr.is_empty())
    else {
        return false;
    };

    for (i, tc_delta) in tc_deltas.iter().enumerate() {
        let index = tc_delta["index"]
            .as_u64()
            .map(|idx| idx as usize)
            .unwrap_or(i);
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
        if let Some(type_field) = tc_delta["type"].as_str()
            && !type_field.is_empty()
        {
            entry.type_field = type_field.to_string();
        }
        if let Some(name) = tc_delta["function"]["name"].as_str() {
            entry.function.name.push_str(name);
        }
        if let Some(args) = tc_delta["function"]["arguments"].as_str() {
            entry.function.arguments.push_str(args);
        }
    }

    true
}

fn collect_tool_calls(tool_calls_map: HashMap<usize, ToolCall>) -> Option<Vec<ToolCall>> {
    if tool_calls_map.is_empty() {
        return None;
    }

    let mut sort_buffer: Vec<(usize, ToolCall)> = tool_calls_map.into_iter().collect();
    sort_buffer.sort_by_key(|(i, _)| *i);
    Some(sort_buffer.into_iter().map(|(_, tc)| tc).collect())
}

fn parse_usage(content: &Value) -> Option<TokenUsage> {
    if let Ok(usage) = serde_json::from_value(content["usage"].clone()) {
        usage
    } else {
        None
    }
}

fn parse_cost(content: &Value) -> Option<Decimal> {
    if let Some(cost) = content["usage"]["cost"].as_f64() {
        Decimal::from_f64(cost)
    } else {
        None
    }
}
