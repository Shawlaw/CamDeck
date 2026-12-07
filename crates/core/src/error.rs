//! Domain errors that are meaningful to more than one crate.
//!
//! Crate-specific failures (cloud transport, credential backend, engine process,
//! decoder) stay in their own crates and convert into [`CoreError`] only where the
//! desktop shell has to present them to the user.

/// A domain-level failure.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// Caller supplied data that violates a documented constraint.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// A referenced camera, session or file does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Local configuration is missing or inconsistent.
    #[error("configuration error: {0}")]
    Config(String),
    /// A requested operation is not supported by the device or the build.
    #[error("unsupported operation: {0}")]
    Unsupported(String),
    /// Catch-all for invariants that should not be reachable.
    #[error("internal error: {0}")]
    Internal(String),
}

impl CoreError {
    /// Stable machine-readable code for IPC/UI mapping. Never contains user data.
    pub fn code(&self) -> &'static str {
        match self {
            CoreError::InvalidInput(_) => "invalid_input",
            CoreError::NotFound(_) => "not_found",
            CoreError::Config(_) => "config",
            CoreError::Unsupported(_) => "unsupported",
            CoreError::Internal(_) => "internal",
        }
    }
}
