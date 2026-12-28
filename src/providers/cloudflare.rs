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

const ACCOUNT_ID_VAR: &str = "CLOUDFLARE_ACCOUNT_ID";
const PER_PAGE: usize = 100;
const PLACEHOLDER_BASE_URL: &str =
    "https://api.cloudflare.com/client/v4/accounts/{CLOUDFLARE_ACCOUNT_ID}/ai/v1";

static CLIENT: OnceLock<Client> = OnceLock::new();
static BASE_URL: OnceLock<String> = OnceLock::new();

#[derive(Debug)]
pub struct Cloudflare;

#[async_trait::async_trait]
impl Provider for Cloudflare {
    fn id(&self) -> &'static str {
        "cloudflare"
    }

    fn name(&self) -> &'static str {
        "Cloudflare Workers AI (experimental)"
    }

    fn base_url(&self) -> &str {
        if let Some(url) = BASE_URL.get() {
            return url;
        }

        if let Ok(account_id) = env::var(ACCOUNT_ID_VAR) {
            let account_id = account_id.trim();
            if !account_id.is_empty() {
                return BASE_URL.get_or_init(|| {
                    format!("https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1")
                });
            }
        }

        PLACEHOLDER_BASE_URL
    }

    fn api_key_name(&self) -> &'static str {
        "CLOUDFLARE_API_TOKEN"
    }

    fn is_available(&self) -> Result<(), String> {
        let has_token = matches!(env::var(self.api_key_name()), Ok(v) if !v.trim().is_empty());
        if !has_token {
            return Err(format!("{} not set", self.api_key_name()));
        }

        let has_account = matches!(env::var(ACCOUNT_ID_VAR), Ok(v) if !v.trim().is_empty());
        if !has_account {
            return Err(format!("{ACCOUNT_ID_VAR} not set"));
        }

        Ok(())
    }

    async fn models(&self) -> Result<Vec<Model>> {
        let account_id = env::var(ACCOUNT_ID_VAR)
            .with_context(|| format!("{ACCOUNT_ID_VAR} not set"))?;
        let account_id = account_id.trim();
        let search_url = format!(
            "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/models/search"
        );

        let client = self.get_client();
        let mut models = Vec::new();
        let mut page = 1usize;

        loop {
            let per_page = PER_PAGE.to_string();
            let page_str = page.to_string();
            let response = client
                .get(&search_url)
                .query(&[
                    ("task", "Text Generation"),
                    ("per_page", per_page.as_str()),
                    ("page", page_str.as_str()),
                ])
                .send()
                .await
                .context("Could not reach Cloudflare Workers AI API")?;

            if !response.status().is_success() {
                bail!("Failed to send http request: {}", response.status());
            }

            let content: Value = response.json().await?;
            if content["success"].as_bool() == Some(false) {
                bail!(
                    "Cloudflare model search failed: {}",
                    content["errors"]
                );
            }

            let Some(entries) = content["result"].as_array() else {
                break;
            };

            let count = entries.len();
            for entry in entries {
                let id = entry["name"].as_str().unwrap_or_default();
                if id.is_empty() {
                    continue;
                }

                models.push(Model {
                    id: id.to_string(),
                    name: id.to_string(),
                    context: extract_context_window(entry),
                    max_output_tokens: 0,
                    reasoning_levels: vec![
                        "default".to_string(),
                        "none".to_string(),
                        "low".to_string(),
                        "medium".to_string(),
                        "high".to_string(),
                    ],
                    // Workers AI model metadata does not standardize image-input flags across entries.
                    vision_capable: false,
                    pricing: None,
                });
            }

            if count < PER_PAGE {
                break;
            }
            page += 1;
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

impl Cloudflare {
    fn get_client(&self) -> Client {
        CLIENT
            .get_or_init(|| {
                let mut headermap = HeaderMap::new();
                headermap.insert(REFERER, mia_referrer());
                headermap.insert(USER_AGENT, mia_user_agent());

                let key = env::var(self.api_key_name()).expect("CLOUDFLARE_API_TOKEN not set");
                let mut auth: HeaderValue = format!("Bearer {}", key.trim())
                    .parse()
                    .expect("CLOUDFLARE_API_TOKEN is not a valid header value");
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

/// Extract `context_window` from Cloudflare's `properties` array, where `value`
/// may be serialized as either a string (e.g. `"128000"`) or a number.
fn extract_context_window(entry: &Value) -> u64 {
    let Some(properties) = entry["properties"].as_array() else {
        return 0;
    };

    for prop in properties {
        if prop["property_id"].as_str() == Some("context_window") {
            return prop["value"]
                .as_u64()
                .or_else(|| prop["value"].as_str().and_then(|s| s.parse::<u64>().ok()))
                .unwrap_or_default();
        }
    }

    0
}
