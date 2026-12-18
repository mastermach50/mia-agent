use std::{
    env::{
        self,
        consts::{ARCH, OS},
    },
    sync::OnceLock,
};

use anyhow::{Result, bail};
use reqwest::{
    Client, StatusCode, header::{AUTHORIZATION, HeaderMap, HeaderValue, REFERER, USER_AGENT},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    agent_tools::{PermissionClass, ToolRegistry},
    providers::{
        Completion, History, Model, PartialMessageCallback, Provider, StatusCallback, openai_compat,
    },
};

static CLIENT: OnceLock<Client> = OnceLock::new();

#[derive(Debug)]
pub struct OpenRouter;
#[async_trait::async_trait]
impl Provider for OpenRouter {
    fn id(&self) -> &'static str {
        "openrouter"
    }
    fn name(&self) -> &'static str {
        "OpenRouter.ai"
    }
    fn base_url(&self) -> &'static str {
        "https://openrouter.ai/api/v1"
    }
    fn api_key_name(&self) -> &'static str {
        "OPENROUTER_API_KEY"
    }
    fn is_available(&self) -> Result<(), String> {
        if env::var(self.api_key_name()).is_ok() {
            Ok(())
        } else {
            Err(format!("{} not set", self.api_key_name()))
        }
    }
    async fn models(&self) -> Result<Vec<Model>> {
        let client = self.get_client();

        let response = client
            .get(self.base_url().to_owned() + "/models")
            .query(&[
                ("output_modalities", "text"),
                ("input_modalities", "text"),
                ("sort", "pricing-low-to-high"),
            ])
            .send()
            .await?;

        if !response.status().is_success() {
            bail!("Failed to send http request: {}", response.status());
        }

        let content: serde_json::Value = response.json().await?;
        let data = content["data"].as_array().unwrap();

        let mut models: Vec<Model> = Vec::new();

        for model in data {
            let arch = model["architecture"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            let input_modalities = arch["input_modalities"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            models.push(Model {
                id: model["id"].as_str().unwrap_or_default().to_string(),
                name: model["name"].as_str().unwrap_or_default().to_string(),
                context: model["context_length"].as_u64().unwrap_or_default(),
                max_output_tokens: model["top_provider"]
                    .as_object()
                    .unwrap_or(&serde_json::Map::new())["max_completion_tokens"]
                    .as_u64()
                    .unwrap_or_default(),
                vision_capable: input_modalities.contains(&json!("image")),
                pricing: None,
            });
        }

        Ok(models)
    }
    async fn model(&self, id: &str) -> Result<Option<Model>> {
        let client = self.get_client();

        let response = client
            .get(self.base_url().to_owned() + "/model/" + id)
            .send()
            .await?;

        if !response.status().is_success() && response.status() != StatusCode::NOT_FOUND {
            bail!("Failed to send http request: {}", response.status());
        } else if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        let json: Value = response.json().await?;
        let model = json["data"].as_object().unwrap();

        let arch = model["architecture"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let input_modalities = arch["input_modalities"]
            .as_array()
            .cloned()
            .unwrap_or_default();

        Ok(Some(Model {
            id: model["id"].as_str().unwrap_or_default().to_string(),
            name: model["name"].as_str().unwrap_or_default().to_string(),
            context: model["context_length"].as_u64().unwrap_or_default(),
            max_output_tokens: model["top_provider"]
                .as_object()
                .unwrap_or(&serde_json::Map::new())["max_completion_tokens"]
                .as_u64()
                .unwrap_or_default(),
            vision_capable: input_modalities.contains(&json!("image")),
            pricing: None,
        }))
    }
    async fn completion(
        &self,
        model: &str,
        reasoning: &str,
        history: &History,
        session_id: &str,
        stream: bool,
        tools: &[PermissionClass],
        cancel: &CancellationToken,
        on_status_update: &dyn StatusCallback,
        on_partial_message: &dyn PartialMessageCallback,
    ) -> Result<Completion> {
        let client = self.get_client();

        let mut payload = json!({
            "messages": history.clean_messages(),
            "model": model,
            "reasoning_effort": reasoning,
            "stream": stream,
            "session_id": session_id
        });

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

impl OpenRouter {
    /// Shared OpenRouter http client with all required headers set.
    /// Built on first use; later calls return a cheap clone that reuses
    /// the same connection pool.
    fn get_client(&self) -> Client {
        CLIENT
            .get_or_init(|| {
                let mut headermap = HeaderMap::new();
                headermap.insert(REFERER, "https://mia.mathewma3.in".parse().unwrap());
                headermap.insert(
                    USER_AGENT,
                    format!("mia_agent/{} ({}-{})", env!("CARGO_PKG_VERSION"), ARCH, OS)
                        .parse()
                        .unwrap(),
                );
                let mut auth: HeaderValue = format!(
                    "Bearer {}",
                    env::var(self.api_key_name()).expect("OPENROUTER_API_KEY not set")
                )
                .parse()
                .unwrap();
                auth.set_sensitive(true); // keeps the key out of debug logs
                headermap.insert(AUTHORIZATION, auth);
                headermap.insert("X-OpenRouter-Title", "Mia Agent".parse().unwrap());
                headermap.insert(
                    "X-OpenRouter-Categories",
                    "cli-agent,personal-agent".parse().unwrap(),
                );

                Client::builder()
                    .default_headers(headermap)
                    .build()
                    .unwrap()
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use ratatui::style::Stylize;
    use tokio_util::sync::CancellationToken;

    use crate::{
        agent_tools::ToolRegistry,
        config::AppConfig,
        providers::{History, PartialMessage, ProviderRegistry, Status},
    };

    #[tokio::test]
    async fn get_models() {
        ProviderRegistry::init();
        AppConfig::config();
        let openrouter = ProviderRegistry::current();
        println!("{:?}", openrouter.models().await.unwrap());
    }

    #[tokio::test]
    async fn get_single_model() {
        ProviderRegistry::init();
        AppConfig::config();
        let openrouter = ProviderRegistry::current();
        println!("{:?}", openrouter.model("morph/reflex").await.unwrap());
    }

    #[tokio::test]
    async fn test_chat_completion() {
        let mut history = History::new();
        history.set_system_prompt("Simply respond with your name".to_string());
        ProviderRegistry::init();
        ToolRegistry::init();
        AppConfig::config();
        let openrouter = ProviderRegistry::current();
        let _completion = openrouter
            .completion(
                "qwen/qwen4-35b-a3b",
                "none",
                &history,
                "test_session",
                true,
                &[],
                &CancellationToken::new(),
                &|status: Status| println!("{}", status),
                &|partial: PartialMessage| {
                    if let Some(reasoning) = partial.reasoning {
                        print!("{}", reasoning.gray().italic());
                    }
                    if let Some(content) = partial.content {
                        print!("{}", content);
                    }
                    std::io::stdout().flush().unwrap();
                },
            )
            .await
            .unwrap();
    }
}
