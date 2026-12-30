use std::{
    fs,
    io::{ErrorKind, stdout},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use crossterm::{event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers}};
use ratatui::{
    DefaultTerminal, Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Style, Styled, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState},
};
use rust_decimal::Decimal;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use toml_edit::value;

use crate::{
    config::AppConfig,
    providers::{Model, Provider, ProviderRegistry},
    tui::{self, split_by_width},
};

pub async fn model_picker(already_init: bool) -> Result<()> {
    let mut state = ModelPickerState::new()?;
    anyhow::ensure!(!state.providers.is_empty(), "No providers registered");

    let mut terminal = if already_init {
        Terminal::new(CrosstermBackend::new(stdout()))?
    } else {
        ratatui::init()
    };

    terminal.clear()?;
    state.run(&mut terminal)?;

    if already_init {
        terminal.draw(tui::splash_screen::draw_splash_screen)?;
    } else {
        ratatui::restore();
    }

    if state.completed_selection {
        println!("Selected Model");
        println!("Provider  : {}", AppConfig::config().model.provider);
        println!("Model     : {}", AppConfig::config().model.id);
        println!("Reasoning : {}", AppConfig::config().model.reasoning);
    } else {
        println!("Model not updated");
    }

    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Column {
    Providers,
    Models,
    Reasoning,
}

enum FetchStatus {
    NotFetched,
    Fetching,
    Fetched,
    Failed(String),
}

/// Favourite models, stored one `provider_id/model_id` per line
struct Favourites {
    path: PathBuf,
    entries: Vec<String>,
}

impl Favourites {
    fn load(path: PathBuf) -> Result<Self> {
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => {
                return Err(e).with_context(|| format!("Failed to read {}", path.display()));
            }
        };
        let entries = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(String::from)
            .collect();
        Ok(Self { path, entries })
    }

    fn contains(&self, provider_id: &str, model_id: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.split_once('/') == Some((provider_id, model_id)))
    }

    fn toggle(&mut self, provider_id: &str, model_id: &str) -> Result<()> {
        let entry = format!("{provider_id}/{model_id}");
        if self.entries.contains(&entry) {
            self.entries.retain(|e| *e != entry);
        } else {
            self.entries.push(entry);
        }

        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text: String = self.entries.iter().map(|e| format!("{e}\n")).collect();
        fs::write(&self.path, text)
            .with_context(|| format!("Failed to write {}", self.path.display()))
    }
}

struct ProviderDataItem {
    provider: Arc<dyn Provider>,
    name: String,
    available: Result<(), String>,
    models: Vec<Model>,
    status: FetchStatus,
    model_list_state: ListState,
}

impl ProviderDataItem {
    fn is_favourite(&self, model: &Model, favourites: &Favourites) -> bool {
        favourites.contains(&self.provider.id().to_string(), &model.id.to_string())
    }

    /// Indices into `models` that match every word of the filter, favourites first
    fn matching(&self, filter: &str, favourites: &Favourites) -> Vec<usize> {
        let filter = filter.to_lowercase();
        let mut matches: Vec<usize> = self
            .models
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                let haystack = format!("{} {}", m.name, m.id).to_lowercase();
                filter
                    .split_whitespace()
                    .all(|word| haystack.contains(word))
            })
            .map(|(i, _)| i)
            .collect();
        // Stable sort, so the provider's order is kept within both groups
        matches.sort_by_key(|&i| !self.is_favourite(&self.models[i], favourites));
        matches
    }

    fn can_browse(&self) -> bool {
        self.available.is_ok()
            && matches!(self.status, FetchStatus::Fetched)
            && !self.models.is_empty()
    }
}

enum ModelPickerEvent {
    FetchedModels(String, Result<Vec<Model>>),
}

struct ModelPickerState {
    providers: Vec<ProviderDataItem>,

    tx: UnboundedSender<ModelPickerEvent>,
    rx: UnboundedReceiver<ModelPickerEvent>,

    column: Column,
    provider_list_state: ListState,
    reasoning_list_state: ListState,
    filter: String,
    page_size: usize,
    favourites: Favourites,

    current_provider: String,
    current_model: String,

    redraw: bool,
    quit: bool,
    completed_selection: bool,
}

