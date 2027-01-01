use anyhow::{Context, Result};
use chrono::Local;
use log::{debug, trace, warn};
use std::{fs, path::PathBuf};

use crate::{config::AppConfig, providers::ProviderRegistry};

const DEFAULT_SOUL: &'static str = include_str!("./defaults/soul.md");
const SYSTEM_PROMPT: &'static str = include_str!("./defaults/system_prompt.md");

// TODO setup caching of system prompt
/// Get the updated system prompt
/// System Prompt + Memory + Soul + Special Instructions
pub fn get_system_prompt(only_soul: bool) -> Result<String> {
    let mut system_prompt = SYSTEM_PROMPT.to_string();

    if !only_soul {
        // System Prompt
        let model_name = ProviderRegistry::current_model()
            .context("Failed to get current model")?
            .name;
        let executable = std::env::current_exe()
            .context("Failed to get current executable")?
            .into_string()
            .ok()
            .context("Failed to parse current executable as string")?;
        let config_root = AppConfig::tree()
            .mia_dir
            .into_string()
            .ok()
            .context("Failed to parse config root as string")?;
        let os_info = os_info::get().to_string();
        let cwd = std::env::current_dir()
            .context("Failed to get current dir")?
            .into_string()
            .ok()
            .context("Failed to parse current dir as string")?;
        let date_and_hour = Local::now().format("%a, %d %b %Y %I%p %z").to_string();

        system_prompt = system_prompt.replace("{{MODEL_NAME}}", &model_name);
        system_prompt = system_prompt.replace("{{EXECUTABLE}}", &executable);
        system_prompt = system_prompt.replace("{{CONFIG_ROOT}}", &config_root);
        system_prompt = system_prompt.replace("{{OS_INFO}}", &os_info);
        system_prompt = system_prompt.replace("{{CWD}}", &cwd);
        system_prompt = system_prompt.replace("{{DATE_AND_HOUR}}", &date_and_hour);

        // Memory
        let user_memory_file = AppConfig::tree().user_memory_file.clone();
        let user_memory_path = user_memory_file.to_string_lossy();
        let user_memory = parse_memory_file(&user_memory_file)?;
        let system_memory_file = AppConfig::tree().system_memory_file.clone();
        let system_memory_path = system_memory_file.to_string_lossy();
        let system_memory = parse_memory_file(&system_memory_file)?;

        system_prompt = system_prompt.replace("{{USER_MEMORY_PATH}}", &user_memory_path);
        system_prompt = system_prompt.replace("{{USER_MEMORY}}", &user_memory);
        system_prompt = system_prompt.replace("{{SYSTEM_MEMORY_PATH}}", &system_memory_path);
        system_prompt = system_prompt.replace("{{SYSTEM_MEMORY}}", &system_memory);

        system_prompt.push_str("\n\n---\n\n");

        if system_prompt.contains("{{") && system_prompt.contains("}}") {
            warn!("Template variables might be present in the system prompt");
        }
    }

    // Soul
    if !AppConfig::tree().soul_file.exists() {
        fs::write(&AppConfig::tree().soul_file, DEFAULT_SOUL)
            .context("Failed to create soul file")?;
    };
    let soul =
        fs::read_to_string(&AppConfig::tree().soul_file).context("Failed to read soul file")?;
    system_prompt.push_str(&soul);

    // Special Instructions
    if let Ok(agents_md) = fs::read_to_string("AGENTS.md") {
        system_prompt.push_str("\n\n---\n\n");
        system_prompt.push_str("# Repository Instructions (AGENTS.md)\n");
        system_prompt.push_str(&agents_md);
    }

    trace!("Retrieved system prompt");

    Ok(system_prompt)
}

pub fn tui_system_prompt(help_msg: Option<&str>, only_soul: bool) -> Result<String> {
    let mut system_prompt = get_system_prompt(only_soul)?;
    system_prompt.push_str(&indoc::formatdoc! {"
        # Terminal Interface Session
        Active TUI User: {}
        ", AppConfig::config().tui.username});
    system_prompt.push('\n');
    if let Some(help_msg) = help_msg {
        system_prompt.push_str("User's available TUI commands:\n");
        system_prompt.push_str(help_msg);
        system_prompt.push('\n');
    }
    Ok(system_prompt)
}

/// Check if the current folder contains an AGENTS.md file
pub fn has_agents_file() -> bool {
    fs::exists("AGENTS.md").unwrap_or_default()
}

// Parse the memory to a bullet list
// Alse creates the memory file if it doesn't exist
pub fn parse_memory_file(memory_file_path: &PathBuf) -> Result<String> {
    if !memory_file_path.exists() {
        fs::File::create(memory_file_path).context("Failed to create user memory file")?;
        debug!("Created user memory file {:?}", memory_file_path);
    }

    let parsed = fs::read_to_string(memory_file_path)
        .context("Failed to read user memory file")?
        .lines()
        .filter(|&l| l != "§")
        // .map(|l| "- ".to_owned() + l)
        .collect::<Vec<&str>>()
        .join("\n");

    if parsed.is_empty() {
        Ok("(empty)".to_string())
    } else {
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn system_prompt() {
        ProviderRegistry::init();
        AppConfig::validate_config().await.unwrap();
        let system_prompt = get_system_prompt(false).unwrap();
        println!("{system_prompt}");
    }
}
