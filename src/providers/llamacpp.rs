use std::{
    env::{self},
    sync::OnceLock,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use reqwest::{
    Client,
    header::{AUTHORIZATION, HeaderMap, HeaderValue, REFERER, USER_AGENT},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    agent_tools::{PermissionClass, ToolRegistry},
    providers::{
        Completion, History, Model, PartialMessageCallback, Provider, ProviderRegistry,
        StatusCallback, mia_referrer, mia_user_agent, openai_compat, openai_messages,
    },
};

const DEFAULT_BASE_URL: &str = "http://127.0.0.1:9931/v1";
const BASE_URL_VAR: &str = "LLAMA_CPP_BASE_URL";

static CLIENT: OnceLock<Client> = OnceLock::new();
static BASE_URL: OnceLock<String> = OnceLock::new();

#[derive(Debug)]
pub struct LlamaCpp;

#[async_trait::async_trait]
impl Provider for LlamaCpp {
    fn id(&self) -> &'static str {
        "llamacpp"
    }
    fn name(&self) -> &'static str {
        "llama.cpp"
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
        "LLAMA_API_KEY"
    }
    fn is_available(&self) -> Result<(), String> {
        Ok(())
    }
    async fn models(&self) -> Result<Vec<Model>> {
        let response = self
            .get_client()
            .get(self.base_url().to_owned() + "/models")
            .send()
            .await
            .with_context(|| format!("Could not reach llama-server at {}", self.base_url()))?;

        if !response.status().is_success() {
            bail!("Failed to send http request: {}", response.status());
        }

        let content: Value = response.json().await?;
        let data = content["data"]
            .as_array()
            .context("llama-server returned no model list")?;

        let mut models = Vec::new();

        for entry in data {
            // Skip models that cannot generate text. Older servers omit this field.
            if let Some(outputs) = entry["architecture"]["output_modalities"].as_array()
                && !outputs.contains(&json!("text"))
            {
                continue;
            }

            let id = entry["id"].as_str().unwrap_or_default();

            // The router reports `context_length`, a single-model server may not.
            let mut context = entry["context_length"]
                .as_u64()
                .or_else(|| entry["meta"]["n_ctx"].as_u64());

            // Only router entries have a `status`. Asking the router for
            // `/props` could load a model, so skip it there.
            if context.is_none() && entry.get("status").is_none() {
                context = self.props_context().await;
            }

            models.push(Model {
                id: id.to_string(),
                name: display_name(id),
                // Last resort: the training context, which can exceed `--ctx-size`.
                context: context
                    .or_else(|| entry["meta"]["n_ctx_train"].as_u64())
                    .unwrap_or_default(),
                max_output_tokens: 0,
                reasoning_levels: vec![
                    "default".to_string(),
                    "max".to_string(),
                    "xhigh".to_string(),
                    "high".to_string(),
                    "medium".to_string(),
                    "low".to_string(),
                    "minimal".to_string(),
                ],
                vision_capable: entry["architecture"]["input_modalities"]
                    .as_array()
                    .is_some_and(|inputs| inputs.contains(&json!("image"))),
                pricing: None,
            });
        }

        Ok(models)
    }
    async fn model(&self, id: &str) -> Result<Option<Model>> {
        // llama-server has no single-model endpoint.
        Ok(self.models().await?.into_iter().find(|m| m.id == id))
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

        let vision_capable = ProviderRegistry::current_model()
            .is_some_and(|cached| cached.vision_capable);

        let mut payload = json!({
            "messages": openai_messages(history, vision_capable),
            "model": model,
            "stream": stream
        });

        // Split template-defined thinking out of `content` into
        // `reasoning_content` regardless of how llama-server was launched.
        payload["reasoning_format"] = json!("auto");

        // "none" turns thinking off; other levels go to the chat template.
        if !reasoning.is_empty() {
            payload["reasoning_effort"] = json!(reasoning);
            let thinking = !matches!(reasoning, "none" | "off" | "disabled");
            payload["chat_template_kwargs"] = json!({ "enable_thinking": thinking });
        }

        if stream {
            payload["stream_options"] = json!({ "include_usage": true });
        }

        if !tools.is_empty() {
            payload["tools"] = ToolRegistry::schema(tools);
        }

        let request_url = self.base_url().to_owned() + "/chat/completions";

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

impl LlamaCpp {
    /// Shared llama.cpp http client, built on first use.
    fn get_client(&self) -> Client {
        CLIENT
            .get_or_init(|| {
                let mut headermap = HeaderMap::new();
                headermap.insert(REFERER, mia_referrer());
                headermap.insert(USER_AGENT, mia_user_agent());

                if let Ok(key) = env::var(self.api_key_name())
                    && !key.is_empty()
                {
                    let mut auth: HeaderValue = format!("Bearer {key}")
                        .parse()
                        .expect("LLAMA_API_KEY is not a valid header value");
                    auth.set_sensitive(true); // keeps the key out of debug logs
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

    /// Context size of each slot on a single-model server, from `/props`.
    async fn props_context(&self) -> Option<u64> {
        let root = self.base_url().trim_end_matches("/v1");
        let props: Value = self
            .get_client()
            .get(format!("{root}/props"))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;

        props["default_generation_settings"]["n_ctx"].as_u64()
    }
}

/// Without `--alias`, the model id is the path to the GGUF file.
fn display_name(id: &str) -> String {
    match id.strip_suffix(".gguf") {
        Some(stem) => stem.rsplit(['/', '\\']).next().unwrap_or(stem).to_string(),
        None => id.to_string(),
    }
}
