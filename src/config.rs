use std::path::PathBuf;
use std::sync::{LazyLock, RwLock};
use std::{env, fs};

use anyhow::{Context, Result, bail};
use config::{Config, Environment, File, FileFormat};
use log::{debug, warn};
use serde::{Deserialize, Serialize};
use struct_iterable::Iterable;
use toml_edit::DocumentMut;

use crate::providers::ProviderRegistry;

static APP_CONFIG_CACHE: LazyLock<RwLock<AppConfig>> = LazyLock::new(|| {
    let config = AppConfig::load().unwrap();
    RwLock::new(config)
});

static CONFIG_TREE_CACHE: LazyLock<RwLock<ConfigTree>> = LazyLock::new(|| {
    let tree = ConfigTree::default_paths();
    let _ = tree.ensure_exists();
    RwLock::new(tree)
});

#[derive(Default, Serialize, Deserialize, Clone, Debug)]
pub struct AppConfig {
    pub model: ModelConfig,
    pub agent: AgentConfig,
    pub tui: TuiConfig,
    pub bootleg: BootlegConfig,
    pub tools: ToolsConfig,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ModelConfig {
    pub provider: String,
    pub id: String,
    pub reasoning: String,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            provider: "".to_string(),
            id: "".to_string(),
            reasoning: "".to_string(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct BootlegConfig {
    /// Run the bootleg Google Chrome in headless mode.
    pub headless: bool,
}

impl Default for BootlegConfig {
    fn default() -> Self {
        Self { headless: true }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AgentConfig {
    pub max_iterations: i32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self { max_iterations: 20 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TuiConfig {
    pub username: String,
    pub max_history: usize,
    pub show_reasoning: bool,
    pub show_tool_output: bool,
    pub render_markdown: bool,
    pub streaming: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            username: "user".to_string(),
            max_history: 1000,
            show_reasoning: false,
            show_tool_output: false,
            render_markdown: true,
            streaming: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ToolsConfig {
    pub command_whitelist: Vec<String>,
    pub command_blacklist: Vec<String>,
}

#[derive(Clone, Debug, Iterable)]
pub struct ConfigTree {
    pub home_dir: PathBuf,
    pub mia_dir: PathBuf,
    pub config_file: PathBuf,
    pub env_file: PathBuf,
    pub sessions_dir: PathBuf,
    pub gateways_dir: PathBuf,
    pub soul_file: PathBuf,
    pub memory_dir: PathBuf,
    pub user_memory_file: PathBuf,
    pub system_memory_file: PathBuf,
    pub bootleg_profile_dir: PathBuf,
    pub tui_history_file: PathBuf,
    pub favourite_models_file: PathBuf,
}

impl ConfigTree {
    fn default_paths() -> Self {
        let home_dir = std::env::home_dir().unwrap();
        let mia_dir = home_dir.join(".mia");
        let env_file = mia_dir.join(".env");
        let config_file = mia_dir.join("config.toml");
        let sessions_dir = mia_dir.join("sessions");
        let gateways_dir = mia_dir.join("gateways");
        let soul_file = mia_dir.join("SOUL.md");
        let memory_dir = mia_dir.join("memories");
        let user_memory_file = memory_dir.join("USER.md");
        let system_memory_file = memory_dir.join("SYSTEM.md");
        let bootleg_profile_dir = mia_dir.join("bootleg");
        let tui_history_file = mia_dir.join(".mia_tui_history");
        let favourite_models_file = mia_dir.join("favourite_models");

        Self {
            home_dir,
            mia_dir,
            env_file,
            config_file,
            sessions_dir,
            gateways_dir,
            soul_file,
            memory_dir,
            user_memory_file,
            system_memory_file,
            bootleg_profile_dir,
            tui_history_file,
            favourite_models_file,
        }
    }

    fn ensure_exists(&self) -> Result<()> {
        for (k, v) in self.iter() {
            if let Some(path) = v.downcast_ref::<PathBuf>()
                && !path.exists()
            {
                warn!("{} is being created", path.display());
                if k.ends_with("dir") {
                    fs::create_dir_all(path)
                        .with_context(|| format!("Failed to create dir: {}", path.display()))?;
                } else if k.ends_with("file") {
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .open(path)
                        .with_context(|| format!("Failed to create file: {}", path.display()))?;
                }
            }
        }
        Ok(())
    }
}

impl AppConfig {
    /// Returns the paths to all the files and folders that are required for the
    /// agent to function.
    pub fn tree() -> ConfigTree {
        CONFIG_TREE_CACHE.read().unwrap().clone()
    }

    /// Mutates the cached `ConfigTree` at runtime, creates any missing paths,
    /// and optionally reloads `.env` and `AppConfig` from the new locations.
    pub fn edit_tree<F>(edit: F, reload_config: bool) -> Result<ConfigTree>
    where
        F: FnOnce(&mut ConfigTree),
    {
        let updated = {
            let mut tree = CONFIG_TREE_CACHE.write().unwrap();
            edit(&mut tree);
            tree.ensure_exists()?;
            tree.clone()
        };

        if reload_config {
            // Re-read env_file if it exists (dotenvy won't overwrite existing env vars)
            let _ = dotenvy::from_path(&updated.env_file);
            *APP_CONFIG_CACHE.write().unwrap() = Self::load()?;
        }

        Ok(updated)
    }

    /// Loads environment variables from `~/.mia/.env` into the process
    /// environment.
    ///
    /// This must be called once at startup, before anything that reads
    /// environment variables (tool availability checks, providers, ...) is
    /// initialized. `dotenvy` never overrides variables that are already set
    /// in the environment.
    pub fn init_env() -> Result<()> {
        let env_file = AppConfig::tree().env_file;
        dotenvy::from_path(&env_file)
            .with_context(|| format!("Failed to load .env file: {}", env_file.display()))?;
        debug!("Loaded .env file from {}", env_file.display());
        Ok(())
    }

    /// Loads the app config using
    /// Env variables > config.toml > internal defaults
    /// and returns it.
    fn load() -> Result<Self> {
        // Load environment variables from the .env file (no-op if the process
        // environment was already initialized by `init_env`).
        Self::init_env()?;

        let config_file = AppConfig::tree().config_file;
        let default_config_toml = toml::to_string(&AppConfig::default())?;
        let config_builder = Config::builder()
            // The internal defaults
            .add_source(File::from_str(&default_config_toml, FileFormat::Toml))
            // The config file
            .add_source(File::with_name(config_file.to_str().unwrap()))
            // The environment variables
            .add_source(Environment::with_prefix("MIA").separator("__"))
            .build()
            .context("Failed to assemble configuration sources");

        let app_config: AppConfig = config_builder?.try_deserialize()?;
        debug!("Loaded and cached config");

        Ok(app_config)
    }

    pub fn reload() -> Result<()> {
        *APP_CONFIG_CACHE.write().unwrap() = Self::load()?;
        Ok(())
    }

    /// Get the app config
    pub fn config() -> AppConfig {
        APP_CONFIG_CACHE.read().unwrap().clone()
    }

    /// Validate the app config and resolve + cache the current model.
    ///
    /// Paths that require a valid model (e.g. starting the TUI) call this, so
    /// the resolved model details (context size, vision capability, ...) are
    /// available from `ProviderRegistry::current_model` afterwards.
    pub async fn validate_config() -> Result<()> {
        let config = Self::config();

        // Validate provider and check if api key is present
        let provider_id = config.model.provider.clone();
        if provider_id.is_empty() {
            bail!("No provider set");
        }
        ProviderRegistry::validate(&provider_id).map_err(anyhow::Error::msg)?;

        if config.model.id.is_empty() {
            bail!("No model set");
        }

        // Resolve the configured model and cache its details
        let model = ProviderRegistry::current()
            .model(&config.model.id)
            .await
            .context("Failed to fetch model details")?
            .context("Could not find specified model")?;
        ProviderRegistry::cache_current_model(model);

        // Check for Tavily API key (warning only, tools will just be unavailable)
        if env::var("TAVILY_API_KEY").is_err() {
            warn!(
                "TAVILY_API_KEY not set in .env - web_search and web_extract tools will be unavailable"
            );
        }

        Ok(())
    }

    /// Save the current config to the config file
    #[allow(dead_code)]
    pub fn save(&self) -> Result<()> {
        fs::write(Self::tree().config_file, toml::to_string_pretty(self)?)?;

        *APP_CONFIG_CACHE.write().unwrap() = Self::load().unwrap();

        Ok(())
    }

    /// Save exact config change using toml_edit
    pub fn edit_exact<F>(edit: F) -> anyhow::Result<()>
    where
        F: FnOnce(&mut DocumentMut),
    {
        let config_file_path = Self::tree().config_file;

        let config = fs::read_to_string(&config_file_path)?;
        let mut doc = config.parse::<DocumentMut>()?;

        edit(&mut doc);

        fs::write(&config_file_path, doc.to_string())?;

        *APP_CONFIG_CACHE.write().unwrap() = AppConfig::load()?;
        Ok(())
    }
}
