use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use log::debug;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::BufReader;
use tabled::Tabled;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::providers::{Completion, History, Message, ProviderRegistry, Role};

const SESSION_VERSION: &str = "2";

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Session {
    pub version: String,
    pub id: String,
    pub title: String,
    pub owner: String,
    pub platform: String,
    pub channel: String,
    pub created: DateTime<Local>,
    pub modified: DateTime<Local>,
    pub history: History,
}

#[derive(Tabled, Deserialize, Clone, Default)]
pub struct PartialSession {
    #[tabled(skip)]
    pub version: String,
    #[tabled(rename = "ID")]
    pub id: String,
    #[tabled(rename = "Title")]
    pub title: String,
    #[tabled(rename = "Owner")]
    pub owner: String,
    #[tabled(skip)]
    pub platform: String,
    #[tabled(rename = "Channel")]
    pub channel: String,
    #[tabled(skip)]
    #[allow(unused)]
    pub created: DateTime<Local>,
    #[tabled(rename = "Modified")]
    pub modified: DateTime<Local>,
    // History not included
}

impl Session {
    pub fn new(owner: &str, platform: &str, channel: &str) -> Self {
        let session = Session {
            version: SESSION_VERSION.to_string(),
            id: Uuid::now_v7().to_string(),
            title: String::new(),
            owner: owner.to_string(),
            platform: platform.to_string(),
            channel: channel.to_string(),
            created: Local::now(),
            modified: Local::now(),
            history: History::new(),
        };

        debug!("New session created");

        session
    }

    pub fn save(&mut self) -> Result<()> {
        self.modified = Local::now();

        let filename = self.id.clone() + ".json";
        let session_dir = AppConfig::tree().sessions_dir.clone();
        let filepath = session_dir.join(&filename);

        fs::write(
            &filepath,
            serde_json::to_string_pretty(self).context("Failed to serialize session")?,
        )
        .context("Failed to save session file")?;

        debug!("Saved session to {:?}", filepath);

        Ok(())
    }

    pub fn load(id: &str) -> Result<Self> {
        let session_file = AppConfig::tree().sessions_dir.join(id.to_owned() + ".json");
        let session: Session = serde_json::from_str(
            &fs::read_to_string(&session_file).context("Failed to read session file")?,
        )
        .context("Failed to deserialize session")?;

        debug!("Loaded session from {:?}", session_file);

        Ok(session)
    }

    pub fn load_last_session(owner: &str, platform: &str, channel: &str) -> Result<Self> {
        let last_session = list_sessions(false)?
            .into_iter()
            .filter(|s| s.owner == owner && s.platform == platform && s.channel == channel)
            .max_by_key(|s| s.id.clone());

        if let Some(session) = last_session {
            Session::load(&session.id)
        } else {
            debug!("No existing session found for ({owner}, {channel})");
            anyhow::bail!("No existing session found for ({owner}, {channel})");
        }
    }

    pub fn get_extended_session_id(&self) -> String {
        let mut extended_session_id = format!(
            "{}@mia-agent_{}:{}_{}",
            self.owner, self.platform, self.channel, self.id
        );
        extended_session_id.truncate(256);
        extended_session_id
    }

    pub async fn generate_title(history: &History, session_id: &str, callback: &dyn Fn(&str)) {
        let first_user_message = history.messages.iter().find(|m| m.role == Role::User);

        if let Some(first_user_message) = first_user_message
            && let Some(first_prompt) = first_user_message.clone().content
        {
            let history = History {
                messages: vec![
                    Message::new(
                        Role::System,
                        "The user will send the first message in a chat history. Only respond with a suitable title for the chat and nothing else. No context, labelling etc",
                    ),
                    Message::new(Role::User, first_prompt),
                ],
            };

            let result = ProviderRegistry::current()
                .completion(
                    &AppConfig::config().model.name,
                    "none",
                    &history,
                    session_id,
                    false,
                    false,
                    &CancellationToken::new(),
                    &|_| {},
                    &|_| {},
                )
                .await;

            if let Ok(completion) = result
                && let Completion::Completed(message) = completion
                && let Some(content) = message.content
            {
                callback(&content);
            };
        };
    }
}

pub fn list_sessions(keep_invalid: bool) -> Result<Vec<PartialSession>> {
    let sessions_dir = AppConfig::tree().sessions_dir.clone();
    let mut sessions = Vec::new();

    for file in sessions_dir.read_dir()?.flatten() {
        if let Ok(session) = serde_json::from_reader::<BufReader<File>, PartialSession>(
            File::open_buffered(file.path())?,
        ) && session.version == SESSION_VERSION
        {
            sessions.push(session);
        } else if keep_invalid {
            let invalid_session = PartialSession {
                id: format!("INVALID SESSION: {}", file.file_name().to_string_lossy()),
                ..Default::default()
            };

            sessions.push(invalid_session);
        }
    }

    Ok(sessions)
}
