use std::collections::HashMap;
use std::str::FromStr;

use anyhow::{Context, Result};
use chrono::Local;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use log::{trace, warn};
use reqwest::{
    Client, StatusCode,
    header::{CONTENT_TYPE, RETRY_AFTER},
};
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

/// An OpenAI API compatible chat completion request handler.
///
/// Can be used by any provider that exposes an OpenAI-compatible
/// `/chat/completions` endpoint.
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

    // Cancellation can be made while waiting for response headers.
    let response = tokio::select! {
        res = client.post(request_url).json(&payload).send() => {
            res.context("Failed to send chat completion request")?
        },
        _ = cancel.cancelled() => {
            return Ok(Completion::Cancelled);
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            if let Some(retry_after) = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
            {
                warn!("Rate limited (429); Retry-After: {retry_after}");
            } else if let Some(reset) = response
                .headers()
                .get("x-ratelimit-reset")
                .and_then(|v| v.to_str().ok())
            {
                warn!("Rate limited (429); X-RateLimit-Reset: {reset}");
            }
            // Pass the retry after time to the agent loop
            return Ok(Completion::RateLimited);
        }

        let body = tokio::select! {
            res = response.text() => res.unwrap_or_default(),
            _ = cancel.cancelled() => return Ok(Completion::Cancelled),
        };
        anyhow::bail!("API request failed ({}):\n{}", status, format_error_body(&body));
    }

    let is_json_response = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));

    // Response headers succeeded; switch status to processing until first chunk arrives.
    on_status_update(Status::Processing);

    // Handle non-streaming requests, and providers that return JSON even when
    // `stream: true` was requested.
    if !stream || is_json_response {
        let body = tokio::select! {
            res = response.text() => {
                res.context("Failed to read response body")?
            },
            _ = cancel.cancelled() => {
                return Ok(Completion::Cancelled);
            }
        };

        let content: Value = serde_json::from_str(&body).with_context(|| {
            format!(
                "Failed to parse JSON response body: {}",
                truncate_chars(&body, 500)
            )
        })?;

        trace!("Response Content: {:?}", content);
        return parse_non_streaming_response(&content, completion_start_time);
    }

    // Streamed accumulation state.
    let mut full_content = String::new();
    let mut full_reasoning = String::new();
    let mut tool_calls = ToolCallAccumulator::default();
    let mut usage: Option<TokenUsage> = None;
    let mut cost: Option<Decimal> = None;
    let mut response_model: Option<String> = None;

    let mut event_stream = response.bytes_stream().eventsource();

    let mut reasoning_chunk_index = -1;
    let mut content_chunk_index = -1;

    loop {
        let event = tokio::select! {
            event = event_stream.next() => event,
            _ = cancel.cancelled() => return Ok(Completion::Cancelled),
        };

        let Some(event) = event else {
            break;
        };

        let event = event.context("Failed to read stream event")?;
        let data = event.data.trim();

        trace!("SSE: {:?}", data);

        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            break;
        }

        let Ok(chunk_json) = serde_json::from_str::<Value>(data) else {
            warn!("Could not parse streamed data as JSON: {:?}", data);
            continue;
        };

        // Catch both bare `{"error": ...}` chunks and chunks that embed `error`
        // alongside `choices`.
        check_embedded_error(&chunk_json)?;

        if response_model.is_none()
            && let Some(model) = chunk_json["model"].as_str()
            && !model.is_empty()
        {
            response_model = Some(model.to_string());
        }

        if let Some(u) = parse_usage(&chunk_json) {
            usage = Some(u);
        }

        if let Some(c) = parse_cost(&chunk_json) {
            cost = Some(c);
        }

        // Skip chunks without choices (e.g. usage-only final chunk).
        let Some(choice) = chunk_json["choices"]
            .as_array()
            .and_then(|choices| choices.first())
        else {
            continue;
        };

        if choice["finish_reason"].as_str() == Some("error") {
            anyhow::bail!("Upstream stream ended with finish_reason \"error\"");
        }

        let delta = &choice["delta"];
        let (chunk_reasoning, chunk_content) = parse_message_parts(delta);

        if let Some(reasoning) = chunk_reasoning {
            let reasoning = if reasoning_chunk_index == -1 {
                reasoning.trim_start_matches('\n').to_string()
            } else {
                reasoning
            };

            if !reasoning.is_empty() {
                reasoning_chunk_index += 1;
                if reasoning_chunk_index == 0 {
                    on_status_update(Status::Thinking);
                }

                full_reasoning.push_str(&reasoning);

                on_partial_message(PartialMessage {
                    role: Role::Assistant,
                    reasoning_chunk_index,
                    reasoning: Some(reasoning),
                    content_chunk_index,
                    content: None,
                });
            }
        }

        if let Some(content) = chunk_content {
            let content = if content_chunk_index == -1 {
                content.trim_start_matches('\n').to_string()
            } else {
                content
            };

            if !content.is_empty() {
                content_chunk_index += 1;
                if content_chunk_index == 0 {
                    on_status_update(Status::Typing);
                }

                full_content.push_str(&content);

                on_partial_message(PartialMessage {
                    role: Role::Assistant,
                    reasoning_chunk_index,
                    reasoning: None,
                    content_chunk_index,
                    content: Some(content),
                });
            }
        }

        if tool_calls.push_deltas(delta) {
            on_status_update(Status::GeneratingToolCalls);
        }
    }

    let message = Message {
        role: Role::Assistant,
        model: response_model.or_else(|| Some(AppConfig::config().model.name)),
        reasoning: (!full_reasoning.is_empty()).then_some(full_reasoning),
        content: (!full_content.is_empty()).then_some(full_content),
        images: Vec::new(),
        tool_calls: tool_calls.finish(),
        tool_call_id: None,
        usage,
        cost,
        time: Some(MessageTime::Range(completion_start_time, Local::now())),
    };

    Ok(Completion::Completed(message))
}

