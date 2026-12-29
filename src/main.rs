#![feature(file_buffered)]

use std::{
    fs::{self, File},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use clap::Parser;
use crossterm::style::{Stylize, available_color_count};
use env_logger::Env;
use tabled::{Table, settings::Style};

mod agent_loop;
mod agent_tools;
mod cli;
mod config;
// mod gui;
mod model_picker;
mod providers;
mod sessions;
mod system_prompt;
mod tui;

use agent_tools::ToolRegistry;
use cli::Cli;
use config::AppConfig;
use log::info;

use crate::{agent_tools::PermissionClass, providers::ProviderRegistry, sessions::list_sessions};

#[tokio::main]
async fn main() -> Result<()> {
    // Setup logging
    let env = Env::new().filter_or("MIA_LOG", "off,mia_agent=error");
    env_logger::init_from_env(env);

    // Parse CLI args
    let cli = Cli::parse();

    // Load ~/.mia/.env into the process environment before anything that
    // reads env vars (tool availability checks, providers, ...) runs.
    AppConfig::init_env()?;

    // AppConfig autoloads on first config() call

    // Load providers
    ProviderRegistry::init();

    // Load agent tools
    ToolRegistry::init();

    match cli.sub_command {
        cli::SubCommands::Memory { sub_command } => match sub_command {
            cli::MemorySubCommands::Show => {
                let user_memory = fs::read_to_string(AppConfig::tree().user_memory_file)
                    .context("Failed to read user memory file")?
                    .lines()
                    .filter(|&f| f != "§")
                    .map(|l| "- ".to_owned() + l)
                    .collect::<Vec<String>>()
                    .join("\n");
                let system_memory = fs::read_to_string(AppConfig::tree().system_memory_file)
                    .context("Failed to read system memory file")?
                    .lines()
                    .filter(|&f| f != "§")
                    .map(|l| "- ".to_owned() + l)
                    .collect::<Vec<String>>()
                    .join("\n");

                println!("{}\n---", "User Memory".blue().bold());
                println!("{user_memory}");
                println!();
                println!("{}\n---", "System Memory".blue().bold());
                println!("{system_memory}");
            }
            cli::MemorySubCommands::Clear => {
                let clear = inquire::Confirm::new("Clear both user and system memory?")
                    .with_default(false)
                    .prompt()?;
                if clear {
                    File::create(AppConfig::tree().user_memory_file)?;
                    File::create(AppConfig::tree().system_memory_file)?;
                    println!("User and system memory cleared");
                }
            }
        },
        cli::SubCommands::Model => {
            model_picker::model_picker(false).await?;
        }

        // Some(cli::SubCommands::Model { sub_command }) => match sub_command {
        //     Some(cli::ModelSubCommands::List(_args)) => {
        //         todo!()
        //     }
        //     Some(cli::ModelSubCommands::Show) => {
        //         println!("Model     : {}", AppConfig::config().model.name);
        //         println!("Reasoning : {}", AppConfig::config().model.reasoning);
        //     }
        //     None => {
        //         println!("No subcommand provided. Use --help for usage.");
        //     }
        // },
        cli::SubCommands::Session { sub_command } => match sub_command {
            cli::SessionSubCommands::List => {
                let sessions = list_sessions(true)?;
                if sessions.is_empty() {
                    println!("No sessions found.");
                } else {
                    let table = Table::builder(sessions);
                    println!("{}", table.build().with(Style::rounded()));
                }
            }
            cli::SessionSubCommands::Clear => {
                let clear = inquire::Confirm::new("Clear all sessions?")
                    .with_default(false)
                    .prompt()?;
                if clear {
                    let sessions_dir = AppConfig::tree().sessions_dir.clone();
                    for file in sessions_dir.read_dir()? {
                        let file = file?;
                        std::fs::remove_file(file.path()).context(format!(
                            "Failed to delete {}",
                            file.file_name().to_string_lossy()
                        ))?;
                    }
                    println!("All sessions cleared.");
                }
            }
        },
        // Some(cli::SubCommands::Setup(_args)) => {
        //     todo!()
        // }
        cli::SubCommands::TerminalCheck => {
            let keyboard_enhancements = crossterm::terminal::supports_keyboard_enhancement()?;
            println!(
                "Keyboard Enhancements: {}",
                if keyboard_enhancements {
                    "yes".green()
                } else {
                    "no".red()
                }
            );
            println!(
                "NerdFont: {}{}",
                " ".green(),
                "(is a green check visible?)".italic().dark_grey()
            );
            println!(
                "Truecolor: {}",
                if available_color_count() == u16::MAX {
                    "yes".green()
                } else {
                    "no".red()
                }
            )
        }
        cli::SubCommands::Bootleg { sub_command } => match sub_command {
            cli::BootlegSubCommands::Login => {
                providers::bootleg_claude::bootleg_login()?;
            }
        },
        cli::SubCommands::Tools => {
            let _ = AppConfig::validate_config().await; // Current model needs to be resolved for vision capability but don't error out if config is invalid
            println!("Available Tools:");
            println!(
                "{} | {} | {}",
                "r - ReadOnly".green(),
                "w - Write".yellow(),
                "x - Execute".red()
            );
            for (tool_name, permission, is_available, reason) in ToolRegistry::tools_status() {
                let permission = match permission {
                    PermissionClass::ReadOnly => "r".green(),
                    PermissionClass::Write => "w".yellow(),
                    PermissionClass::Execute => "x".red(),
                };
                println!(
                    "{} {} {:15} {} {}",
                    permission,
                    ToolRegistry::tool_icon(&tool_name).blue(),
                    tool_name,
                    if is_available {
                        "✔".green()
                    } else {
                        "✘".red()
                    },
                    reason.red()
                );
            }
        }
        cli::SubCommands::Tui {
            new,
            resume,
            no_tools,
            no_system_prompt,
            soul,
        } => {
            AppConfig::validate_config().await?;

            if let Some(path) = soul {
                let path = PathBuf::from(path);
                if !path.exists() {
                    bail!("The given soul path doesn't exist: {}", path.display())
                } else if !path.is_file() {
                    bail!("The given soul path is not a file: {}", path.display())
                }

                AppConfig::edit_tree(|c| c.soul_file = path, false)?;
            }

            info!("Starting TUI...");
            if new {
                tui::run(tui::StartType::New, no_tools, no_system_prompt).await?;
            } else if let Some(id) = resume {
                tui::run(tui::StartType::Resume(id), no_tools, no_system_prompt).await?;
            } else {
                tui::run(tui::StartType::Last, no_tools, no_system_prompt).await?;
            }
        } // cli::SubCommands::Gui { new } => {
          //     info!("Starting GUI...");
          //     gui::run(new).await?;
          // }
    }

    Ok(())
}
