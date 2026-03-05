use thiserror::Error;

/// Application-specific errors with descriptive messages.
#[derive(Debug, Error)]
pub enum MigrateError {
    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Migration folder error: {0}")]
    Folder(String),

    #[error("Script error in '{file}': {message}")]
    Script { file: String, message: String },

    #[error("SQL execution failed for folder '{folder}': {message}")]
    Execution { folder: String, message: String },

    #[error("Database version table error: {0}")]
    DbVersion(String),

    #[error("ERROR directive encountered in '{file}': {message}")]
    ErrorDirective { file: String, message: String },

    #[error("Undo target '{0}' not found in db_version table")]
    UndoTargetNotFound(String),

    #[error("Undo folder '{folder}' is recorded in db_version but the folder does not exist on disk")]
    UndoFolderMissing { folder: String },
}
