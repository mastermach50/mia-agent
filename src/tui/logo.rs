use ratatui::{
    style::Stylize, text::{Line, Span},
};

use crate::{providers::ProviderRegistry, tui::colors::{ACCENT0, ACCENT1}};
use crate::{config::AppConfig, tui::AppState};

pub fn get_logo(state: &AppState) -> Vec<Line<'static>> {
    let provider = ProviderRegistry::current();
    let config = AppConfig::config();
    let provider_name = provider.name();
    let model_name = config.model.name;
    let reasoning = config.model.reasoning;
    
    let context = if state.model.context != 0 {
        format!("{}", state.model.context)
    } else {
        "Unknown".to_string()
    };
    
    let vision = state.model.vision_capable;

    let logo = format!(
        "
    ██┐     ██┐ ██┐   ██┐     Provider : {provider_name}
    ████┐ ████│ ██│ ██┌─██┐   Model    : {model_name}:{reasoning}
    ██┌─██┌─██│ ██│ ██████│   Context  : {context}
    ██│ └─┘ ██│ ██│ ██┌─██│   Vision   : {vision}
    └─┘     └─┘ └─┘ └─┘ └─┘
    "
    );

    let mut out = Vec::new();
    for line in logo.split('\n') {
        let mut colored_line = Line::default();
        for ch in line.chars() {
            let colored_char: Span<'static> = if ['█', '▄', '▀'].contains(&ch) {
                ch.to_string().fg(ACCENT0)
            } else if ['─', '│', '┘', '└', '┌', '┐', '╷', '╶'].contains(&ch) {
                ch.to_string().fg(ACCENT1)
            } else {
                ch.to_string().into()
            };
            colored_line.push_span(colored_char);
        }
        out.push(colored_line);
    }

    out
}
