use std::time::Duration;

use ratatui::{
    style::Stylize,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders},
};
use rust_decimal::Decimal;

use crate::{
    config::AppConfig,
    system_prompt,
    tui::{
        AppState,
        colors::{BLUE, GREEN, RED, YELLOW},
    },
};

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
                .title(Line::from(SPINNER_FRAMES[state.spinner_idx].fg(GREEN)).left_aligned());
        }

        statusbar = statusbar.title(Line::from(state.status.to_string().fg(YELLOW)).left_aligned());
    };

    if state.yolo {
        statusbar = statusbar.title(Line::from("[yolo]".fg(RED)).left_aligned());
    }

    let queued = state.agent_handle.queued_prompt_count();
    if queued > 0 {
        statusbar =
            statusbar.title(Line::from(format!("[{queued} queued]").fg(BLUE)).left_aligned());
    }

    if let Some(start_time) = state.agent_turn_start_time {
        let elapsed_secs = start_time.elapsed().as_secs();
        let readable = humantime::format_duration(Duration::from_secs(elapsed_secs));

        statusbar = statusbar.title(readable.to_string().fg(BLUE).into_right_aligned_line());
    }

    if state.completion_tokens > 0 && state.prompt_tokens > 0 {
        let context_perc_stylized = if state.model.context != 0 {
            let context_percent: f32 =
                state.total_tokens as f32 / state.model.context as f32 * 100.0;
            let context_perc_str = format!("[{:.3}%]", context_percent);

            if context_percent < 75.0 {
                context_perc_str.fg(BLUE)
            } else if (75.0..90.0).contains(&context_percent) {
                context_perc_str.fg(YELLOW)
            } else {
                context_perc_str.fg(RED)
            }
        } else {
            Span::default()
        };

        let cost = if state.total_cost > Decimal::ZERO {
            format!("[${}]", state.total_cost).fg(BLUE)
        } else {
            Span::default()
        };

        statusbar = statusbar.title(
            Line::from(vec![
                "(".fg(YELLOW),
                "↑".fg(GREEN),
                state.prompt_tokens.to_string().fg(BLUE),
                "|".fg(YELLOW),
                "↓".fg(GREEN),
                state.completion_tokens.to_string().fg(BLUE),
                "|".fg(YELLOW),
                "≈".fg(GREEN),
                state.total_tokens.to_string().fg(BLUE),
                context_perc_stylized,
                ")".fg(YELLOW),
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

    let mode = if state.no_tools {
        " No Tools ".reversed()
    } else {
        if state.plan_mode {
            " Plan ".black().bold().bg(BLUE)
        } else {
            " Build ".black().bold().bg(YELLOW)
        }
    };

    let cwd = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .to_string()
        .fg(GREEN);

    let agents_md = if system_prompt::has_agents_file() {
        "[AGENTS.md]".fg(RED)
    } else {
        Span::default()
    };

    statusbar = statusbar.title(vec![mode, " ".into(), cwd, " ".into(), agents_md]);

    let provider = AppConfig::config().model.provider;
    let model = AppConfig::config().model.id;
    let reasoning = AppConfig::config().model.reasoning;
    statusbar = statusbar
        .title(Line::from(format!("{provider}/{model}:{reasoning}").fg(YELLOW)).right_aligned());

    statusbar
}
