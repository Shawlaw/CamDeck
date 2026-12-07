//! In-memory secret store for unit tests and for `feature = "test-support"`.
//!
//! This backend keeps secrets in process memory only. It exists so that the
//! supervisor, IPC and UI contract tests can run without touching a real credential
//! vault. It is compiled in for `#[cfg(test)]` and for builds that explicitly enable
//! the `test-support` feature; it must never be part of a release build (a release
//! build without that feature cannot even name the type).

use super::{AccountId, SecretStore};
use crate::error::SecretError;
use crate::secret::SecretBytes;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Mutex;

/// Non-persistent secret store backed by a `HashMap`.
///
/// Dropping or deleting an entry drops a [`SecretBytes`], which zeroizes the buffer.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<String, SecretBytes>>,
}

impl MemorySecretStore {
    /// Creates an empty in-memory store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of stored entries (test/diagnostic helper).
    pub fn len(&self) -> usize {
        self.entries.lock().map(|map| map.len()).unwrap_or(0)
    }

    /// Whether no entry is stored (test/diagnostic helper).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl SecretStore for MemorySecretStore {
    fn backend_name(&self) -> &'static str {
        "memory-test"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn store(&self, account: &AccountId, secret: &SecretBytes) -> Result<(), SecretError> {
        // The map owns a fresh copy; the caller keeps its own value.
        let copy = SecretBytes::new(secret.expose_secret().to_vec())?;
        let mut entries = self.entries.lock().map_err(|_| SecretError::Unavailable)?;
        entries.insert(account.namespace_tag(), copy);
        Ok(())
    }

    async fn load(&self, account: &AccountId) -> Result<SecretBytes, SecretError> {
        let entries = self.entries.lock().map_err(|_| SecretError::Unavailable)?;
        let stored = entries
            .get(&account.namespace_tag())
            .ok_or(SecretError::NotFound)?;
        SecretBytes::new(stored.expose_secret().to_vec())
    }

    async fn delete(&self, account: &AccountId) -> Result<(), SecretError> {
        let mut entries = self.entries.lock().map_err(|_| SecretError::Unavailable)?;
        entries
            .remove(&account.namespace_tag())
            .map(|_| ())
            .ok_or(SecretError::NotFound)
    }
}
