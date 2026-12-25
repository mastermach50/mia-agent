use std::{sync::Arc, time::Duration};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame, layout::{Constraint, Direction, Layout, Rect}, style::{Style, Styled, Stylize}, text::{Line, Span, ToLine}, widgets::{Block, Borders, List, ListItem, ListState, Widget},
};
use rust_decimal::Decimal;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use toml_edit::value;

use crate::{
    config::AppConfig,
    providers::{Model, Provider, ProviderRegistry},
};

pub async fn model_picker() -> Result<()> {
    let mut state = ModelPickerState::new();

    let mut terminal = ratatui::init();

    while !state.quit {
        if state.redraw {
            terminal.clear()?;
            state.redraw = false;
        }

        // This order is important because the list_state index clamping happens
        // inside the draw function and it needs to come before update
        terminal.draw(|f| state.draw_frame(f))?;
        state.update()?;
        state.handle_input()?;
        state.handle_events().await?;
    }

    ratatui::restore();

    if state.completed_selection {
        println!("Selected Model");
        println!("Provider  : {}", AppConfig::config().model.provider);
        println!("Model     : {}", AppConfig::config().model.name);
        println!("Reasoning : {}", AppConfig::config().model.reasoning);
    } else {
        println!("Model not updated");
    }

    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum FetchStatus {
    NotFetched,
    Fetching,
    Fetched,
    Failed,
}

#[derive(Clone)]
struct ProviderDataItem {
    provider: Arc<dyn Provider>,
    name: String,
    available: Result<(), String>,
    models: Vec<Model>,
    models_fetched: FetchStatus,
    model_list_state: ListState,
}

enum ModelPickerEvent {
    FetchedModels(String, Result<Vec<Model>>),
}

struct ModelPickerState {
    providers: Vec<ProviderDataItem>,

    tx: UnboundedSender<ModelPickerEvent>,
    rx: UnboundedReceiver<ModelPickerEvent>,

    selected_col: u32,
    provider_list_state: ListState,

    redraw: bool,
    quit: bool,
    completed_selection: bool,
}

impl ModelPickerState {
    fn new() -> Self {
        let mut providers = Vec::new();
        ProviderRegistry::all().into_iter().for_each(|p| {
            providers.push(ProviderDataItem {
                provider: p.to_owned(),
                name: p.name().to_string(),
                available: p.is_available(),
                models: Vec::new(),
                models_fetched: FetchStatus::NotFetched,
                model_list_state: ListState::default(),
            });
        });
        let (tx, rx) = mpsc::unbounded_channel();

        Self {
            providers,

            tx,
            rx,

            selected_col: 0,
            provider_list_state: ListState::default().with_selected(Some(0)),

            redraw: false,
            quit: false,
            completed_selection: false,
        }
    }

    fn update(&mut self) -> Result<()> {
        let selected_provider_idx = self.provider_list_state.selected().unwrap_or_default();
        let provider_data = &mut self.providers[selected_provider_idx];

        if provider_data.models_fetched == FetchStatus::NotFetched {
            let provider = provider_data.provider.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let _ = tx.send(ModelPickerEvent::FetchedModels(
                    provider.id().to_string(),
                    provider.models().await,
                ));
            });
            provider_data.models_fetched = FetchStatus::Fetching;
        }

        Ok(())
    }

    fn draw_frame(&mut self, frame: &mut Frame) {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(30),
                Constraint::Percentage(70),
            ])
            .split(frame.area());

        let providers_area = chunks[0];
        let models_area = chunks[1];

        let selected_col_highlight_style = Style::default().blue().reversed();
        let unselected_col_highlight_style = Style::default().reversed();

        // Providers
        let providers_list = self
            .providers
            .iter()
            .map(|provider_data| {
                if provider_data.available.is_ok() {
                    ListItem::new(provider_data.name.as_str())
                } else {
                    ListItem::new(provider_data.name.as_str().italic().gray())
                }
            })
            .collect::<Vec<ListItem>>();
        let widget = List::new(providers_list)
            .block(
                Block::new()
                    .title("Providers".bold().blue())
                    .borders(Borders::RIGHT),
            )
            .highlight_style(if self.selected_col == 0 {
                selected_col_highlight_style
            } else {
                unselected_col_highlight_style
            });

        frame.render_stateful_widget(widget, providers_area, &mut self.provider_list_state);

        // Models
        let mut selected_provider =
            self.providers[self.provider_list_state.selected().unwrap_or_default()].clone();
        let models_list: Vec<ListItem> = if selected_provider.available.is_ok() {
            match selected_provider.models_fetched {
                FetchStatus::Fetched if !selected_provider.models.is_empty() => selected_provider
                    .models
                    .iter()
                    .map(|m| get_model_list_item(m, models_area.width))
                    .collect::<Vec<ListItem>>(),
                FetchStatus::Fetched => {
                    vec![ListItem::from("No models found".italic())]
                }
                FetchStatus::Fetching | FetchStatus::NotFetched => {
                    vec![ListItem::from("Fetching models...".italic())]
                }
                FetchStatus::Failed => {
                    vec![ListItem::from("Failed to fetch models".red())]
                }
            }
        } else {
            vec![ListItem::from(
                format!(
                    "Provider not available: {}",
                    selected_provider.available.unwrap_err()
                )
                .red(),
            )]
        };

        let widget = List::new(models_list)
            .block(
                Block::new()
                    .title("Models".bold().blue())
                    .borders(Borders::RIGHT),
            )
            .highlight_style(if self.selected_col == 1 {
                selected_col_highlight_style
            } else {
                unselected_col_highlight_style
            });

        frame.render_stateful_widget(widget, models_area, &mut selected_provider.model_list_state);
    }

    fn submit(&mut self) -> Result<()> {
        let selected_provider_idx = self.provider_list_state.selected().unwrap();
        let selected_model_idx = self.providers[selected_provider_idx]
            .model_list_state
            .selected()
            .unwrap();

        let item = &self.providers[selected_provider_idx];

        if item.available.is_ok()
            && let Some(model) = item.models.get(selected_model_idx)
        {
            AppConfig::edit_exact(|doc| {
                doc["model"]["provider"] = value(item.provider.id());
                doc["model"]["name"] = value(&model.id);
            })?;

            self.quit = true;
            self.completed_selection = true;
        }

        Ok(())
    }

    fn handle_input(&mut self) -> Result<()> {
        if !event::poll(Duration::from_millis(15))? {
            return Ok(());
        }
        if let Event::Key(key_event) = event::read()?
            && key_event.kind == KeyEventKind::Press
        {
            match (key_event.modifiers, key_event.code) {
                (KeyModifiers::NONE, KeyCode::Up) => {
                    if self.selected_col == 0 {
                        self.provider_list_state.select_previous();
                    } else if self.selected_col == 1 {
                        self.providers[self.provider_list_state.selected().unwrap()]
                            .model_list_state
                            .select_previous();
                    }
                }
                (KeyModifiers::NONE, KeyCode::Down) => {
                    if self.selected_col == 0 {
                        self.provider_list_state.select_next();
                    } else if self.selected_col == 1 {
                        self.providers[self.provider_list_state.selected().unwrap()]
                            .model_list_state
                            .select_next();
                    }
                }
                (KeyModifiers::NONE, KeyCode::Left) => {
                    self.selected_col = self.selected_col.saturating_sub(1);
                }
                (KeyModifiers::NONE, KeyCode::Right) => {
                    let selected_provider = &self.providers[self.provider_list_state.selected().unwrap_or_default()];
                    if selected_provider.models_fetched == FetchStatus::Fetched {
                        self.selected_col += 1;
                        self.selected_col = self.selected_col.clamp(0, 2);
                    }
                }
                (KeyModifiers::NONE, KeyCode::Esc) => {
                    self.quit = true;
                }
                (KeyModifiers::CONTROL, KeyCode::Char('c')) => {
                    self.quit = true;
                }
                (KeyModifiers::NONE, KeyCode::Enter) if self.selected_col == 1 => {
                    self.submit()?;
                }
                _ => {}
            }
        }

        Ok(())
    }

    async fn handle_events(&mut self) -> Result<()> {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                ModelPickerEvent::FetchedModels(provider_id, models) => {
                    self.providers.iter_mut().for_each(|item| {
                        if item.provider.id() == provider_id {
                            match models.as_ref() {
                                Ok(models) => {
                                    item.models_fetched = FetchStatus::Fetched;
                                    item.models = models.clone();
                                    item.model_list_state = ListState::default().with_selected(Some(0));
                                }
                                _ => {
                                    item.models_fetched = FetchStatus::Failed;
                                    item.models = Vec::new();
                                }
                            }
                        }
                    });
                }
            };
        }
        Ok(())
    }
}

fn get_model_list_item(model: &Model, width: u16) -> ListItem {
    let name = Span::from(model.name.clone());
    let pricing = if let Some(pricing) = &model.pricing {
        let input_mtok_style = match pricing.input_mtok().as_f64() {
             1.0.. => Style::default().red(),
             0.5..1.0 => Style::default().yellow(),
             _ => Style::default()
        };
        let output_mtok_style = match pricing.output_mtok().as_f64() {
             1.0.. => Style::default().red(),
             0.5..1.0 => Style::default().yellow(),
             _ => Style::default()
        };
        let input = format!("↑{:.3}", pricing.input_mtok().round_dp(3)).set_style(input_mtok_style);
        let output = format!("↓{:.3}", pricing.output_mtok().round_dp(3)).set_style(output_mtok_style);
        Line::from(vec![input, "/".into(), output])
    } else {
        Line::default()
    };

    let gap = " ".repeat((width as usize).saturating_sub(name.width() + pricing.width() + 1));

    let mut spans = vec![name, gap.into()];
    spans.extend(pricing.spans);
    ListItem::new(Line::from(spans))
}