mod cli;
mod config;
mod error;
mod migration;
mod script;
mod sql_runner;

use anyhow::Result;
use log::error;

fn main() {
    // Initialise logger - respects RUST_LOG env var, defaults to "info"
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    if let Err(e) = run() {
        error!("{:#}", e);
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // Parse CLI arguments
    let cli_args = cli::parse_args();

    // Load and merge configuration (config file values are overridden by CLI args)
    let config = config::load_config(&cli_args)?;

    // Validate the configuration before doing any work
    config.validate()?;

    // Dispatch to the appropriate mode
    match &cli_args.command {
        cli::Command::Apply => migration::run_apply(&config),
        cli::Command::Undo { scope } => migration::run_undo(&config, scope),
    }
}