fn parse_non_streaming_response(
    content: &Value,
    completion_start_time: chrono::DateTime<Local>,
) -> Result<Completion> {
    check_embedded_error(content)?;

    let Some(choice) = content["choices"]
        .as_array()
        .and_then(|choices| choices.first())
    else {
        anyhow::bail!(
            "API response contained no choices: {}",
            truncate_chars(&content.to_string(), 500)
        );
    };

    if choice["finish_reason"].as_str() == Some("error") {
        anyhow::bail!("Upstream API response ended with finish_reason \"error\"");
    }

    let message_data = &choice["message"];
    let (reasoning, text_content) = parse_message_parts(message_data);

    let mut tool_calls = ToolCallAccumulator::default();
    tool_calls.push_deltas(message_data);

    let message = Message {
        role: Role::Assistant,
        model: content["model"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from),
        reasoning,
        content: text_content,
        images: Vec::new(),
        tool_calls: tool_calls.finish(),
        tool_call_id: None,
        usage: parse_usage(content),
        cost: parse_cost(content),
        time: Some(MessageTime::Range(completion_start_time, Local::now())),
    };

    Ok(Completion::Completed(message))
}

fn format_error_body(body: &str) -> String {
    let Ok(json) = serde_json::from_str::<Value>(body) else {
        return truncate_chars(body, 1000);
    };

    if let Some(msg) = json["error"]["message"].as_str() {
        return msg.to_string();
    }
    if let Some(msg) = json["error"].as_str() {
        return msg.to_string();
    }
    // Mistral 401 and some 500 responses return `{"detail": "..."}`.
    if let Some(detail) = json["detail"].as_str() {
        return detail.to_string();
    }
    // Mistral / FastAPI 422 validation errors return `{"detail": [{"loc": [...], "msg": "..."}]}`.
    if let Some(details) = json["detail"].as_array() {
        let msgs: Vec<String> = details
            .iter()
            .filter_map(|item| {
                let msg = item["msg"].as_str()?;
                if let Some(loc) = item["loc"].as_array() {
                    let path = loc
                        .iter()
                        .filter_map(|part| {
                            part.as_str()
                                .map(String::from)
                                .or_else(|| part.as_u64().map(|n| n.to_string()))
                        })
                        .collect::<Vec<_>>()
                        .join(".");
                    if !path.is_empty() {
                        return Some(format!("{path}: {msg}"));
                    }
                }
                Some(msg.to_string())
            })
            .collect();
        if !msgs.is_empty() {
            return msgs.join("; ");
        }
    }
    if let Some(msg) = json["message"].as_str() {
        return msg.to_string();
    }
    // Gateway / Cloudflare-style `{"errors": [...]}`.
    if let Some(errors) = json["errors"].as_array() {
        let msgs: Vec<String> = errors
            .iter()
            .filter_map(|e| {
                e.as_str()
                    .or_else(|| e["message"].as_str())
                    .map(String::from)
            })
            .collect();
        if !msgs.is_empty() {
            return msgs.join("; ");
        }
    }

    truncate_chars(body, 1000)
}

fn check_embedded_error(json: &Value) -> Result<()> {
    let err = &json["error"];
    if err.is_null() {
        return Ok(());
    }

    let msg = err["message"]
        .as_str()
        .or_else(|| err.as_str())
        .map(String::from)
        .unwrap_or_else(|| truncate_chars(&err.to_string(), 1000));

    match err.get("code").filter(|c| !c.is_null()) {
        Some(code) => anyhow::bail!("Upstream API error ({code}): {msg}"),
        None => anyhow::bail!("Upstream API error: {msg}"),
    }
}