impl ModelPickerState {
    fn new() -> Result<Self> {
        let providers: Vec<ProviderDataItem> = ProviderRegistry::all()
            .into_iter()
            .map(|p| ProviderDataItem {
                provider: p.to_owned(),
                name: p.name().to_string(),
                available: p.is_available(),
                models: Vec::new(),
                status: FetchStatus::NotFetched,
                model_list_state: ListState::default(),
            })
            .collect();
        let (tx, rx) = mpsc::unbounded_channel();
        let favourites = Favourites::load(AppConfig::tree().favourite_models_file.clone())?;

        let current_provider = AppConfig::config().model.provider.to_string();
        let current_model = AppConfig::config().model.id.to_string();

        // Start on the configured provider
        let start = providers
            .iter()
            .position(|p| p.provider.id().to_string() == current_provider)
            .unwrap_or(0);

        Ok(Self {
            providers,

            tx,
            rx,

            column: Column::Providers,
            provider_list_state: ListState::default().with_selected(Some(start)),
            reasoning_list_state: ListState::default(),
            filter: String::new(),
            page_size: 10,
            favourites,

            current_provider,
            current_model,

            redraw: false,
            quit: false,
            completed_selection: false,
        })
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            if self.redraw {
                terminal.clear()?;
                self.redraw = false;
            }

            self.handle_events();
            self.fetch_if_needed();
            terminal.draw(|f| self.draw_frame(f))?;
            self.handle_input()?;
        }
        Ok(())
    }

    fn provider_index(&self) -> usize {
        self.provider_list_state.selected().unwrap_or_default()
    }

    fn fetch_if_needed(&mut self) {
        let idx = self.provider_index();
        let item = &mut self.providers[idx];

        if item.available.is_ok() && matches!(item.status, FetchStatus::NotFetched) {
            let provider = item.provider.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let _ = tx.send(ModelPickerEvent::FetchedModels(
                    provider.id().to_string(),
                    provider.models().await,
                ));
            });
            item.status = FetchStatus::Fetching;
        }
    }

    fn handle_events(&mut self) {
        while let Ok(ModelPickerEvent::FetchedModels(provider_id, result)) = self.rx.try_recv() {
            let Some(idx) = self
                .providers
                .iter()
                .position(|p| p.provider.id().to_string() == provider_id)
            else {
                continue;
            };
            let is_shown = idx == self.provider_index();
            let filter = if is_shown { self.filter.as_str() } else { "" };
            let item = &mut self.providers[idx];

            match result {
                Ok(models) => {
                    item.models = models;
                    item.status = FetchStatus::Fetched;

                    // Start on the configured model if it is in this list
                    let current = (provider_id == self.current_provider)
                        .then(|| {
                            item.matching(filter, &self.favourites)
                                .iter()
                                .position(|&i| item.models[i].id.to_string() == self.current_model)
                        })
                        .flatten();
                    item.model_list_state =
                        ListState::default().with_selected(Some(current.unwrap_or(0)));
                }
                Err(e) => {
                    item.models = Vec::new();
                    item.status = FetchStatus::Failed(format!("{e:#}"));
                }
            }
        }
    }

    fn draw_frame(&mut self, frame: &mut Frame) {
        let [body, filter_area, help_area] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        // The reasoning column only appears once a model has been picked
        let (providers_width, reasoning_width) = if self.column == Column::Reasoning {
            (20, 20)
        } else {
            (30, 0)
        };
        let [providers_area, models_area, reasoning_area] = Layout::horizontal([
            Constraint::Percentage(providers_width),
            Constraint::Min(0),
            Constraint::Percentage(reasoning_width),
        ])
        .areas(body);

        // One row is taken by the list title
        self.page_size = models_area.height.saturating_sub(1).max(1) as usize;

        self.draw_providers(frame, providers_area);
        self.draw_models(frame, models_area);
        if self.column == Column::Reasoning {
            self.draw_reasoning(frame, reasoning_area);
        }

        let filter = if self.filter.is_empty() {
            Line::from("Type to filter models".dim().italic())
        } else {
            Line::from(vec!["Filter: ".bold().blue(), self.filter.as_str().into()])
        };
        frame.render_widget(filter, filter_area);
        frame.render_widget(
            Line::from(
                "↑↓ move  ←→/Tab column  PgUp/PgDn/Home/End  Enter select  Alt+F fav  ^R reload  Esc back"
                    .dim(),
            ),
            help_area,
        );
    }

    fn highlight_style(&self, column: Column) -> Style {
        if self.column == column {
            Style::default().blue().reversed()
        } else {
            Style::reset().reversed()
        }
    }

    fn draw_providers(&mut self, frame: &mut Frame, area: Rect) {
        let highlight = self.highlight_style(Column::Providers);
        let items: Vec<ListItem> = self
            .providers
            .iter()
            .map(|p| {
                let marker = if p.provider.id().to_string() == self.current_provider {
                    "● "
                } else {
                    "  "
                };
                let name = if p.available.is_ok() {
                    Span::from(p.name.as_str())
                } else {
                    p.name.as_str().italic().dark_gray()
                };
                ListItem::new(Line::from(vec![marker.green(), name]))
            })
            .collect();

        let widget = List::new(items)
            .block(
                Block::new()
                    .title("Providers".bold().blue())
                    .borders(Borders::RIGHT),
            )
            .highlight_style(highlight);

        frame.render_stateful_widget(widget, area, &mut self.provider_list_state);
    }

    fn draw_models(&mut self, frame: &mut Frame, area: Rect) {
        let highlight = self.highlight_style(Column::Models);
        let idx = self.provider_index();
        let item = &mut self.providers[idx];
        let visible = item.matching(&self.filter, &self.favourites);
        let is_current_provider = item.provider.id().to_string() == self.current_provider;

        let mut title = vec!["Models".bold().blue()];
        if item.can_browse() {
            title.push(format!(" ({}/{})", visible.len(), item.models.len()).dim());
        }

        let message = |line: Line<'static>| vec![ListItem::new(line)];
        let rows: Vec<ListItem> = match (&item.available, &item.status) {
            (Err(e), _) => message(format!("Provider not available: {e}").red().into()),
            (_, FetchStatus::NotFetched | FetchStatus::Fetching) => {
                message("Fetching models...".italic().into())
            }
            (_, FetchStatus::Failed(e)) => {
                let mut lines = vec![ListItem::new("Failed to fetch models".red())];
                lines.extend(
                    split_by_width(e, (area.width - 1) as usize)
                        .iter()
                        .map(|e| ListItem::new(e.to_owned().red())),
                );
                lines.push(ListItem::new("Press Ctrl+R to retry".dim()));
                lines
            }
            (_, FetchStatus::Fetched) if item.models.is_empty() => {
                message("No models found".italic().into())
            }
            (_, FetchStatus::Fetched) if visible.is_empty() => {
                message("No models match the filter".italic().into())
            }
            (_, FetchStatus::Fetched) => visible
                .iter()
                .map(|&i| {
                    let model = &item.models[i];
                    let current = is_current_provider && model.id.to_string() == self.current_model;
                    // One column is taken by the right border
                    let favourite = self
                        .favourites
                        .contains(&item.provider.id().to_string(), &model.id.to_string());
                    get_model_list_item(model, area.width.saturating_sub(1), current, favourite)
                })
                .collect(),
        };

        let browsing = item.can_browse() && !visible.is_empty();
        let widget = List::new(rows)
            .block(
                Block::new()
                    .title(Line::from(title))
                    .borders(Borders::RIGHT),
            )
            .highlight_style(highlight);

        if browsing {
            // The real state, so that the scroll position persists between frames
            frame.render_stateful_widget(widget, area, &mut item.model_list_state);
        } else {
            frame.render_widget(widget, area);
        }
    }

    /// The model highlighted in the shown provider's list
    fn highlighted_model(&self) -> Option<&Model> {
        let item = &self.providers[self.provider_index()];
        if !item.can_browse() {
            return None;
        }
        let row = item.model_list_state.selected()?;
        let index = *item.matching(&self.filter, &self.favourites).get(row)?;
        item.models.get(index)
    }

    fn reasoning_levels(&self) -> &[String] {
        self.highlighted_model()
            .map_or(&[], |model| model.reasoning_levels.as_slice())
    }

    fn draw_reasoning(&mut self, frame: &mut Frame, area: Rect) {
        let highlight = self.highlight_style(Column::Reasoning);
        let current = AppConfig::config().model.reasoning.to_string();
        let items: Vec<ListItem> = self
            .reasoning_levels()
            .iter()
            .map(|level| {
                let marker = if *level == current { "● " } else { "  " };
                ListItem::new(Line::from(vec![marker.green(), level.clone().into()]))
            })
            .collect();

        let widget = List::new(items)
            .block(Block::new().title("Reasoning".bold().blue()))
            .highlight_style(highlight);

        frame.render_stateful_widget(widget, area, &mut self.reasoning_list_state);
    }

    /// Ask for a reasoning level, returning false if the model has none to offer
    fn focus_reasoning(&mut self) -> bool {
        let levels = self.reasoning_levels();
        if levels.is_empty() {
            return false;
        }
        // Start on the configured level if this model supports it
        let current = AppConfig::config().model.reasoning.to_string();
        let start = levels.iter().position(|level| *level == current);
        self.reasoning_list_state = ListState::default().with_selected(Some(start.unwrap_or(0)));
        self.column = Column::Reasoning;
        true
    }

    /// Move the selection in the focused column, clamped to the list
    fn move_selection(&mut self, delta: isize) {
        let step = |state: &mut ListState, len: usize| {
            if len > 0 {
                let now = state.selected().unwrap_or_default();
                state.select(Some(now.saturating_add_signed(delta).min(len - 1)));
            }
        };

        let idx = self.provider_index();
        match self.column {
            Column::Providers => {
                let mut next = self.provider_list_state.clone();
                step(&mut next, self.providers.len());
                if next.selected() != Some(idx) {
                    // The filter belongs to the provider being left
                    self.clear_filter();
                    self.provider_list_state = next;
                }
            }
            Column::Models => {
                let len = self.providers[idx]
                    .matching(&self.filter, &self.favourites)
                    .len();
                step(&mut self.providers[idx].model_list_state, len);
            }
            Column::Reasoning => {
                let len = self.reasoning_levels().len();
                step(&mut self.reasoning_list_state, len);
            }
        }
    }

    /// Clear the filter while keeping the highlighted model highlighted
    fn clear_filter(&mut self) {
        if self.filter.is_empty() {
            return;
        }
        let idx = self.provider_index();
        let item = &mut self.providers[idx];
        let highlighted = item.model_list_state.selected().and_then(|row| {
            item.matching(&self.filter, &self.favourites)
                .get(row)
                .copied()
        });
        item.model_list_state = ListState::default().with_selected(highlighted.or(Some(0)));
        self.filter.clear();
    }

    fn edit_filter(&mut self, edit: impl FnOnce(&mut String)) {
        let idx = self.provider_index();
        if !self.providers[idx].can_browse() {
            return;
        }
        edit(&mut self.filter);
        self.providers[idx].model_list_state = ListState::default().with_selected(Some(0));
        self.column = Column::Models;
    }

    fn focus_models(&mut self) {
        if self.providers[self.provider_index()].can_browse() {
            self.column = Column::Models;
        }
    }

    fn reload(&mut self) {
        let idx = self.provider_index();
        let item = &mut self.providers[idx];
        if !matches!(item.status, FetchStatus::Fetching) {
            item.available = item.provider.is_available();
            item.models = Vec::new();
            item.status = FetchStatus::NotFetched;
            self.column = Column::Providers;
        }
    }

    /// Favourite or unfavourite the highlighted model, keeping it highlighted
    fn toggle_favourite(&mut self) -> Result<()> {
        if self.column != Column::Models {
            return Ok(());
        }
        let idx = self.provider_index();
        let item = &mut self.providers[idx];
        let Some(model) = item.model_list_state.selected().and_then(|row| {
            item.matching(&self.filter, &self.favourites)
                .get(row)
                .copied()
        }) else {
            return Ok(());
        };

        self.favourites.toggle(
            &item.provider.id().to_string(),
            &item.models[model].id.to_string(),
        )?;

        let row = item
            .matching(&self.filter, &self.favourites)
            .iter()
            .position(|&i| i == model);
        item.model_list_state.select(row);

        Ok(())
    }

    fn submit(&mut self) -> Result<()> {
        let item = &self.providers[self.provider_index()];
        let Some(model) = self.highlighted_model() else {
            return Ok(());
        };
        // None for a model without reasoning levels, which leaves the setting untouched
        let level = self
            .reasoning_list_state
            .selected()
            .filter(|_| self.column == Column::Reasoning)
            .and_then(|row| model.reasoning_levels.get(row));

        if item.available.is_ok() {
            AppConfig::edit_exact(|doc| {
                doc["model"]["provider"] = value(item.provider.id());
                doc["model"]["id"] = value(&model.id);
                if let Some(level) = level {
                    doc["model"]["reasoning"] = value(level.as_str());
                }
            })?;

            self.quit = true;
            self.completed_selection = true;
        }

        Ok(())
    }

    fn handle_input(&mut self) -> Result<()> {
        if !event::poll(Duration::from_millis(30))? {
            return Ok(());
        }
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            self.handle_key(key)?;
        }
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        let page = self.page_size as isize;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        match key.code {
            KeyCode::Char('c') if ctrl => self.quit = true,
            KeyCode::Char('r') if ctrl => self.reload(),
            KeyCode::Char('l') if ctrl => self.redraw = true,
            KeyCode::Char('u') if ctrl => self.clear_filter(),
            KeyCode::Char('f') if alt => self.toggle_favourite()?,
            KeyCode::Char(c) if !ctrl && !alt && self.column != Column::Reasoning => {
                self.edit_filter(|f| f.push(c))
            }
            KeyCode::Backspace if !self.filter.is_empty() && self.column != Column::Reasoning => {
                self.edit_filter(|f| {
                    f.pop();
                })
            }
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-page),
            KeyCode::PageDown => self.move_selection(page),
            KeyCode::Home => self.move_selection(isize::MIN),
            KeyCode::End => self.move_selection(isize::MAX),
            KeyCode::Left | KeyCode::BackTab => {
                self.column = match self.column {
                    Column::Reasoning => Column::Models,
                    _ => Column::Providers,
                };
            }
            KeyCode::Right | KeyCode::Tab => match self.column {
                Column::Providers => self.focus_models(),
                Column::Models => {
                    self.focus_reasoning();
                }
                Column::Reasoning => {}
            },
            KeyCode::Enter => match self.column {
                Column::Providers => self.focus_models(),
                Column::Models => {
                    if !self.focus_reasoning() {
                        self.submit()?;
                    }
                }
                Column::Reasoning => self.submit()?,
            },
            KeyCode::Esc if self.column == Column::Reasoning => self.column = Column::Models,
            KeyCode::Esc if !self.filter.is_empty() => self.clear_filter(),
            KeyCode::Esc => self.quit = true,
            _ => {}
        }

        Ok(())
    }
}

