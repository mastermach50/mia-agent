use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "Mia Agent",
    version,
    about = "Your personal, customizable agent"
)]
pub struct Cli {
    #[command(subcommand)]
    pub sub_command: SubCommands,
}

#[derive(Subcommand)]
pub enum SubCommands {
    /// Memory commands
    Memory {
        #[command(subcommand)]
        sub_command: MemorySubCommands,
    },

    // /// Model commands
    // #[command(visible_alias = "models")]
    // Model {
    //     #[command(subcommand)]
    //     sub_command: Option<ModelSubCommands>,
    // },
    /// Manage sessions
    #[command(visible_alias = "sessions")]
    Session {
        #[command(subcommand)]
        sub_command: SessionSubCommands,
    },

    // /// Setup the agent (defaults to full setup)
    // Setup(SetupArgs),
    /// Check the terminal capabilites
    TerminalCheck,

    /// List all agent tools and their status
    Tools,

    /// Manage the bootleg Claude web provider
    Bootleg {
        #[command(subcommand)]
        sub_command: BootlegSubCommands,
    },

    /// Run the interactive tui
    Tui {
        /// Start a new session
        #[arg(short, long, conflicts_with = "resume")]
        new: bool,

        #[arg(short, long)]
        resume: Option<String>,
    },
    // /// Run the gpui based GUI
    // Gui {
    //     /// Start a new session
    //     #[arg(short, long)]
    //     new: bool,
    // },
}

#[derive(Subcommand)]
pub enum BootlegSubCommands {
    /// Open the bootleg Google Chrome profile at claude.ai so you can log in
    Login,
}

#[derive(Subcommand)]
pub enum MemorySubCommands {
    /// Show the items in memory
    Show,

    /// Clear the memory
    Clear,
}

// #[derive(Subcommand)]
// pub enum ModelSubCommands {
//     /// List all the models available on the server
//     List(ModelListArgs),

//     /// Show the current model info
//     Show,
// }

// #[derive(Parser)]
// pub struct ModelListArgs {
//     /// Maximum price per million completion tokens
//     #[arg(long, conflicts_with = "free")]
//     pub max_price: Option<f64>,

//     /// Show only free models
//     #[arg(long, conflicts_with = "max_price")]
//     pub free: bool,

//     /// Minimum context length
//     #[arg(long)]
//     pub min_context: Option<String>,
// }

#[derive(Subcommand)]
pub enum SessionSubCommands {
    /// List all the sessions
    List,

    /// Clear all sessions
    Clear,
}

// #[derive(Parser)]
// pub struct SetupArgs {
//     /// Setup the model only
//     #[arg(short, long)]
//     pub model: bool,

//     /// Setup the TUI only
//     #[arg(short, long)]
//     pub tui: bool,

//     /// Setup the agent only
//     #[arg(short, long)]
//     pub agent: bool,
// }
