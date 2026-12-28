use std::fs;

use anyhow::{Context, Result};
use ratatui_textarea::TextArea;
use toml_edit::value;

use crate::{
    config::AppConfig,
    model_picker,
    providers::{ProviderRegistry, Role},
    tui::AppState,
};

const COMMANDS: [(&str, &str); 11] = [
    ("new", "Start a new session"),
    ("delete", "Delete the current session"),
    ("reasoning", "Toggle reasoning display"),
    ("tooloutput", "Toggle tool output display"),
    ("copylast", "Copy the last message from the agent"),
    ("model", "Change the model being used"),
    ("redraw", "Redraw the TUI"),
    ("clear", "Clear the tui history"),
    ("unpaste", "Remove all pasted items"),
    ("yolo", "Toggle yolo mode"),
    ("help", "Show this help message"),
];

pub fn is_command(input: &TextArea<'static>) -> Option<&'static str> {
    if input.lines().len() > 1 {
        return None;
    }
    let input = input.lines().join("");
    if input.starts_with("/") && !input.starts_with("//") {
        for command in COMMANDS {
            if input.trim() == "/".to_owned() + command.0 {
                return Some(command.0);
            }
        }
        return None;
    } else {
        return None;
    }
}

pub async fn execute_command(state: &mut AppState, command: &str) -> Result<()> {
    match command {
        "new" => {
            state.reset_tui()?;
            state.send_harness_message("Created new session")?;
        }
        "delete" => {
            let old_session_path = AppConfig::tree()
                .sessions_dir
                .join(state.session.id.clone() + ".json");
            state.reset_tui()?;
            if fs::exists(&old_session_path)? {
                fs::remove_file(&old_session_path).context(format!(
                    "Failed to remove old session {}",
                    old_session_path.to_string_lossy()
                ))?;
            };
            state.send_harness_message("Deleted old session, created new one")?;
        }
        "reasoning" => {
            let show = !AppConfig::config().tui.show_reasoning;
            AppConfig::edit_exact(|c| {
                c["tui"]["show_reasoning"] = value(show);
            })?;
            state.re_render_messages()?
        }
        "tooloutput" => {
            let show = !AppConfig::config().tui.show_tool_output;
            AppConfig::edit_exact(|c| {
                c["tui"]["show_tool_output"] = value(show);
            })?;
            state.re_render_messages()?
        }
        "copylast" => {
            let mut copied = false;
            for message in state.session.history.messages.iter().rev() {
                if message.role == Role::Assistant
                    && let Some(content) = message.content.clone()
                {
                    let mut clipboard = arboard::Clipboard::new()?;
                    clipboard.set().text(content)?;
                    copied = true;
                }
            }
            if copied {
                state.send_harness_message("Message copied to clipboard")?;
            } else {
                state.send_harness_message("No previous agent message found")?;
            }
        }
        "model" => {
            model_picker::model_picker(true).await?;
            AppConfig::reload()?;
            if let Ok(model) = ProviderRegistry::current()
                .model(&AppConfig::config().model.name)
                .await
                && let Some(model) = model
            {
                ProviderRegistry::cache_current_model(model.clone());
                state.model = model;
            }
            state.redraw = true;
            state.re_render_messages()?; // To update the info in the logo
        }
        "redraw" => {
            state.redraw = true;
        }
        "clear" => {
            state.tui_history.clear()?;
            state.send_harness_message("Cleared TUI History")?;
        }
        "unpaste" => {
            state.pastebar.clear();
        }
        "yolo" => {
            state.yolo = !state.yolo;
        }
        "help" => {
            let mut out = String::new();
            COMMANDS.iter().for_each(|(c, msg)| {
                out.push_str(&format!("{c:12} {msg}\n"));
            });
            state.send_harness_message(&out)?;
        }
        _ => {
            state.send_harness_message("Invalid command")?;
        }
    }

    Ok(())
}