fn get_model_list_item(model: &Model, width: u16, current: bool, favourite: bool) -> ListItem<'_> {
    let marker: Span = if current { "● " } else { "  " }.green();
    let star = if favourite { "★ " } else { "  " }.yellow();

    let vision = if model.vision_capable { "󰈈 " } else { "  " }.cyan();
    let context = (format_compact(model.context) + " ").magenta();

    let pricing = if let Some(pricing) = &model.pricing {
        if pricing.input.is_zero() && pricing.output.is_zero() {
            Line::from(vec![" ".repeat(14 - 3).into(), "free".green()])
        } else {
            let style_by_value = |price: f64| match price {
                1.0.. => Style::default().red(),
                0.5..1.0 => Style::default().yellow(),
                _ => Style::default(),
            };
            let in_mtok = pricing.input_mtok().round_dp(3);
            let out_mtok = pricing.output_mtok().round_dp(3);
            let input = format!("↑{:.3}", in_mtok).set_style(style_by_value(in_mtok.as_f64()));
            let output = format!("↓{:.3}", out_mtok).set_style(style_by_value(out_mtok.as_f64()));

            let pad = 14usize.saturating_sub(input.width() + output.width());

            Line::from(vec![" ".repeat(pad).into(), input, "/".into(), output])
        }
    } else {
        Line::default()
    };

    // Shorten long names so that the pricing stays on screen
    let room = (width as usize)
        .saturating_sub(marker.width() + star.width() + vision.width() + pricing.width() + 1);
    let mut name = Span::from(model.name.as_str());
    if name.width() > room {
        let mut short = model.name.to_string();
        while !short.is_empty() && Span::from(short.as_str()).width() + 1 > room {
            short.pop();
        }
        short.push('…');
        name = Span::from(short);
    }

    let gap = " ".repeat((width as usize).saturating_sub(
        marker.width()
            + star.width()
            + vision.width()
            + name.width()
            + context.width()
            + pricing.width(),
    ));

    let mut spans = vec![marker, star, vision, name, gap.into(), context];
    spans.extend(pricing.spans);
    ListItem::new(Line::from(spans))
}

pub fn format_compact(n: u64) -> String {
    const UNITS: &[&str] = &["", "K", "M", "B", "T"];
    const BASE: f64 = 1000.0;

    let mut value = n as f64;
    let mut unit = 0;

    while value >= BASE && unit < UNITS.len() - 1 {
        value /= BASE;
        unit += 1;
    }

    let rounded = value.round();
    if rounded >= BASE && unit < UNITS.len() - 1 {
        return format!("1{}", UNITS[unit + 1]);
    }

    format!("{rounded:.0}{}", UNITS[unit])
}
