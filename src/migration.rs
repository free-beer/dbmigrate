use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::Result;
use chrono::Utc;
use log::{info, warn};
use regex::Regex;

use crate::cli::UndoScope;
use crate::config::Config;
use crate::error::MigrateError;
use crate::script::{
    collect_sql_files, combine_sql_files, parse_sql_file, wrap_in_transaction, APPLY_EXT,
    UNDO_EXT,
};
use crate::sql_runner::{execute_script, write_dry_run_script};

// ---------------------------------------------------------------------------
// db_version SQL helpers
// ---------------------------------------------------------------------------

const CREATE_DB_VERSION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS db_version (
    applied_name VARCHAR(255) NOT NULL,
    applied_at   TIMESTAMP    NOT NULL,
    CONSTRAINT db_version_applied_name_unique UNIQUE (applied_name)
);
"#;

fn insert_db_version_sql(folder_name: &str) -> String {
    let now = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    format!(
        "INSERT INTO db_version (applied_name, applied_at) VALUES ('{}', '{}');\n",
        folder_name.replace('\'', "''"),
        now
    )
}

fn delete_db_version_sql(folder_name: &str) -> String {
    format!(
        "DELETE FROM db_version WHERE applied_name = '{}';\n",
        folder_name.replace('\'', "''")
    )
}

/// The prefix token embedded around each applied_name value in the version query output.
const TOKEN_START: &str = "##|{DBM_START}|##";
/// The suffix token embedded around each applied_name value in the version query output.
const TOKEN_END: &str = "##|{DBM_END}|##";

/// Returns a compiled regex that extracts values between the start and end tokens.
/// Uses OnceLock so the regex is compiled exactly once for the lifetime of the process.
fn version_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"##\|\{DBM_START\}\|##(.*?)##\|\{DBM_END\}\|##")
            .expect("version token regex is valid")
    })
}

/// Build the version query SQL using the configured concatenation operator.
/// Each applied_name is wrapped in recognisable tokens so the result can be
/// extracted reliably from CLI tool output regardless of headers or formatting.
///
/// For standard `||` operator (PostgreSQL, SQLite, Oracle):
///   SELECT '##|{DBM_START}|##' || applied_name || '##|{DBM_END}|##' FROM db_version ...
///
/// For `+` operator (SQL Server):
///   SELECT '##|{DBM_START}|##' + applied_name + '##|{DBM_END}|##' FROM db_version ...
///
/// For `CONCAT` function (MySQL without PIPES_AS_CONCAT):
///   SELECT CONCAT('##|{DBM_START}|##', applied_name, '##|{DBM_END}|##') FROM db_version ...
fn build_version_query_sql(concat_operator: &str) -> String {
    let select_expr = if concat_operator.eq_ignore_ascii_case("CONCAT") {
        format!(
            "CONCAT('{}', applied_name, '{}')",
            TOKEN_START, TOKEN_END
        )
    } else {
        format!(
            "'{}' {} applied_name {} '{}'",
            TOKEN_START, concat_operator, concat_operator, TOKEN_END
        )
    };

    format!(
        "SELECT {} FROM db_version ORDER BY applied_at ASC, applied_name ASC;\n",
        select_expr
    )
}

// ---------------------------------------------------------------------------
// Folder scanning helpers
// ---------------------------------------------------------------------------

/// Return all sub-folders of `root` sorted case-insensitively.
fn scan_migration_folders(root: &Path) -> Result<Vec<PathBuf>> {
    let mut folders: Vec<PathBuf> = fs::read_dir(root)
        .map_err(|e| MigrateError::Folder(format!(
            "Failed to read migrations directory '{}': {}",
            root.display(), e
        )))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();

    folders.sort_by(|a, b| {
        let a_name = a
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let b_name = b
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        a_name.cmp(&b_name)
    });

    Ok(folders)
}

/// Extract just the folder name (last component) from a path.
fn folder_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

// ---------------------------------------------------------------------------
// db_version bootstrapping
// ---------------------------------------------------------------------------

