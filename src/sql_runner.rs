use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use log::{debug, info};
use tempfile::NamedTempFile;

use crate::config::Config;
use crate::error::MigrateError;

pub const SCRIPT_PLACEHOLDER: &str = "{script}";

/// Write SQL content to a named temporary file and return the file handle.
/// The caller must keep the handle alive until after execution — dropping it deletes the file.
pub fn write_temp_script(sql: &str) -> Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new()?;
    tmp.write_all(sql.as_bytes())?;
    tmp.flush()?;
    Ok(tmp)
}

/// Write the SQL script to the dry-run output folder if one was specified.
/// Warns if the file already exists (it will be overwritten).
pub fn write_dry_run_script(
    sql: &str,
    output_dir: &Path,
    folder_name: &str,
    _config: &Config,
) -> Result<PathBuf> {
    let filename = format!("{}.sql", folder_name);
    let output_path = output_dir.join(&filename);

    if output_path.exists() {
        log::warn!(
            "Dry-run output file '{}' already exists and will be overwritten",
            output_path.display()
        );
    }

    fs::write(&output_path, sql)?;
    info!("Dry-run SQL written to '{}'", output_path.display());
    Ok(output_path)
}

/// Execute the SQL script for a given folder using the configured CLI tool.
///
/// Steps:
///   1. Write the SQL to a temp file.
///   2. Build the command, substituting `{script}` with the temp file path
///      (or appending the path as the last arg if no placeholder is present).
///   3. Apply any configured environment variables to the child process.
///   4. Run the command, capturing stdout and stderr.
///   5. Return Ok(()) on exit code 0, or an error with captured stderr on failure.
///   6. The temp file is always cleaned up when this function returns.
pub fn execute_script(sql: &str, folder_name: &str, config: &Config) -> Result<()> {
    let tmp = write_temp_script(sql)?;
    let script_path = tmp.path().to_string_lossy().to_string();

    let (program, args) = build_command_args(&config.tool, &config.tool_args, &script_path);

    debug!("Executing: {} {}", program, args.join(" "));
    if !config.env_vars.is_empty() {
        debug!(
            "Environment: {}",
            config.env_vars
                .iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let output = Command::new(&program)
        .args(&args)
        .envs(config.env_vars.iter().cloned())
        .output()
        .map_err(|e| MigrateError::Execution {
            folder: folder_name.to_string(),
            message: format!("Failed to launch '{}': {}", program, e),
        })?;

    // Temp file is dropped (deleted) here whether or not execution succeeded
    drop(tmp);

    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !stdout.trim().is_empty() {
            debug!("Tool stdout:\n{}", stdout);
        }
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();

        let mut message = format!(
            "Exit code: {}",
            output.status.code().unwrap_or(-1)
        );
        if !stderr.trim().is_empty() {
            message.push_str(&format!("\nStderr:\n{}", stderr.trim()));
        }
        if !stdout.trim().is_empty() {
            message.push_str(&format!("\nStdout:\n{}", stdout.trim()));
        }

        Err(MigrateError::Execution {
            folder: folder_name.to_string(),
            message,
        }
        .into())
    }
}

/// Build the program name and argument list for the CLI tool invocation.
/// Substitutes `{script}` in any argument where it appears.
/// If no argument contains `{script}`, the script path is appended as the last argument.
pub fn build_command_args(
    tool: &str,
    tool_args: &[String],
    script_path: &str,
) -> (String, Vec<String>) {
    let mut placeholder_found = false;

    let substituted: Vec<String> = tool_args
        .iter()
        .map(|arg| {
            if arg.contains(SCRIPT_PLACEHOLDER) {
                placeholder_found = true;
                arg.replace(SCRIPT_PLACEHOLDER, script_path)
            } else {
                arg.clone()
            }
        })
        .collect();

    let mut final_args = substituted;
    if !placeholder_found {
        final_args.push(script_path.to_string());
    }

    (tool.to_string(), final_args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_placeholder_substituted() {
        let args = vec!["--file={script}".to_string(), "--verbose".to_string()];
        let (prog, result) = build_command_args("psql", &args, "/tmp/script.sql");
        assert_eq!(prog, "psql");
        assert_eq!(result[0], "--file=/tmp/script.sql");
        assert_eq!(result[1], "--verbose");
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn test_no_placeholder_appends_script() {
        let args = vec!["--host=localhost".to_string(), "--dbname=mydb".to_string()];
        let (_, result) = build_command_args("psql", &args, "/tmp/script.sql");
        assert_eq!(result.last().unwrap(), "/tmp/script.sql");
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn test_empty_args_appends_script() {
        let args: Vec<String> = vec![];
        let (_, result) = build_command_args("psql", &args, "/tmp/script.sql");
        assert_eq!(result, vec!["/tmp/script.sql"]);
    }
}