fn parse_message_parts(data: &Value) -> (Option<String>, Option<String>) {
    let mut reasoning = String::new();
    let mut content = String::new();

    // 1. Flat string reasoning fields used across OpenAI-compatible servers.
    for key in ["reasoning", "reasoning_content", "thinking"] {
        if let Some(s) = data[key].as_str()
            && !s.is_empty()
        {
            reasoning.push_str(s);
            break;
        }
    }

    // 2. OpenRouter `reasoning_details` array (used only when flat reasoning is absent
    //    to avoid duplicating identical text).
    if reasoning.is_empty()
        && let Some(details) = data["reasoning_details"].as_array()
    {
        for item in details {
            match item["type"].as_str() {
                Some("reasoning.text") => {
                    if let Some(t) = item["text"].as_str() {
                        reasoning.push_str(t);
                    }
                }
                Some("reasoning.summary") => {
                    if let Some(s) = item["summary"].as_str() {
                        reasoning.push_str(s);
                    }
                }
                _ => {}
            }
        }
    }

    let has_reasoning = !reasoning.is_empty();

    // 3. String `content`, or typed part array (e.g. Mistral reasoning models).
    match &data["content"] {
        Value::String(s) => content.push_str(s),
        Value::Array(parts) => {
            for part in parts {
                match part["type"].as_str() {
                    Some("text") => {
                        if let Some(t) = part["text"].as_str() {
                            content.push_str(t);
                        }
                    }
                    Some("thinking") if !has_reasoning => {
                        if let Some(t) = part["thinking"].as_str() {
                            reasoning.push_str(t);
                        } else if let Some(inner) = part["thinking"].as_array() {
                            for sub in inner {
                                if let Some(t) = sub["text"].as_str() {
                                    reasoning.push_str(t);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }

    // 4. Fallback to `refusal` when no text content was emitted.
    if content.is_empty()
        && let Some(refusal) = data["refusal"].as_str()
        && !refusal.is_empty()
    {
        content.push_str(refusal);
    }

    (
        (!reasoning.is_empty()).then_some(reasoning),
        (!content.is_empty()).then_some(content),
    )
}

#[derive(Default)]
struct ToolCallAccumulator {
    map: HashMap<usize, ToolCall>,
    id_to_index: HashMap<String, usize>,
    next_index: usize,
    last_index: Option<usize>,
}

impl ToolCallAccumulator {
    fn push_deltas(&mut self, message_data: &Value) -> bool {
        let Some(tc_deltas) = message_data["tool_calls"]
            .as_array()
            .filter(|arr| !arr.is_empty())
        else {
            return false;
        };

        let single_delta = tc_deltas.len() == 1;

        for (i, tc_delta) in tc_deltas.iter().enumerate() {
            let id = tc_delta["id"].as_str().unwrap_or_default();

            let index = if let Some(explicit) = tc_delta["index"].as_u64() {
                explicit as usize
            } else if !id.is_empty() {
                if let Some(&existing) = self.id_to_index.get(id) {
                    existing
                } else {
                    self.allocate_index()
                }
            } else if single_delta {
                self.last_index.unwrap_or(i)
            } else {
                i
            };

            if index >= self.next_index {
                self.next_index = index + 1;
            }
            if !id.is_empty() {
                self.id_to_index.entry(id.to_string()).or_insert(index);
            }
            self.last_index = Some(index);

            let entry = self.map.entry(index).or_insert_with(|| ToolCall {
                id: String::new(),
                type_field: "function".to_string(),
                function: FunctionCall {
                    name: String::new(),
                    arguments: String::new(),
                },
            });

            if !id.is_empty() && id != entry.id {
                entry.id.push_str(id);
            }
            if let Some(type_field) = tc_delta["type"].as_str()
                && !type_field.is_empty()
            {
                entry.type_field = type_field.to_string();
            }
            if let Some(name) = tc_delta["function"]["name"].as_str()
                && !name.is_empty()
                && name != entry.function.name
            {
                entry.function.name.push_str(name);
            }
            match &tc_delta["function"]["arguments"] {
                Value::String(args) => entry.function.arguments.push_str(args),
                args if args.is_object() => {
                    entry.function.arguments.push_str(&args.to_string());
                }
                _ => {}
            }
        }

        true
    }

    fn allocate_index(&mut self) -> usize {
        let mut idx = self.next_index;
        while self.map.contains_key(&idx) {
            idx += 1;
        }
        self.next_index = idx + 1;
        idx
    }

    fn finish(self) -> Option<Vec<ToolCall>> {
        if self.map.is_empty() {
            return None;
        }

        let mut sort_buffer: Vec<(usize, ToolCall)> = self.map.into_iter().collect();
        sort_buffer.sort_by_key(|(i, _)| *i);
        Some(sort_buffer.into_iter().map(|(_, tc)| tc).collect())
    }
}

fn parse_usage(content: &Value) -> Option<TokenUsage> {
    let usage = match content.get("usage") {
        Some(v) if v.is_object() => v,
        _ => content.pointer("/x_groq/usage").filter(|v| v.is_object())?,
    };

    let prompt_tokens = usage["prompt_tokens"].as_u64()?;
    let completion_tokens = usage["completion_tokens"].as_u64()?;
    let total_tokens = usage["total_tokens"]
        .as_u64()
        .unwrap_or(prompt_tokens.saturating_add(completion_tokens));

    Some(TokenUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
    })
}

fn parse_cost(content: &Value) -> Option<Decimal> {
    match &content["usage"]["cost"] {
        Value::String(s) => Decimal::from_str(s).ok(),
        Value::Number(n) => Decimal::from_str(&n.to_string())
            .ok()
            .or_else(|| n.as_f64().and_then(Decimal::from_f64)),
        _ => None,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}