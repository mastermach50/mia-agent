use std::fs;

use anyhow::{Context, Result};
use ratatui_textarea::TextArea;
use toml_edit::value;

use crate::{config::AppConfig, tui::AppState};

const COMMANDS: [(&str, &str); 8] = [
    ("new", "Start a new session"),
    ("delete", "Delete the current session"),
    ("reasoning", "Toggle reasoning display"),
    ("tooloutput", "Toggle tool output display"),
    ("redraw", "Redraw the TUI"),
    ("clear", "Clear the tui history"),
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

pub fn execute_command(state: &mut AppState, command: &str) -> Result<()> {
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
        "redraw" => {
            state.redraw = true;
        }
        "clear" => {
            state.tui_history.clear()?;
            state.send_harness_message("Cleared TUI History")?;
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
