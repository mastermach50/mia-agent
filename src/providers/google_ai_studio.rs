use std::{env, sync::OnceLock};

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

const NATIVE_MODELS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";

/// Substring phrases that mark non-agent Gemini API models even when they
/// advertise `generateContent`.
const EXCLUDED_PHRASES: &[&str] = &[
    "nano-banana",
    "native-audio",
    "computer-use",
    "deep-research",
];

/// Delimiter-separated ID tokens (`-`, `_`, `.`) that mark models not usable
/// as general text/multimodal chat agents (TTS, image/video/music generation,
/// live/WebSocket audio, STT, embeddings, classifiers, robotics, base weights).
const EXCLUDED_TOKENS: &[&str] = &[
    "tts",
    "image",
    "imagen",
    "audio",
    "live",
    "transcribe",
    "translate",
    "embedding",
    "embeddings",
    "embed",
    "omni",
    "decision",
    "robotics",
    "dialog",
    "realtime",
    "veo",
    "lyria",
    "genie",
    "video",
    "music",
    "speech",
    "voice",
    "pt",
];

static OPENAI_CLIENT: OnceLock<Client> = OnceLock::new();
static NATIVE_CLIENT: OnceLock<Client> = OnceLock::new();

#[derive(Debug)]
pub struct Gemini;

