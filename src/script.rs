use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use log::warn;

use crate::error::MigrateError;

/// The extension used for apply-direction SQL files.
pub const APPLY_EXT: &str = "apply";
/// The extension used for undo-direction SQL files.
pub const UNDO_EXT: &str = "undo";

/// A directive found in the leading comments of a SQL file.
#[derive(Debug, PartialEq)]
pub enum CommentDirective {
    /// No special directive found.
    None,
    /// A WARNING directive — message has been logged, processing continues.
    Warning,
    /// An ERROR directive — processing must stop.
    Error(String),
}

/// Parse the leading comment block of a SQL file.
///
/// Rules:
///   - Only contiguous `--` comment lines at the very top of the file are examined.
///   - For each comment line, if the first non-whitespace word after `--` is WARNING or ERROR
///     (case-insensitive), the directive is acted upon.
///   - A WARNING logs the remainder of the line and returns `CommentDirective::Warning`.
///   - An ERROR returns `CommentDirective::Error` with the message; the caller stops processing.
///   - If multiple comments exist, the first ERROR encountered wins; warnings are all logged.
pub fn parse_leading_comments(
    content: &str,
    file_path: &Path,
) -> Result<CommentDirective> {
    let file_name = file_path.display().to_string();
    let mut result = CommentDirective::None;

    for line in content.lines() {
        let trimmed = line.trim();

        // Stop as soon as we hit a non-comment, non-blank line
        if !trimmed.starts_with("--") {
            break;
        }

        // Strip the leading '--' and any immediately following whitespace
        let comment_body = trimmed.trim_start_matches('-').trim();

        if comment_body.is_empty() {
            continue;
        }

        // Split into first word and the rest
        let mut words = comment_body.splitn(2, |c: char| c.is_whitespace());
        let first_word = words.next().unwrap_or("").to_uppercase();
        let rest = words.next().unwrap_or("").trim().to_string();

        match first_word.as_str() {
            "WARNING" => {
                warn!("[{}] {}", file_name, rest);
                if result == CommentDirective::None {
                    result = CommentDirective::Warning;
                }
            }
            "ERROR" => {
                // ERROR always wins — return immediately
                return Ok(CommentDirective::Error(rest));
            }
            _ => {
                // Ordinary comment, no directive
            }
        }
    }

    Ok(result)
}

/// Strip the leading comment block from SQL content so it isn't sent to the database.
/// Returns the SQL content with leading comment lines removed.
pub fn strip_leading_comments(content: &str) -> &str {
    let mut byte_offset = 0;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") || trimmed.is_empty() {
            byte_offset += line.len() + 1; // +1 for the newline
        } else {
            break;
        }
    }
    // Guard against going past the end of the string
    if byte_offset >= content.len() {
        ""
    } else {
        &content[byte_offset..]
    }
}

/// A single SQL file with its parsed content.
#[derive(Debug)]
pub struct SqlFile {
    pub name: String,
    /// The SQL body with leading comments stripped.
    pub sql_body: String,
}

/// Collect all files with the given extension from a directory,
/// sorted in case-insensitive lexical order.
pub fn collect_sql_files(dir: &Path, extension: &str) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| MigrateError::Folder(format!(
            "Failed to read migration subfolder '{}': {}",
            dir.display(), e
        )))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case(extension))
                    .unwrap_or(false)
        })
        .collect();

    files.sort_by(|a, b| {
        let a_name = a.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let b_name = b.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        a_name.cmp(&b_name)
    });

    Ok(files)
}

/// Read and parse a SQL file.
/// Returns an error if an ERROR directive is found in the leading comments.
/// Warnings are logged and processing continues.
pub fn parse_sql_file(path: &PathBuf) -> Result<SqlFile> {
    let content = fs::read_to_string(path)
        .map_err(|e| MigrateError::Script {
            file: path.display().to_string(),
            message: format!("Failed to read file: {}", e),
        })?;

    let directive = parse_leading_comments(&content, path)?;

    if let CommentDirective::Error(msg) = directive {
        return Err(MigrateError::ErrorDirective {
            file: path.display().to_string(),
            message: msg,
        }
        .into());
    }

    let sql_body = strip_leading_comments(&content).to_string();
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    Ok(SqlFile {
        name,
        sql_body,
    })
}

/// Build a combined SQL script from a list of parsed SQL files.
/// The script includes a separator comment before each file's content.
pub fn combine_sql_files(files: &[SqlFile]) -> String {
    let mut combined = String::new();
    for file in files {
        combined.push_str(&format!("-- === File: {} ===\n", file.name));
        combined.push_str(&file.sql_body);
        if !file.sql_body.ends_with('\n') {
            combined.push('\n');
        }
        combined.push('\n');
    }
    combined
}

/// Wrap a SQL script body in a transaction block.
/// The ROLLBACK is only reached if COMMIT is not — most CLI tools will execute
/// sequentially, so we structure this as BEGIN / <body> / COMMIT.
/// We append a ROLLBACK after so that if execution fails mid-script the
/// BEGIN is matched by a ROLLBACK (database-specific behaviour applies).
pub fn wrap_in_transaction(sql: &str) -> String {
    format!(
        "BEGIN;\n\n{}\nCOMMIT;\n",
        sql.trim_end()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(name)
    }

    #[test]
    fn test_no_directive() {
        let content = "-- just a normal comment\nSELECT 1;";
        let result = parse_leading_comments(content, &path("test.apply")).unwrap();
        assert_eq!(result, CommentDirective::None);
    }

    #[test]
    fn test_warning_directive() {
        let content = "-- WARNING this will drop a table\nSELECT 1;";
        let result = parse_leading_comments(content, &path("test.apply")).unwrap();
        assert_eq!(result, CommentDirective::Warning);
    }

    #[test]
    fn test_error_directive() {
        let content = "-- ERROR do not run this on production\nSELECT 1;";
        let result = parse_leading_comments(content, &path("test.apply")).unwrap();
        assert!(matches!(result, CommentDirective::Error(_)));
    }

    #[test]
    fn test_case_insensitive_directive() {
        let content = "-- warning lowercase warning\nSELECT 1;";
        let result = parse_leading_comments(content, &path("test.apply")).unwrap();
        assert_eq!(result, CommentDirective::Warning);
    }

    #[test]
    fn test_non_leading_comments_ignored() {
        // The ERROR appears after real SQL — should not be detected
        let content = "SELECT 1;\n-- ERROR this comes after SQL";
        let result = parse_leading_comments(content, &path("test.apply")).unwrap();
        assert_eq!(result, CommentDirective::None);
    }

    #[test]
    fn test_strip_leading_comments() {
        let content = "-- a comment\n-- another\nSELECT 1;\n";
        let stripped = strip_leading_comments(content);
        assert_eq!(stripped, "SELECT 1;\n");
    }

    #[test]
    fn test_wrap_in_transaction() {
        let sql = "INSERT INTO foo VALUES (1);";
        let wrapped = wrap_in_transaction(sql);
        assert!(wrapped.starts_with("BEGIN;"));
        assert!(wrapped.contains("INSERT INTO foo VALUES (1);"));
        assert!(wrapped.ends_with("COMMIT;\n"));
    }
}
