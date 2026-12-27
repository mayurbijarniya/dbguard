//! DBGuard's engine. Every safety decision belongs in Rust, not in the screens.

pub mod address;
pub mod agent;
pub mod agents;
pub mod check;
pub mod connector;
pub mod document;
pub mod effect;
pub mod engine;
pub mod env_files;
pub mod migration;
pub mod model;
pub mod outside;
pub mod portable;
pub mod project;
pub mod providers;
pub mod rules;
pub mod safety;
pub mod store;
pub mod vault;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The change is not allowed, or could not be previewed safely.
    #[error("{0}")]
    Blocked(String),
    /// The real data no longer matches what was approved. Nothing was changed.
    #[error("{0}")]
    Conflict(String),
    /// The connection failed while saving, so the result is not known.
    #[error("{0}")]
    Unknown(String),
    /// Some steps of a migration were saved, and the rest was not.
    #[error("{0}")]
    Partly(String),
    /// Everything was saved, but the result is not what was approved.
    #[error("{0}")]
    Unverified(String),
    #[error("{0}")]
    NotFound(String),
    #[error("database error: {0}")]
    Database(String),
    #[error("DBGuard's own storage failed: {0}")]
    Storage(String),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
