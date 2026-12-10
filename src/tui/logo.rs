use anyhow::Result;
use ratatui::{
    style::Stylize,
    text::{Line, Span},
};

use crate::providers::ProviderRegistry;
use crate::{config::AppConfig, tui::AppState};

pub fn get_logo(state: &AppState) -> Vec<Line<'static>> {
    let provider = ProviderRegistry::current();
    let config = AppConfig::config();
    let provider_name = provider.name();
    let model_name = config.model.name;
    let reasoning = config.model.reasoning;
    let context = if state.context != 0 {
        format!("{}", state.context)
    } else {
        "Unknown".to_string()
    };

    let logo = format!(
        "
    ██┐     ██┐ ██┐   ██┐     Provider  : {provider_name}
    ████┐ ████│ ██│ ██┌─██┐   Model     : {model_name}
    ██┌─██┌─██│ ██│ ██████│   Reasoning : {reasoning}
    ██│ └─┘ ██│ ██│ ██┌─██│   Context   : {context}
    └─┘     └─┘ └─┘ └─┘ └─┘
    "
    );

    let mut out = Vec::new();
    for line in logo.split('\n') {
        let mut colored_line = Line::default();
        for ch in line.chars() {
            let colored_char: Span<'static> = if ['█', '▄', '▀'].contains(&ch) {
                ch.to_string().magenta()
            } else if ['─', '│', '┘', '└', '┌', '┐', '╷', '╶'].contains(&ch) {
                ch.to_string().light_green()
            } else {
                ch.to_string().into()
            };
            colored_line.push_span(colored_char);
        }
        out.push(colored_line);
    }

    out
}
