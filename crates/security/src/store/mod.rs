//! The OS secret store: one credential namespace per account, fail closed.
//!
//! # Threat model (summary, see `docs/security/credentials.md`)
//!
//! The store protects credentials against *offline* disclosure: another user on the
//! machine, a copied profile, a backup, a crash dump of our own process, telemetry,
//! CI logs and support bundles. It does **not** protect against a malicious process
//! running as the same user (that process can call the same APIs); that residual
//! risk is documented and mitigated by the platform choice, not hidden.
//!
//! # Hard invariant: no plaintext fallback
//!
//! If the OS secret store is missing, locked or rejects a write, the operation
//! returns an error ([`SecretError::Unavailable`], [`SecretError::Unsupported`] or
//! [`SecretError::Backend`]) and **nothing is written anywhere**. There is
//! deliberately no file-backed, environment-backed or config-backed fallback, and
//! no method on this trait accepts a path where a degraded backend could persist
//! plaintext. [`open_default_store`] takes a diagnostic directory, but no backend
//! ever writes to it: [`UnsupportedSecretStore`] keeps it only to prove in tests
//! that it stays empty.
//!
//! # Backend selection
//!
//! | Platform | Backend | Status in C05 |
//! |---|---|---|
//! | Windows | Credential Manager generic credentials (chunked) | implemented + integration tested |
//! | macOS | Keychain generic password items | written, **not compiled or run** on the C05 host (BLOCKED) |
//! | anything else | [`UnsupportedSecretStore`] | `is_available() == false`, every op `Unsupported` |

use crate::error::SecretError;
use crate::hashing;
use crate::secret::SecretBytes;
use async_trait::async_trait;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(any(test, feature = "test-support"))]
mod memory;
mod unsupported;

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(any(test, feature = "test-support"))]
pub use memory::MemorySecretStore;
pub use unsupported::UnsupportedSecretStore;

/// A validated account identifier (the key of one credential namespace).
///
/// The raw value is usually a cloud account identifier, which is personal data: it
/// must not appear in target names, logs or error messages. Backends therefore
/// address credentials by [`AccountId::namespace_tag`], a truncated SHA-256 of the
/// identifier, and `Debug` prints only that tag.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountId(String);

impl AccountId {
    /// Validates and wraps an account identifier.
    ///
    /// Accepted: 1..=128 bytes of printable ASCII except whitespace, `/`, `\`,
    /// `*`, `?`, `"` and `'`. The wildcard characters are rejected even though the
    /// namespace tag is hashed, so no caller can influence an enumeration filter.
    pub fn new(raw: impl Into<String>) -> Result<Self, SecretError> {
        let raw = raw.into();
        if raw.is_empty() || raw.len() > 128 {
            return Err(SecretError::InvalidAccount);
        }
        let invalid = raw.bytes().any(|byte| {
            !(0x21..=0x7e).contains(&byte)
                || matches!(byte, b'/' | b'\\' | b'*' | b'?' | b'"' | b'\'')
        });
        if invalid {
            return Err(SecretError::InvalidAccount);
        }
        Ok(Self(raw))
    }

    /// Raw account identifier. Personal data: do not log it.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Stable, one-way namespace tag for this account (`[0-9a-f]{32}`).
    ///
    /// 128 bits of SHA-256 over a domain-separated identifier. The tag is what the
    /// backends use as a credential-name component, so stored target names do not
    /// reveal the account identifier.
    pub fn namespace_tag(&self) -> String {
        let mut domain = Vec::with_capacity(self.0.len() + 40);
        domain.extend_from_slice(b"camdeck-fork/secret/account/v1\0");
        domain.extend_from_slice(self.0.as_bytes());
        hashing::sha256_hex_prefix(&domain, 32)
    }
}

impl fmt::Debug for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AccountId(tag={})", self.namespace_tag())
    }
}

/// One credential namespace per account in the platform secret store.
///
/// Implementations are `Send + Sync` so they can be shared as `Arc<dyn SecretStore>`
/// across UI, sync and refresh tasks. Methods are `async` for uniformity with future
/// backends that need IPC (macOS Keychain, Windows Hello); the current backends
/// perform short, bounded OS calls inline rather than blocking a thread pool.
#[async_trait]
pub trait SecretStore: Send + Sync + fmt::Debug {
    /// Stable backend name for diagnostics (never contains account data).
    fn backend_name(&self) -> &'static str;

    /// Whether the backend can be used right now (lock screen, service down, …).
    ///
    /// Callers must treat `false` as a hard stop: surface the error, do not degrade.
    async fn is_available(&self) -> bool;

    /// Stores (or atomically replaces) the secret for one account.
    async fn store(&self, account: &AccountId, secret: &SecretBytes) -> Result<(), SecretError>;

    /// Loads the secret for one account.
    ///
    /// `NotFound` means "no such account"; `Corrupt` means "stored data is broken"
    /// and never returns a partial value.
    async fn load(&self, account: &AccountId) -> Result<SecretBytes, SecretError>;

    /// Deletes the secret for one account, including leftover chunks.
    ///
    /// Returns `NotFound` when nothing was stored. Deletion is idempotent from the
    /// caller's point of view: a retry after `NotFound` is harmless.
    async fn delete(&self, account: &AccountId) -> Result<(), SecretError>;
}