#[async_trait::async_trait]
impl Provider for Gemini {
    fn id(&self) -> &'static str {
        "google_ai_studio"
    }

    fn name(&self) -> &'static str {
        "Google AI Studio (Gemini) (experimental)"
    }

    fn base_url(&self) -> &'static str {
        "https://generativelanguage.googleapis.com/v1beta/openai"
    }

    fn api_key_name(&self) -> &'static str {
        "GOOGLE_AI_STUDIO_API_KEY"
    }

    fn is_available(&self) -> Result<(), String> {
        match env::var(self.api_key_name()) {
            Ok(key) if !key.trim().is_empty() => Ok(()),
            _ => Err(format!("{} not set", self.api_key_name())),
        }
    }

    async fn models(&self) -> Result<Vec<Model>> {
        // Use the native v1beta/models endpoint for richer metadata (displayName,
        // inputTokenLimit, outputTokenLimit, supportedGenerationMethods).
        let client = self.get_native_client();
        let mut models = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let mut request = client.get(NATIVE_MODELS_URL);
            if let Some(token) = &page_token {
                request = request.query(&[("pageToken", token.as_str())]);
            }

            let response = request
                .send()
                .await
                .context("Could not reach Gemini API")?;

            if !response.status().is_success() {
                bail!("Failed to send http request: {}", response.status());
            }

            let content: Value = response.json().await?;
            if let Some(entries) = content["models"].as_array() {
                for entry in entries {
                    if let Some(model) = parse_model_data(entry) {
                        models.push(model);
                    }
                }
            }

            match content["nextPageToken"].as_str().filter(|s| !s.is_empty()) {
                Some(next) => page_token = Some(next.to_string()),
                None => break,
            }
        }

        Ok(models)
    }

    async fn model(&self, id: &str) -> Result<Option<Model>> {
        let model_id = id.strip_prefix("models/").unwrap_or(id);
        let response = self
            .get_native_client()
            .get(format!("{NATIVE_MODELS_URL}/{model_id}"))
            .send()
            .await
            .context("Could not reach Gemini API")?;

        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            bail!("Failed to send http request: {}", response.status());
        }

        let json: Value = response.json().await?;
        Ok(parse_model_data(&json))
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
        let client = self.get_openai_client();
        let vision_capable =
            ProviderRegistry::current_model().is_some_and(|cached| cached.vision_capable);

        let mut payload = json!({
            "messages": history.openai_messages(vision_capable),
            "model": model,
            "stream": stream,
        });

        // Omit reasoning_effort on "default"/"null" so Gemini picks the model default.
        // Note: "none" is supported on Gemini 2.5 models only; Gemini 3/4 reject disabling
        // thinking, and "minimal"/"xhigh" availability varies by model.
        if !reasoning.is_empty() && !matches!(reasoning, "default" | "null") {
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

impl Gemini {
    /// Client for the OpenAI-compatible `/v1beta/openai/*` endpoints (Bearer auth).
    fn get_openai_client(&self) -> Client {
        OPENAI_CLIENT
            .get_or_init(|| {
                let mut headermap = HeaderMap::new();
                headermap.insert(REFERER, mia_referrer());
                headermap.insert(USER_AGENT, mia_user_agent());

                let key = env::var(self.api_key_name()).expect("GEMINI_API_KEY not set");
                let mut auth: HeaderValue = format!("Bearer {}", key.trim())
                    .parse()
                    .expect("GEMINI_API_KEY is not a valid header value");
                auth.set_sensitive(true);
                headermap.insert(AUTHORIZATION, auth);

                Client::builder()
                    .default_headers(headermap)
                    .build()
                    .unwrap()
            })
            .clone()
    }

    /// Separate client for native `/v1beta/models` calls using `x-goog-api-key`
    /// without an `Authorization: Bearer` header (which native endpoints treat as OAuth).
    fn get_native_client(&self) -> Client {
        NATIVE_CLIENT
            .get_or_init(|| {
                let mut headermap = HeaderMap::new();
                headermap.insert(REFERER, mia_referrer());
                headermap.insert(USER_AGENT, mia_user_agent());

                let key = env::var(self.api_key_name()).expect("GEMINI_API_KEY not set");
                let mut api_key: HeaderValue = key
                    .trim()
                    .parse()
                    .expect("GEMINI_API_KEY is not a valid header value");
                api_key.set_sensitive(true);
                headermap.insert("x-goog-api-key", api_key);

                Client::builder()
                    .default_headers(headermap)
                    .build()
                    .unwrap()
            })
            .clone()
    }
}

fn parse_model_data(entry: &Value) -> Option<Model> {
    let supports_generate = entry["supportedGenerationMethods"]
        .as_array()
        .is_some_and(|methods| methods.contains(&json!("generateContent")));
    if !supports_generate {
        return None;
    }

    let raw_name = entry["name"].as_str().unwrap_or_default();
    let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
    if id.is_empty() || !is_agent_usable_model(id, entry) {
        return None;
    }

    let display_name = entry["displayName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(id);

    Some(Model {
        id: id.to_string(),
        name: display_name.to_string(),
        context: entry["inputTokenLimit"].as_u64().unwrap_or_default(),
        max_output_tokens: entry["outputTokenLimit"].as_u64().unwrap_or_default(),
        reasoning_levels: vec![
            "default".to_string(),
            "none".to_string(),
            "minimal".to_string(),
            "low".to_string(),
            "medium".to_string(),
            "high".to_string(),
            "xhigh".to_string(),
        ],
        vision_capable: is_vision_capable(id),
        pricing: None,
    })
}

/// Filters `/v1beta/models` down to text/multimodal chat models usable by an agent.
///
/// The native Gemini `Model` resource does not include `input_modalities` or
/// `output_modalities`, and non-chat models (TTS, image generation, transcription,
/// robotics, decisions) also expose `generateContent`. We combine token-limit
/// sanity checks, model-family prefixes, and token/phrase exclusions.
fn is_agent_usable_model(id: &str, entry: &Value) -> bool {
    if entry["outputTokenLimit"].as_u64() == Some(0) {
        return false;
    }

    let lower = id.to_ascii_lowercase();

    // Only allow general text/multimodal model families; excludes Imagen, Veo,
    // Lyria, Genie, Deep Research, Antigravity, standalone embeddings, etc.
    if !lower.starts_with("gemini-") && !lower.starts_with("gemma-") {
        return false;
    }

    if EXCLUDED_PHRASES.iter().any(|phrase| lower.contains(phrase)) {
        return false;
    }

    if lower
        .split(['-', '_', '.'])
        .any(|token| EXCLUDED_TOKENS.contains(&token))
    {
        return false;
    }

    true
}

/// Best-effort vision detection since `/v1beta/models` omits input modalities.
fn is_vision_capable(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    if lower.starts_with("gemini-") {
        return true;
    }
    if lower.starts_with("gemma-3-") {
        // Gemma 3 1B is text-only; larger Gemma 3 variants accept image input.
        return !lower.starts_with("gemma-3-1b");
    }
    if lower.starts_with("gemma-4-") {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_entry(id: &str, methods: Value, output_limit: u64) -> Value {
        json!({
            "name": format!("models/{id}"),
            "displayName": id,
            "inputTokenLimit": 1_048_576,
            "outputTokenLimit": output_limit,
            "supportedGenerationMethods": methods,
        })
    }

    #[test]
    fn keeps_text_and_multimodal_agent_models() {
        let usable = [
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-helium",
            "gemini-4-hydrogen",
            "gemini-3.8-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-pro-preview",
            "gemini-3-flash-preview",
            "gemini-2.5-flash-lite",
            "gemini-flash-latest",
            "gemma-3-27b-it",
            "gemma-3-4b-it",
            "gemma-3-1b-it",
            "gemma-4-26b-a4b-it",
        ];

        for id in usable {
            let entry = fake_entry(id, json!(["generateContent", "countTokens"]), 65_536);
            assert!(parse_model_data(&entry).is_some(), "expected {id} to be kept");
        }
    }

    #[test]
    fn excludes_non_agent_models_even_with_generate_content() {
        let excluded = [
            // TTS
            "gemini-3.8-flash-tts",
            "gemini-3.8-flash-lite-tts",
            "gemini-3.1-flash-tts-preview",
            "gemini-2.5-flash-preview-tts",
            "gemini-2.5-pro-preview-tts",
            // Image generation / editing
            "gemini-2.5-flash-image",
            "gemini-3-pro-image",
            "gemini-3.1-flash-image",
            "gemini-3.1-flash-lite-image",
            "gemini-nano-banana-2.1",
            "gemini-nano-banana-3",
            "imagen-4.0-generate-001",
            // Audio / Live / STT / Translation
            "gemini-live-1",
            "gemini-live-duplex-1",
            "gemini-4-live",
            "gemini-4-live-translate",
            "gemini-3.8-live",
            "gemini-2.5-flash-native-audio-preview-12-2025",
            "gemini-3.5-transcribe",
            "gemini-transcribe-1",
            "gemini-transcribe-live-1",
            // Video / Music / Worlds
            "gemini-omni-1.2-flash",
            "veo-3.1-generate-preview",
            "lyria-4",
            "genie-4",
            // Specialized / Embeddings / Managed agents / Base weights
            "gemini-embedding-2",
            "gemini-embedding-001",
            "gemini-robotics-er-2-preview",
            "gemini-2.5-computer-use-preview-10-2025",
            "deep-research-preview-04-2026",
            "antigravity-preview-09-2026",
            "gemma-3-27b-pt",
        ];

        for id in excluded {
            let entry = fake_entry(id, json!(["generateContent", "countTokens"]), 65_536);
            assert!(
                parse_model_data(&entry).is_none(),
                "expected {id} to be excluded"
            );
        }

        // Zero output tokens (e.g. Decisions API)
        let decision = fake_entry("gemini-decision-1", json!(["generateContent"]), 0);
        assert!(parse_model_data(&decision).is_none());

        // Missing generateContent
        let embed_only = fake_entry("gemini-custom-test", json!(["embedContent"]), 1024);
        assert!(parse_model_data(&embed_only).is_none());
    }

    #[test]
    fn vision_capability_matches_family() {
        assert!(is_vision_capable("gemini-3.8-flash"));
        assert!(is_vision_capable("gemma-3-27b-it"));
        assert!(is_vision_capable("gemma-4-26b-a4b-it"));
        assert!(!is_vision_capable("gemma-3-1b-it"));
    }
}
