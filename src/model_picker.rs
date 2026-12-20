use std::{sync::Arc, time::Duration};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout},
    style::{Style, Stylize},
    widgets::{Block, Borders, List, ListItem, ListState},
};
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
        }

        terminal.draw(|f| state.draw_frame(f))?;
        state.handle_input()?;
        state.handle_events().await?;
        state.update()?;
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

#[derive(Clone)]
struct DataItem {
    provider: Arc<dyn Provider>,
    name: String,
    available: Result<(), String>,
    models: Vec<Model>,
    models_fetched: bool,
}

enum ModelPickerEvent {
    FetchedModels(String, Vec<Model>),
}

struct ModelPickerState {
    data: Vec<DataItem>,

    tx: UnboundedSender<ModelPickerEvent>,
    rx: UnboundedReceiver<ModelPickerEvent>,

    selected_col: u32,
    provider_list_state: ListState,
    model_list_state: ListState,

    redraw: bool,
    quit: bool,
    completed_selection: bool,
}

impl ModelPickerState {
    fn new() -> Self {
        let mut data = Vec::new();
        ProviderRegistry::all().into_iter().for_each(|p| {
            data.push(DataItem {
                provider: p.to_owned(),
                name: p.name().to_string(),
                available: p.is_available(),
                models: Vec::new(),
                models_fetched: false,
            });
        });
        let (tx, rx) = mpsc::unbounded_channel();

        Self {
            data,

            tx,
            rx,

            selected_col: 0,
            provider_list_state: ListState::default().with_selected(Some(0)),
            model_list_state: ListState::default().with_selected(Some(0)),

            redraw: false,
            quit: false,
            completed_selection: true,
        }
    }

    fn update(&self) -> Result<()> {
        let selected_provider_idx = self.provider_list_state.selected().unwrap_or_default();
        let dataitem = self.data[selected_provider_idx].clone();

        if !dataitem.models_fetched {
            let provider = dataitem.provider.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                if let Ok(models) = provider.models().await {
                    let _ = tx.send(ModelPickerEvent::FetchedModels(
                        provider.id().to_string(),
                        models,
                    ));
                } else {
                    let _ = tx.send(ModelPickerEvent::FetchedModels(
                        provider.id().to_string(),
                        Vec::new(),
                    ));
                }
            });
        }

        Ok(())
    }

    fn draw_frame(&mut self, frame: &mut Frame) {
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(20),
                Constraint::Percentage(50),
                Constraint::Percentage(30),
            ])
            .split(frame.area());

        let providers_area = chunks[0];
        let models_area = chunks[1];
        let info_area = chunks[2];

        let selected_col_highlight_style = Style::default().blue().reversed();
        let unselected_col_highlight_style = Style::default().reversed();

        // Providers
        let providers_list = self
            .data
            .iter()
            .map(|dataitem| {
                if dataitem.available.is_ok() {
                    ListItem::new(dataitem.name.as_str())
                } else {
                    ListItem::new(dataitem.name.as_str().italic().gray())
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
        let selected_provider =
            self.data[self.provider_list_state.selected().unwrap_or_default()].clone();
        let models_list = if selected_provider.available.is_ok()
            && selected_provider.models_fetched
            && !selected_provider.models.is_empty()
        {
            selected_provider
                .models
                .iter()
                .map(|m| ListItem::new(m.name.as_str()))
                .collect::<Vec<ListItem>>()
        } else if selected_provider.available.is_ok()
            && selected_provider.models_fetched
            && selected_provider.models.is_empty()
        {
            vec![ListItem::from("No models found or Failed to fetch models")]
        } else if selected_provider.available.is_ok() && !selected_provider.models_fetched {
            vec![ListItem::from("Fetching models...".italic())]
        } else if selected_provider.available.is_err() {
            vec![ListItem::from(
                format!(
                    "Provider not available: {}",
                    selected_provider.available.unwrap_err()
                )
                .red(),
            )]
        } else {
            panic!("Model display failed");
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

        frame.render_stateful_widget(widget, models_area, &mut self.model_list_state);
    }

    fn submit(&mut self) -> Result<()> {
        let selected_provider_idx = self.provider_list_state.selected().unwrap();
        let selected_model_idx = self.model_list_state.selected().unwrap();

        let selected_provider_id = self.data[selected_provider_idx].provider.id();
        let selected_model_id = self.data[selected_provider_idx].models[selected_model_idx]
            .id
            .clone();

        AppConfig::edit_exact(|doc| {
            doc["model"]["provider"] = value(selected_provider_id);
            doc["model"]["name"] = value(selected_model_id);
        })?;

        self.quit = true;
        self.completed_selection = true;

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
                        self.model_list_state.select_previous();
                    }
                }
                (KeyModifiers::NONE, KeyCode::Down) => {
                    if self.selected_col == 0 {
                        self.provider_list_state.select_next();
                    } else if self.selected_col == 1 {
                        self.model_list_state.select_next();
                    }
                }
                (KeyModifiers::NONE, KeyCode::Left) => {
                    self.selected_col = self.selected_col.saturating_sub(1);
                }
                (KeyModifiers::NONE, KeyCode::Right) => {
                    self.selected_col += 1;
                    self.selected_col = self.selected_col.clamp(0, 2);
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
                    self.data.iter_mut().for_each(|item| {
                        if item.provider.id() == provider_id {
                            item.models_fetched = true;
                            item.models = models.clone();
                            self.redraw = true;
                        }
                    });
                }
            };
        }
        Ok(())
    }
}
