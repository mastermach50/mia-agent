use std::io::{Write, stdin, stdout};

use anyhow::Result;
use ratatui::style::Stylize;

use crate::{config::AppConfig, sessions::Session, system_prompt};

pub async fn run(new: bool) -> Result<()> {
    let mut session = if new {
        println!("{}> Creating new session.", "Harness".cyan());
        Session::new(&AppConfig::config().tui.username, "chat", "nil")
    } else {
        if let Ok(session) =
            Session::load_last_session(&AppConfig::config().tui.username, "chat", "nil")
        {
            println!("{}> Loaded last session.", "Harness".cyan());
            session
        } else {
            println!(
                "{}> Could not load last session, creating new one.",
                "Harness".cyan()
            );
            Session::new(&AppConfig::config().tui.username, "chat", "nil")
        }
    };

    session
        .history
        .set_system_prompt(system_prompt::tui_system_prompt(None)?);

    loop {
        let mut prompt = String::new();
        print!("> ");
        stdout().flush()?;
        stdin().read_line(&mut prompt)?;

        if prompt.trim() == "/exit" {
            break;
        }
    }

    Ok(())
}
