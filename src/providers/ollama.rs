use std::{env, sync::OnceLock, time::Duration};

use anyhow::{Context, Result, bail};
use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue, REFERER, USER_AGENT},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    agent_tools::{PermissionClass, ToolRegistry},
    providers::{
        Completion, History, Model, PartialMessageCallback, Provider, ProviderRegistry,
        StatusCallback, mia_referrer, mia_user_agent, openai_compat,
    },
};

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";
const BASE_URL_VAR: &str = "OLLAMA_BASE_URL";

static CLIENT: OnceLock<Client> = OnceLock::new();
static BASE_URL: OnceLock<String> = OnceLock::new();

#[derive(Debug)]
pub struct Ollama;

#[async_trait::async_trait]
impl Provider for Ollama {
    fn id(&self) -> &'static str {
        "ollama"
    }

    fn name(&self) -> &'static str {
        "Ollama"
    }

    fn base_url(&self) -> &'static str {
        BASE_URL.get_or_init(|| match env::var(BASE_URL_VAR) {
            Ok(url) if !url.trim().is_empty() => {
                let url = url.trim().trim_end_matches('/');
                let url = url.strip_suffix("/v1").unwrap_or(url);
                format!("{url}/v1")
            }
            _ => DEFAULT_BASE_URL.to_string(),
        })
    }

    fn api_key_name(&self) -> &'static str {
        "OLLAMA_API_KEY"
    }

    fn is_available(&self) -> Result<(), String> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<Model>> {
        let root = self.native_root();
        let response = self
            .get_client()
            .get(format!("{root}/api/tags"))
            .send()
            .await
            .with_context(|| format!("Could not reach Ollama at {root}"))?;

        if !response.status().is_success() {
            bail!("Failed to send http request: {}", response.status());
        }

        let content: Value = response.json().await?;
        let entries = content["models"]
            .as_array()
            .context("Ollama returned no model list")?;

        let mut models = Vec::new();
        for entry in entries {
            let id = entry["model"]
                .as_str()
                .or_else(|| entry["name"].as_str())
                .unwrap_or_default();
            if id.is_empty() {
                continue;
            }

            // Enrich with /api/show (metadata only — does not load model weights).
            // Fall back to /api/tags fields if /api/show fails for an entry.
            let show = self.fetch_show(id).await.ok().flatten();
            if let Some(model) = parse_model_data(id, Some(entry), show.as_ref()) {
                models.push(model);
            }
        }

        Ok(models)
    }

    async fn model(&self, id: &str) -> Result<Option<Model>> {
        let Some(show) = self.fetch_show(id).await? else {
            return Ok(None);
        };

        Ok(parse_model_data(id, None, Some(&show)))
    }

    async fn completion(
        &self,
        model: &str,
        reasoning: &str,
        history: &History,
        _session_id: &str,
        stream: bool,
        tools: &[PermissionClass],
        cancel: &CancellationToken,
        on_status_update: &dyn StatusCallback,
        on_partial_message: &dyn PartialMessageCallback,
    ) -> Result<Completion> {
        let client = self.get_client();
        let vision_capable =
            ProviderRegistry::current_model().is_some_and(|cached| cached.vision_capable);

        let mut payload = json!({
            "messages": history.openai_messages(vision_capable),
            "model": model,
            "stream": stream,
        });

        // Ollama's /v1/chat/completions maps `reasoning_effort` to its internal
        // thinking control ("none" turns thinking off).
        if !reasoning.is_empty() && !matches!(reasoning, "default" | "null") {
            let effort = if matches!(reasoning, "off" | "disabled") {
                "none"
            } else {
                reasoning
            };
            payload["reasoning_effort"] = json!(effort);
        }

        if stream {
            payload["stream_options"] = json!({ "include_usage": true });
        }

        if !tools.is_empty() {
            payload["tools"] = ToolRegistry::schema(tools);
        }

        let request_url = format!("{}/chat/completions", self.base_url());

        openai_compat::chat_completion(
            client,
            request_url,
            payload,
            stream,
            cancel,
            on_status_update,
            on_partial_message,
        )
        .await
    }
}

impl Ollama {
    /// Root URL for native Ollama endpoints (`/api/tags`, `/api/show`), without `/v1`.
    fn native_root(&self) -> &str {
        let base = self.base_url();
        base.strip_suffix("/v1").unwrap_or(base)
    }

    /// Shared Ollama HTTP client, built on first use.
    fn get_client(&self) -> Client {
        CLIENT
            .get_or_init(|| {
                let mut headermap = HeaderMap::new();
                headermap.insert(REFERER, mia_referrer());
                headermap.insert(USER_AGENT, mia_user_agent());

                if let Ok(key) = env::var(self.api_key_name())
                    && !key.trim().is_empty()
                {
                    let mut auth: HeaderValue = format!("Bearer {}", key.trim())
                        .parse()
                        .expect("OLLAMA_API_KEY is not a valid header value");
                    auth.set_sensitive(true);
                    headermap.insert(AUTHORIZATION, auth);
                }

                Client::builder()
                    .default_headers(headermap)
                    .connect_timeout(Duration::from_secs(5))
                    .build()
                    .unwrap()
            })
            .clone()
    }

    /// Query Ollama's native `POST /api/show` for capabilities, context length,
    /// and thinking controls. Returns `Ok(None)` when the model is not found.
    async fn fetch_show(&self, id: &str) -> Result<Option<Value>> {
        let root = self.native_root();
        let response = self
            .get_client()
            .post(format!("{root}/api/show"))
            .json(&json!({ "model": id }))
            .send()
            .await
            .with_context(|| format!("Could not reach Ollama at {root}"))?;

        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            bail!("Failed to send http request: {}", response.status());
        }