/// Ensure the `db_version` table exists, creating it transactionally if not.
fn ensure_db_version_table(config: &Config) -> Result<()> {
    info!("Ensuring db_version table exists...");
    let sql = wrap_in_transaction(CREATE_DB_VERSION_SQL);

    if config.dry_run {
        info!("[dry-run] Would execute db_version table creation SQL");
        return Ok(());
    }

    execute_script(&sql, "db_version_init", config).map_err(|e| {
        MigrateError::DbVersion(format!("Failed to create db_version table: {}", e)).into()
    })
}

// ---------------------------------------------------------------------------
// Reading applied versions from the database
// ---------------------------------------------------------------------------

/// Retrieve the list of applied folder names from `db_version`.
///
/// Executes a SELECT that wraps each applied_name in known start/end tokens
/// using the configured concatenation operator. The tokens survive any header,
/// alignment, or row-count output the CLI tool may add, and are extracted via
/// a regular expression.
fn read_applied_versions(config: &Config) -> Result<Vec<String>> {
    if config.dry_run {
        // In dry-run mode we cannot read from the database; return empty list
        // so the dry-run shows all folders as candidates.
        info!("[dry-run] Cannot query db_version in dry-run mode — treating all folders as unapplied");
        return Ok(vec![]);
    }

    let query_sql = build_version_query_sql(&config.concat_operator);

    let tmp = crate::sql_runner::write_temp_script(&query_sql)?;
    let script_path = tmp.path().to_string_lossy().to_string();

    let (program, args) =
        crate::sql_runner::build_command_args(&config.tool, &config.tool_args, &script_path);

    let output = std::process::Command::new(&program)
        .args(&args)
        .envs(config.env_vars.iter().cloned())
        .output()
        .map_err(|e| MigrateError::DbVersion(format!("Failed to query db_version: {}", e)))?;

    drop(tmp);

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(MigrateError::DbVersion(format!(
            "db_version query failed: {}",
            stderr.trim()
        ))
        .into());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let applied = parse_db_version_output(&stdout);
    Ok(applied)
}

