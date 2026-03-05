use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::cli::CliArgs;
use crate::error::MigrateError;

const DEFAULT_CONFIG_FILENAME: &str = "dbmigrate.toml";

/// The raw structure deserialised from a TOML config file.
/// All fields are optional so partial config files are valid.
#[derive(Debug, Deserialize, Default)]
struct TomlConfig {
    folder: Option<String>,
    tool: Option<String>,
    tool_args: Option<Vec<String>>,
    concat_operator: Option<String>,
    /// Environment variables as "NAME=VALUE" strings.
    env_vars: Option<Vec<String>>,
}

/// The default SQL concatenation operator — standard SQL, used by PostgreSQL, SQLite, Oracle.
const DEFAULT_CONCAT_OPERATOR: &str = "||";

/// The fully resolved configuration used throughout the application.
/// CLI args take precedence over config file values.
#[derive(Debug, Clone)]
pub struct Config {
    /// Path to the migrations root folder.
    pub folder: String,

    /// Path to the SQL CLI tool binary.
    pub tool: String,

    /// Arguments to pass to the CLI tool.
    /// One may contain `{script}` as a placeholder for the temp script path.
    pub tool_args: Vec<String>,

    /// Whether this is a dry run (no actual SQL execution).
    pub dry_run: bool,

    /// Optional folder to write generated SQL scripts to during a dry run.
    pub dry_run_output: Option<PathBuf>,

    /// The SQL string concatenation operator to use when querying db_version.
    /// Defaults to `||`. Use `+` for SQL Server, or `CONCAT` for MySQL.
    pub concat_operator: String,

    /// Environment variables to set when invoking the SQL CLI tool.
    /// Stored as (name, value) pairs parsed from "NAME=VALUE" strings.
    pub env_vars: Vec<(String, String)>,
}

impl Config {
    /// Validate the resolved configuration, returning a descriptive error if anything is wrong.
    pub fn validate(&self) -> Result<()> {
        // Migrations folder must exist and be a directory
        let folder_path = Path::new(&self.folder);
        if !folder_path.exists() {
            return Err(MigrateError::Config(format!(
                "Migrations folder '{}' does not exist",
                self.folder
            ))
            .into());
        }
        if !folder_path.is_dir() {
            return Err(MigrateError::Config(format!(
                "Migrations folder '{}' is not a directory",
                self.folder
            ))
            .into());
        }

        // Tool must be specified
        if self.tool.is_empty() {
            return Err(MigrateError::Config(
                "No SQL CLI tool specified. Use --tool or set 'tool' in the config file.".into(),
            )
            .into());
        }

        // If dry-run output folder is specified it must already exist
        if let Some(ref output_dir) = self.dry_run_output {
            if !output_dir.exists() {
                return Err(MigrateError::Config(format!(
                    "Dry-run output folder '{}' does not exist",
                    output_dir.display()
                ))
                .into());
            }
            if !output_dir.is_dir() {
                return Err(MigrateError::Config(format!(
                    "Dry-run output path '{}' is not a directory",
                    output_dir.display()
                ))
                .into());
            }
        }

        Ok(())
    }
}

/// Load configuration by:
///   1. Reading the TOML config file (default location or --config path).
///   2. Overlaying any values provided via CLI arguments.
pub fn load_config(args: &CliArgs) -> Result<Config> {
    let toml_config = load_toml_config(args.config_file.as_deref())?;

    // CLI args override config file values
    let folder = args
        .folder
        .clone()
        .or(toml_config.folder)
        .unwrap_or_default();

    let tool = args
        .tool
        .clone()
        .or(toml_config.tool)
        .unwrap_or_default();

    let tool_args = args
        .tool_args
        .clone()
        .or(toml_config.tool_args)
        .unwrap_or_default();

    let dry_run_output = args.dry_run_output.as_ref().map(PathBuf::from);

    let concat_operator = args
        .concat_operator
        .clone()
        .or(toml_config.concat_operator)
        .unwrap_or_else(|| DEFAULT_CONCAT_OPERATOR.to_string());

    // CLI env vars and config file env vars are merged, with CLI taking precedence
    // for any variable that appears in both (matched by name).
    let raw_env_vars: Vec<String> = {
        let mut merged: Vec<String> = toml_config.env_vars.unwrap_or_default();
        if let Some(cli_vars) = args.env_vars.clone() {
            // Override any config-file entries with the same variable name
            for cli_var in cli_vars {
                let cli_name = cli_var.split('=').next().unwrap_or("").to_string();
                merged.retain(|v| v.split('=').next().unwrap_or("") != cli_name);
                merged.push(cli_var);
            }
        }
        merged
    };
    let env_vars = parse_env_vars(&raw_env_vars)?;

    Ok(Config {
        folder,
        tool,
        tool_args,
        dry_run: args.dry_run,
        dry_run_output,
        concat_operator,
        env_vars,
    })
}

/// Parse a list of "NAME=VALUE" strings into (name, value) pairs.
/// Returns an error if any entry does not contain an '=' separator.
fn parse_env_vars(raw: &[String]) -> Result<Vec<(String, String)>> {
    raw.iter()
        .map(|entry| {
            match entry.splitn(2, '=').collect::<Vec<_>>().as_slice() {
                [name, value] => Ok((name.to_string(), value.to_string())),
                _ => Err(MigrateError::Config(format!(
                    "Invalid environment variable '{}': expected NAME=VALUE format",
                    entry
                ))
                .into()),
            }
        })
        .collect()
}

/// Attempt to load and parse the TOML config file.
/// Returns a default (all-None) config if no file is found at the default location.
/// Returns an error if an explicitly specified file cannot be read or parsed.
fn load_toml_config(explicit_path: Option<&str>) -> Result<TomlConfig> {
    let path = match explicit_path {
        Some(p) => {
            // Explicit path — must exist
            let pb = PathBuf::from(p);
            if !pb.exists() {
                return Err(MigrateError::Config(format!(
                    "Specified config file '{}' does not exist",
                    p
                ))
                .into());
            }
            pb
        }
        None => {
            // Default path — silently skip if absent
            let pb = PathBuf::from(DEFAULT_CONFIG_FILENAME);
            if !pb.exists() {
                return Ok(TomlConfig::default());
            }
            pb
        }
    };

    let contents = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read config file '{}'", path.display()))?;

    let config: TomlConfig = toml::from_str(&contents)
        .with_context(|| format!("Failed to parse config file '{}'", path.display()))?;

    Ok(config)
}
