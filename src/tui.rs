use anyhow::Result;

use crate::{
    config::AppConfig,
    sessions::Session,
    system_prompt,
};

pub async fn run(new: bool) -> Result<()> {
    let mut session = if new {
        Session::new(&AppConfig::config().tui.username, "chat", "nil")
    } else {
        Session::load_last_session(&AppConfig::config().tui.username, "chat", "nil")
            .unwrap_or_else(|_e| Session::new(&AppConfig::config().tui.username, "chat", "nil"))
    };

    session
        .history
        .set_system_prompt(system_prompt::tui_system_prompt(None)?);

    Ok(())
}