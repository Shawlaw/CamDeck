//! Fail-closed backend for platforms without a supported OS secret store.
//!
//! Every operation returns [`SecretError::Unsupported`] and `is_available()` returns
//! `false`. The optional diagnostic directory is remembered only so tests can prove
//! that the failure path creates nothing: this type holds no `File`, no `Path` write
//! helper and cannot persist a secret even if a caller tries.

use super::{AccountId, SecretStore};
use crate::error::SecretError;
use crate::secret::SecretBytes;
use async_trait::async_trait;
use std::path::PathBuf;

/// A backend that always refuses, used when no OS secret store exists.
#[derive(Debug, Clone, Default)]
pub struct UnsupportedSecretStore {
    /// Directory a plaintext fallback would have used. Never created or written.
    diagnostic_dir: Option<PathBuf>,
}

impl UnsupportedSecretStore {
    /// Creates the unsupported backend.
    ///
    /// `diagnostic_dir` is intentionally *not* used for storage. It exists so the
    /// "fail closed writes nothing" test can assert on a concrete path.
    pub fn new(diagnostic_dir: Option<PathBuf>) -> Self {
        Self { diagnostic_dir }
    }

    /// The diagnostic directory that this backend never writes to.
    pub fn diagnostic_dir(&self) -> Option<&std::path::Path> {
        self.diagnostic_dir.as_deref()
    }
}

#[async_trait]
impl SecretStore for UnsupportedSecretStore {
    fn backend_name(&self) -> &'static str {
        "unsupported"
    }

    async fn is_available(&self) -> bool {
        false
    }

    async fn store(&self, _account: &AccountId, _secret: &SecretBytes) -> Result<(), SecretError> {
        Err(SecretError::Unsupported)
    }

    async fn load(&self, _account: &AccountId) -> Result<SecretBytes, SecretError> {
        Err(SecretError::Unsupported)
    }

    async fn delete(&self, _account: &AccountId) -> Result<(), SecretError> {
        Err(SecretError::Unsupported)
    }
}