/// Opens the platform secret store.
///
/// `diagnostic_dir` is recorded by the unsupported backend only, so tests can prove
/// that a failed operation writes nothing there. It is never created and never
/// written by any backend; passing `None` is the normal production path.
pub fn open_default_store(diagnostic_dir: Option<PathBuf>) -> Arc<dyn SecretStore> {
    platform_store(diagnostic_dir)
}

#[cfg(target_os = "windows")]
fn platform_store(_diagnostic_dir: Option<PathBuf>) -> Arc<dyn SecretStore> {
    Arc::new(windows::WindowsCredentialStore::new())
}

#[cfg(target_os = "macos")]
fn platform_store(_diagnostic_dir: Option<PathBuf>) -> Arc<dyn SecretStore> {
    Arc::new(macos::MacKeychainStore::new())
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_store(diagnostic_dir: Option<PathBuf>) -> Arc<dyn SecretStore> {
    Arc::new(UnsupportedSecretStore::new(diagnostic_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_id_validation() {
        assert!(AccountId::new("acct-1234567890").is_ok());
        assert!(AccountId::new("a").is_ok());
        assert!(AccountId::new("x".repeat(128)).is_ok());
        assert!(AccountId::new("x".repeat(129)).is_err());
        assert!(AccountId::new("").is_err());
        assert!(AccountId::new("has space").is_err());
        assert!(AccountId::new("a/b").is_err());
        assert!(AccountId::new("a\\b").is_err());
        assert!(AccountId::new("wild*card").is_err());
        assert!(AccountId::new("wild?card").is_err());
        assert!(AccountId::new("ctrl\u{0000}char").is_err());
        assert!(AccountId::new("newline\n").is_err());
        assert!(AccountId::new("ümlaut").is_err());
    }

    #[test]
    fn account_id_debug_is_redacted_and_tag_is_stable() {
        let account = AccountId::new("account-9876543210").expect("valid");
        let debug = format!("{account:?}");
        assert!(!debug.contains("account-9876543210"), "{debug}");
        assert!(debug.contains("tag="), "{debug}");
        let tag = account.namespace_tag();
        assert_eq!(tag.len(), 32);
        assert!(tag.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            tag,
            AccountId::new("account-9876543210")
                .unwrap()
                .namespace_tag()
        );
        assert_ne!(
            tag,
            AccountId::new("account-9876543211")
                .unwrap()
                .namespace_tag()
        );
    }

    #[test]
    fn namespace_tag_does_not_leak_the_account_id() {
        let account = AccountId::new("1234567890").expect("valid");
        let tag = account.namespace_tag();
        assert!(!tag.contains("1234567890"));
    }

    #[tokio::test]
    async fn unsupported_backend_is_never_available_and_never_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let diagnostic = dir.path().join("would-be-fallback");
        let store = UnsupportedSecretStore::new(Some(diagnostic.clone()));
        assert!(!store.is_available().await);
        assert_eq!(store.backend_name(), "unsupported");

        let account = AccountId::new("acct-1").expect("valid");
        let secret = SecretBytes::from_utf8("token-value").expect("valid");
        assert_eq!(
            store.store(&account, &secret).await.unwrap_err(),
            SecretError::Unsupported
        );
        assert_eq!(
            store.load(&account).await.unwrap_err(),
            SecretError::Unsupported
        );
        assert_eq!(
            store.delete(&account).await.unwrap_err(),
            SecretError::Unsupported
        );

        // Hard invariant: the fail-closed path writes nothing, not even the directory.
        assert!(!diagnostic.exists(), "unsupported backend created a path");
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read tempdir")
            .collect::<Result<_, _>>()
            .expect("dir entries");
        assert!(entries.is_empty(), "unsupported backend wrote files");
    }

    #[tokio::test]
    async fn memory_backend_roundtrip_and_isolation() {
        let store = MemorySecretStore::default();
        let alice = AccountId::new("alice").expect("valid");
        let bob = AccountId::new("bob").expect("valid");
        let alice_secret = SecretBytes::from_utf8("alice-token").expect("valid");
        let bob_secret = SecretBytes::from_utf8("bob-token").expect("valid");

        store.store(&alice, &alice_secret).await.expect("store");
        store.store(&bob, &bob_secret).await.expect("store");
        assert_eq!(
            store.load(&alice).await.expect("load").expose_secret(),
            b"alice-token"
        );
        assert_eq!(
            store.load(&bob).await.expect("load").expose_secret(),
            b"bob-token"
        );
        assert_eq!(
            store
                .load(&AccountId::new("carol").unwrap())
                .await
                .unwrap_err(),
            SecretError::NotFound
        );

        // Replace, then delete.
        let replacement = SecretBytes::from_utf8("alice-token-2").expect("valid");
        store.store(&alice, &replacement).await.expect("replace");
        assert_eq!(
            store.load(&alice).await.expect("load").expose_secret(),
            b"alice-token-2"
        );
        store.delete(&alice).await.expect("delete");
        assert_eq!(store.load(&alice).await.unwrap_err(), SecretError::NotFound);
        assert_eq!(
            store.delete(&alice).await.unwrap_err(),
            SecretError::NotFound
        );
        store.delete(&bob).await.expect("delete bob");
        assert!(store.is_available().await);
    }
}
