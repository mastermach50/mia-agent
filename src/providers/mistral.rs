use std::{env, sync::OnceLock};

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
        StatusCallback, mia_referrer, mia_user_agent, openai_compat,
    },
};

static CLIENT: OnceLock<Client> = OnceLock::new();

#[derive(Debug)]
pub struct Mistral;

#[async_trait::async_trait]
impl Provider for Mistral {
    fn id(&self) -> &'static str {
        "mistral"
    }

    fn name(&self) -> &'static str {
        "Mistral (experimental)"
    }

    fn base_url(&self) -> &'static str {
        "https://api.mistral.ai/v1"
    }

    fn api_key_name(&self) -> &'static str {
        "MISTRAL_API_KEY"
    }

    fn is_available(&self) -> Result<(), String> {
        match env::var(self.api_key_name()) {
            Ok(key) if !key.trim().is_empty() => Ok(()),
            _ => Err(format!("{} not set", self.api_key_name())),
        }
    }

    async fn models(&self) -> Result<Vec<Model>> {
        let response = self
            .get_client()
            .get(format!("{}/models", self.base_url()))
            .send()
            .await
            .context("Could not reach Mistral API")?;

        if !response.status().is_success() {
            bail!("Failed to send http request: {}", response.status());
        }

        let content: Value = response.json().await?;
        let data = content["data"]
            .as_array()
            .context("Mistral API returned no model list")?;

        let mut models = Vec::new();
        for entry in data {
            // Skip models explicitly marked as non-chat (embeddings, moderation, etc.).
            if entry["capabilities"]["completion_chat"].as_bool() == Some(false) {
                continue;
            }

            let id = entry["id"].as_str().unwrap_or_default();
            if id.is_empty() {
                continue;
            }

            let name = entry["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(id);

            models.push(Model {
                id: id.to_string(),
                name: name.to_string(),
                context: entry["max_context_length"].as_u64().unwrap_or_default(),
                max_output_tokens: 0,
                reasoning_levels: vec![
                    "default".to_string(),
                    "none".to_string(),
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                ],
                vision_capable: entry["capabilities"]["vision"].as_bool().unwrap_or(false),
                pricing: None,
            });
        }

        Ok(models)
    }

    async fn model(&self, id: &str) -> Result<Option<Model>> {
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
        let vision_capable =
            ProviderRegistry::current_model().is_some_and(|cached| cached.vision_capable);

        let mut payload = json!({
            "messages": history.openai_messages(vision_capable),
            "model": model,
            "stream": stream,
        });

        // Only send reasoning_effort when explicitly requested so non-reasoning models
        // don't reject unsupported values like "none" or "null".
        if !reasoning.is_empty() && !matches!(reasoning, "default" | "null" | "none" | "off" | "disabled") {
            payload["reasoning_effort"] = json!(reasoning);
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

impl Mistral {
    fn get_client(&self) -> Client {
        CLIENT
            .get_or_init(|| {
                let mut headermap = HeaderMap::new();
                headermap.insert(REFERER, mia_referrer());
                headermap.insert(USER_AGENT, mia_user_agent());

                let key = env::var(self.api_key_name()).expect("MISTRAL_API_KEY not set");
                let mut auth: HeaderValue = format!("Bearer {}", key.trim())
                    .parse()
                    .expect("MISTRAL_API_KEY is not a valid header value");
                auth.set_sensitive(true);
                headermap.insert(AUTHORIZATION, auth);

                Client::builder()
                    .default_headers(headermap)
                    .build()
                    .unwrap()
            })
            .clone()
    }
}
