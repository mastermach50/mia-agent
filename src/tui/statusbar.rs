use std::time::Duration;

use ratatui::{
    style::Stylize,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders},
};
use rust_decimal::Decimal;

use crate::{config::AppConfig, tui::AppState};

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn create_top_statusbar(state: &AppState) -> Block<'static> {
    let border_type = if state.auto_scroll {
        BorderType::Thick
    } else {
        BorderType::HeavyDoubleDashed
    };

    let mut statusbar = Block::new().border_type(border_type).borders(Borders::TOP);

    if !state.status.is_empty() {
        if state.permission_request.is_none() {
            statusbar = statusbar
                .title(Line::from(SPINNER_FRAMES[state.spinner_idx].green()).left_aligned());
        }

        statusbar = statusbar.title(Line::from(state.status.to_string().yellow()).left_aligned());
    };

    if state.yolo {
        statusbar = statusbar.title(Line::from("[yolo]".red()).left_aligned());
    }

    if let Some(start_time) = state.agent_turn_start_time {
        let elapsed_secs = start_time.elapsed().as_secs();
        let readable = humantime::format_duration(Duration::from_secs(elapsed_secs));

        statusbar = statusbar.title(readable.to_string().blue().into_right_aligned_line());
    }

    if state.completion_tokens > 0 && state.prompt_tokens > 0 {
        let context_perc_stylized = if state.context != 0 {
            let context_percent: f32 = state.total_tokens as f32 / state.context as f32 * 100.0;
            let context_perc_str = format!("[{:.3}%]", context_percent);

            if context_percent < 75.0 {
                context_perc_str.blue()
            } else if (75.0..90.0).contains(&context_percent) {
                context_perc_str.yellow()
            } else {
                context_perc_str.red()
            }
        } else {
            Span::default()
        };
        
        let cost = if state.total_cost > Decimal::ZERO {
            format!("[${}]", state.total_cost).blue()
        } else {
            Span::default()
        };

        statusbar = statusbar.title(
            Line::from(vec![
                "(".yellow(),
                "↑".green(),
                state.prompt_tokens.to_string().blue(),
                "|".yellow(),
                "↓".green(),
                state.completion_tokens.to_string().blue(),
                "|".yellow(),
                "≈".green(),
                state.total_tokens.to_string().blue(),
                context_perc_stylized,
                ")".yellow(),
                cost,
            ])
            .right_aligned(),
        );
    }

    statusbar
}

pub fn create_bottom_statusbar(state: &AppState) -> Block<'static> {
    let mut statusbar = Block::new()
        .border_type(BorderType::Thick)
        .borders(Borders::TOP);

    let mode = if state.plan_mode {
        " Plan ".black().on_blue()
    } else {
        " Build ".black().on_yellow()
    };

    let cwd = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .to_string();
    statusbar = statusbar.title(vec![mode, " ".into(), Span::from(cwd).green()]);

    let provider = AppConfig::config().model.provider;
    let model = AppConfig::config().model.name;
    let reasoning = AppConfig::config().model.reasoning;
    statusbar = statusbar
        .title(Line::from(format!("{provider}/{model}:{reasoning}").yellow()).right_aligned());

    statusbar
}
