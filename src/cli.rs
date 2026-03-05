use clap::{Parser, Subcommand};

/// dbmigrate - a database migration tool.
///
/// Scans a folder of sub-folders (migrations), each containing .apply and .undo SQL files,
/// and executes them against a database via a configurable CLI tool.
#[derive(Parser, Debug)]
#[command(name = "dbmigrate", version, about, long_about = None)]
pub struct CliArgs {
    /// Path to the folder containing migration sub-folders.
    #[arg(short = 'f', long = "folder")]
    pub folder: Option<String>,

    /// Path to the TOML configuration file.
    /// Defaults to ./dbmigrate.toml in the current working directory.
    #[arg(short = 'c', long = "config")]
    pub config_file: Option<String>,

    /// Path to the SQL CLI tool to execute (e.g. /usr/bin/psql).
    #[arg(short = 't', long = "tool")]
    pub tool: Option<String>,

    /// Additional argument to pass to the SQL CLI tool.
    /// May be repeated. One argument may contain '{script}' as a placeholder
    /// for the path to the generated SQL script file.
    /// If no argument contains '{script}', the script path is appended as the final argument.
    #[arg(short = 'a', long = "tool-arg", action = clap::ArgAction::Append)]
    pub tool_args: Option<Vec<String>>,

    /// Set an environment variable when invoking the SQL CLI tool.
    /// Format: NAME=VALUE. May be repeated to set multiple variables.
    /// Example: --env PGPASSWORD=secret --env PGCONNECT_TIMEOUT=10
    #[arg(short = 'e', long = "env", action = clap::ArgAction::Append)]
    pub env_vars: Option<Vec<String>>,

    /// SQL string concatenation operator used when querying db_version.
    /// Defaults to '||' (standard SQL, PostgreSQL, SQLite, Oracle).
    /// Use '+' for SQL Server, or 'CONCAT' to generate CONCAT(...) syntax for MySQL.
    #[arg(long = "concat-op")]
    pub concat_operator: Option<String>,

    /// Perform a dry run: show what would be executed without making any changes.
    #[arg(short = 'n', long = "dry-run")]
    pub dry_run: bool,

    /// When performing a dry run, write the generated SQL scripts to this folder.
    /// The folder must already exist. Existing files will be overwritten (with a warning).
    #[arg(long = "dry-run-output")]
    pub dry_run_output: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    /// Apply pending migrations in lexical order.
    Apply,

    /// Undo previously applied migrations.
    Undo {
        #[command(flatten)]
        scope: UndoScope,
    },
}

#[derive(clap::Args, Debug, Clone)]
#[group(multiple = false)]
pub struct UndoScope {
    /// Undo all applied migrations (in reverse order).
    #[arg(long = "all")]
    pub all: bool,

    /// Undo migrations back to (but not including) the named folder.
    /// The named folder becomes the target state after undo completes.
    #[arg(long = "target")]
    pub target: Option<String>,
    // If neither --all nor --target is provided, only the most recently
    // applied migration is undone (the default behaviour).
}

/// Parse command-line arguments and return the structured result.
pub fn parse_args() -> CliArgs {
    CliArgs::parse()
}