        Ok(Some(response.json().await?))
    }
}

fn parse_model_data(id: &str, tag_entry: Option<&Value>, show: Option<&Value>) -> Option<Model> {
    let capabilities = show
        .and_then(|s| s["capabilities"].as_array())
        .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>());

    // Skip non-chat models (embeddings, speech/TTS, transcription, etc.) when
    // /api/show advertises capabilities.
    if let Some(caps) = &capabilities
        && !caps.contains(&"completion")
    {
        return None;
    }

    let vision_capable = capabilities
        .as_ref()
        .is_some_and(|caps| caps.contains(&"vision"));

    let context = extract_context_length(tag_entry, show);
    let reasoning_levels = parse_reasoning_levels(show, capabilities.as_deref());

    Some(Model {
        id: id.to_string(),
        name: id.to_string(),
        context,
        max_output_tokens: 0,
        reasoning_levels,
        vision_capable,
        pricing: None,
    })
}

/// Prefer `details.context_length` from `/api/tags` when present, otherwise read
/// the architecture's `*.context_length` field from `/api/show`'s `model_info`.
fn extract_context_length(tag_entry: Option<&Value>, show: Option<&Value>) -> u64 {
    if let Some(ctx) = tag_entry.and_then(|e| e["details"]["context_length"].as_u64()) {
        return ctx;
    }

    if let Some(model_info) = show.and_then(|s| s["model_info"].as_object()) {
        for (key, value) in model_info {
            if key.ends_with(".context_length")
                && let Some(ctx) = value.as_u64()
            {
                return ctx;
            }
        }
    }

    0
}

/// Map `/api/show`'s `thinking.values` metadata (string levels or booleans)
/// into `Model::reasoning_levels`.
fn parse_reasoning_levels(show: Option<&Value>, capabilities: Option<&[&str]>) -> Vec<String> {
    if let Some(values) = show.and_then(|s| s["thinking"]["values"].as_array()) {
        let mut levels = Vec::new();
        let mut has_false = false;
        let mut has_true = false;

        for value in values {
            if let Some(level) = value.as_str() {
                let s = level.to_string();
                if !levels.contains(&s) {
                    levels.push(s);
                }
            } else if let Some(enabled) = value.as_bool() {
                if enabled {
                    has_true = true;
                } else {
                    has_false = true;
                }
            }
        }

        if !levels.is_empty() {
            if !levels.iter().any(|l| l == "default") {
                levels.insert(0, "default".to_string());
            }
            return levels;
        }

        if has_true {
            let mut out = vec!["default".to_string()];
            if has_false {
                out.push("none".to_string());
            }
            out.extend(["low", "medium", "high"].into_iter().map(String::from));
            return out;
        }

        if has_false {
            return vec!["default".to_string()];
        }
    }

    if let Some(caps) = capabilities
        && !caps.contains(&"thinking")
    {
        return vec!["default".to_string()];
    }

    vec![
        "default".to_string(),
        "none".to_string(),
        "low".to_string(),
        "medium".to_string(),
        "high".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chat_model_with_boolean_thinking() {
        let tag = json!({ "model": "gemma4:31b", "name": "gemma4:31b" });
        let show = json!({
            "capabilities": ["completion", "thinking", "vision"],
            "thinking": { "values": [false, true], "default": true },
            "model_info": { "gemma4.context_length": 131_072 }
        });

        let model = parse_model_data("gemma4:31b", Some(&tag), Some(&show)).unwrap();
        assert_eq!(model.id, "gemma4:31b");
        assert_eq!(model.context, 131_072);
        assert!(model.vision_capable);
        assert_eq!(
            model.reasoning_levels,
            vec!["default", "none", "low", "medium", "high"]
        );
    }

    #[test]
    fn parses_named_thinking_levels() {
        let show = json!({
            "capabilities": ["completion", "thinking", "tools"],
            "thinking": { "values": ["low", "medium", "high"], "default": "medium" },
            "model_info": { "gptoss.context_length": 131_072 }
        });

        let model = parse_model_data("gpt-oss:20b", None, Some(&show)).unwrap();
        assert!(!model.vision_capable);
        assert_eq!(
            model.reasoning_levels,
            vec!["default", "low", "medium", "high"]
        );
    }

    #[test]
    fn filters_non_completion_models() {
        let speech = json!({ "capabilities": ["speech"] });
        assert!(parse_model_data("phonon", None, Some(&speech)).is_none());

        let embed = json!({ "capabilities": ["embedding"] });
        assert!(parse_model_data("nomic-embed-text", None, Some(&embed)).is_none());
    }

    #[test]
    fn keeps_model_when_show_is_unavailable() {
        let tag = json!({
            "model": "llama3.2:latest",
            "details": { "context_length": 131_072 }
        });

        let model = parse_model_data("llama3.2:latest", Some(&tag), None).unwrap();
        assert_eq!(model.context, 131_072);
        assert!(!model.vision_capable);
    }

    #[test]
    fn disables_thinking_levels_when_not_supported() {
        let show = json!({
            "capabilities": ["completion"],
            "thinking": { "values": [false], "default": false },
            "model_info": { "llama.context_length": 8_192 }
        });

        let model = parse_model_data("llama3.2:3b", None, Some(&show)).unwrap();
        assert_eq!(model.reasoning_levels, vec!["default"]);
        assert_eq!(model.context, 8_192);
    }
}