/// Extract applied_name values from CLI tool output using the start/end tokens.
/// The regex matches token pairs anywhere within each output line, making it
/// immune to surrounding headers, padding, or row-count lines.
fn parse_db_version_output(stdout: &str) -> Vec<String> {
    version_token_regex()
        .captures_iter(stdout)
        .filter_map(|cap| {
            let name = cap[1].trim().to_string();
            if name.is_empty() { None } else { Some(name) }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Apply mode
// ---------------------------------------------------------------------------

/// Run apply mode: process all pending migration folders in lexical order.
pub fn run_apply(config: &Config) -> Result<()> {
    info!("=== dbmigrate: APPLY mode ===");

    ensure_db_version_table(config)?;

    let root = Path::new(&config.folder);
    let all_folders = scan_migration_folders(root)?;
    let applied = read_applied_versions(config)?;

    let pending: Vec<&PathBuf> = all_folders
        .iter()
        .filter(|f| {
            let name = folder_name(f);
            !applied.iter().any(|a| a.eq_ignore_ascii_case(&name))
        })
        .collect();

    if pending.is_empty() {
        info!("No pending migrations found.");
        return Ok(());
    }

    info!("Found {} pending migration(s):", pending.len());
    for f in &pending {
        info!("  - {}", folder_name(f));
    }

    for folder_path in &pending {
        apply_folder(folder_path, config)?;
    }

    info!("=== Apply complete ===");
    Ok(())
}

/// Apply a single migration folder.
fn apply_folder(folder_path: &Path, config: &Config) -> Result<()> {
    let name = folder_name(folder_path);
    info!("Applying migration: {}", name);

    let sql_files_paths = collect_sql_files(folder_path, APPLY_EXT)?;

    if sql_files_paths.is_empty() {
        warn!("No .{} files found in '{}' — skipping", APPLY_EXT, name);
        return Ok(());
    }

    info!(
        "  Files to apply ({}): {}",
        sql_files_paths.len(),
        sql_files_paths
            .iter()
            .map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );

    // Parse all files — this checks for ERROR directives before we do anything
    let mut parsed = Vec::new();
    for path in &sql_files_paths {
        let sql_file = parse_sql_file(path)?;
        parsed.push(sql_file);
    }

    // Combine user SQL + db_version INSERT, all wrapped in a transaction
    let user_sql = combine_sql_files(&parsed);
    let db_version_sql = insert_db_version_sql(&name);
    let full_sql = format!(
        "{}\n-- === db_version update ===\n{}",
        user_sql, db_version_sql
    );
    let transactional_sql = wrap_in_transaction(&full_sql);

    if config.dry_run {
        info!("[dry-run] Would execute script for '{}' ({} bytes)", name, transactional_sql.len());
        if let Some(ref output_dir) = config.dry_run_output {
            write_dry_run_script(&transactional_sql, output_dir, &name, config)?;
        }
        return Ok(());
    }

    execute_script(&transactional_sql, &name, config)?;
    info!("  ✓ Migration '{}' applied successfully", name);
    Ok(())
}

// ---------------------------------------------------------------------------
// Undo mode
// ---------------------------------------------------------------------------

/// Run undo mode: determine scope, validate, then undo folders in reverse order.
pub fn run_undo(config: &Config, scope: &UndoScope) -> Result<()> {
    info!("=== dbmigrate: UNDO mode ===");

    ensure_db_version_table(config)?;

    let root = Path::new(&config.folder);
    let all_folders = scan_migration_folders(root)?;
    let applied = read_applied_versions(config)?;

    if applied.is_empty() {
        info!("No applied migrations found — nothing to undo.");
        return Ok(());
    }

    // --- Pre-check: validate all applied folders exist on disk ---
    // We do this upfront so we fail before making any changes.
    for applied_name in &applied {
        let on_disk = all_folders
            .iter()
            .any(|f| folder_name(f).eq_ignore_ascii_case(applied_name));
        if !on_disk {
            return Err(MigrateError::UndoFolderMissing {
                folder: applied_name.clone(),
            }
            .into());
        }
    }

    // --- Determine which folders to undo ---
    // `applied` is in apply-chronological order (oldest first).
    // We undo in reverse (newest first).
    let to_undo: Vec<String> = if scope.all {
        // Undo everything, newest first
        applied.iter().rev().cloned().collect()
    } else if let Some(ref target) = scope.target {
        // Validate target exists in db_version
        let target_pos = applied
            .iter()
            .position(|a| a.eq_ignore_ascii_case(target))
            .ok_or_else(|| MigrateError::UndoTargetNotFound(target.clone()))?;

        // Undo everything after the target (i.e. applied[target_pos+1..] reversed)
        applied[target_pos + 1..].iter().rev().cloned().collect()
    } else {
        // Default: undo only the most recent
        vec![applied.last().unwrap().clone()]
    };

    if to_undo.is_empty() {
        info!("Nothing to undo (target is already the current version).");
        return Ok(());
    }

    info!("Migrations to undo ({}):", to_undo.len());
    for name in &to_undo {
        info!("  - {}", name);
    }

    for name in &to_undo {
        // Find the folder path on disk (case-insensitive match)
        let folder_path = all_folders
            .iter()
            .find(|f| folder_name(f).eq_ignore_ascii_case(name))
            .ok_or_else(|| MigrateError::UndoFolderMissing {
                folder: name.clone(),
            })?;

        undo_folder(folder_path, name, config)?;
    }

    info!("=== Undo complete ===");
    Ok(())
}

/// Undo a single migration folder.
fn undo_folder(folder_path: &Path, recorded_name: &str, config: &Config) -> Result<()> {
    info!("Undoing migration: {}", recorded_name);

    // Collect .undo files in REVERSE lexical order
    let mut sql_files_paths = collect_sql_files(folder_path, UNDO_EXT)?;
    sql_files_paths.reverse();

    if sql_files_paths.is_empty() {
        warn!(
            "No .{} files found in '{}' — skipping SQL execution but will update db_version",
            UNDO_EXT, recorded_name
        );
    } else {
        info!(
            "  Files to undo ({}): {}",
            sql_files_paths.len(),
            sql_files_paths
                .iter()
                .map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    // Parse all undo files
    let mut parsed = Vec::new();
    for path in &sql_files_paths {
        let sql_file = parse_sql_file(path)?;
        parsed.push(sql_file);
    }

    // Combine user SQL + db_version DELETE, wrapped in a transaction
    let user_sql = combine_sql_files(&parsed);
    let db_version_sql = delete_db_version_sql(recorded_name);
    let full_sql = format!(
        "{}\n-- === db_version update ===\n{}",
        user_sql, db_version_sql
    );
    let transactional_sql = wrap_in_transaction(&full_sql);

    if config.dry_run {
        info!(
            "[dry-run] Would execute undo script for '{}' ({} bytes)",
            recorded_name,
            transactional_sql.len()
        );
        if let Some(ref output_dir) = config.dry_run_output {
            let script_name = format!("{}_undo", recorded_name);
            write_dry_run_script(&transactional_sql, output_dir, &script_name, config)?;
        }
        return Ok(());
    }

    execute_script(&transactional_sql, recorded_name, config)?;
    info!("  ✓ Migration '{}' undone successfully", recorded_name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_query_pipe_operator() {
        let sql = build_version_query_sql("||");
        assert!(sql.contains("'##|{DBM_START}|##' || applied_name || '##|{DBM_END}|##'"));
    }

    #[test]
    fn test_version_query_plus_operator() {
        let sql = build_version_query_sql("+");
        assert!(sql.contains("'##|{DBM_START}|##' + applied_name + '##|{DBM_END}|##'"));
    }

    #[test]
    fn test_version_query_concat_function() {
        let sql = build_version_query_sql("CONCAT");
        assert!(sql.contains("CONCAT('##|{DBM_START}|##', applied_name, '##|{DBM_END}|##')"));
    }

    #[test]
    fn test_version_query_concat_function_case_insensitive() {
        let sql = build_version_query_sql("concat");
        assert!(sql.contains("CONCAT('##|{DBM_START}|##', applied_name, '##|{DBM_END}|##')"));
    }

    #[test]
    fn test_parse_db_version_output_clean() {
        // Simulate clean output with just the token-wrapped values
        let output = " ##|{DBM_START}|##001_initial_tables##|{DBM_END}|## \n ##|{DBM_START}|##002_refinements##|{DBM_END}|## \n";
        let result = parse_db_version_output(output);
        assert_eq!(result, vec!["001_initial_tables", "002_refinements"]);
    }

    #[test]
    fn test_parse_db_version_output_with_psql_formatting() {
        // Simulate psql output with column header, separator line, and row count
        let output = "\
                ?column?\n\
                ------------------------------------------\n\
                 ##|{DBM_START}|##001_initial_tables##|{DBM_END}|##\n\
                 ##|{DBM_START}|##002_refinements##|{DBM_END}|##\n\
                (2 rows)\n";
        let result = parse_db_version_output(output);
        assert_eq!(result, vec!["001_initial_tables", "002_refinements"]);
    }

    #[test]
    fn test_parse_db_version_output_empty() {
        let output = " ?column?\n----------\n(0 rows)\n";
        let result = parse_db_version_output(output);
        assert!(result.is_empty());
    }

    #[test]
    fn test_parse_db_version_output_ignores_non_token_lines() {
        // Lines without tokens should not appear in results
        let output = "some random output\n##|{DBM_START}|##001_initial_tables##|{DBM_END}|##\nmore noise\n";
        let result = parse_db_version_output(output);
        assert_eq!(result, vec!["001_initial_tables"]);
    }
}
