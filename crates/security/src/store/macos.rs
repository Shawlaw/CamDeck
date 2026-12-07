//! macOS Keychain backend (generic password items).
//!
//! # Status: **written, not compiled and not executed** on the C05 host
//!
//! The C05 machine is Windows-only and its Rust installation is a standalone MSVC
//! toolchain without the `aarch64-apple-darwin` standard library, so this module is
//! behind `cfg(target_os = "macos")` and has never been type-checked, linked or run.
//! It is included because the backend selection must exist for the macOS port, but it
//! is explicitly **BLOCKED**: see `docs/security/credentials.md` §"Blocked" and the
//! C05 report. Do not treat the existence of this file as macOS credential support.
//!
//! # Design
//!
//! The Keychain stores the whole secret as one generic password item, keyed by
//! `service = "CamDeckFork/secret/v1"` and `account = <account tag>` (the same
//! one-way tag the Windows backend uses, so the raw account identifier never reaches
//! the Keychain item name). Generic password items are encrypted at rest by the
//! login keychain and protected by the user session; reads may prompt the user when
//! the item ACL is not trusted yet, which is why `is_available` is only a cheap probe.
//!
//! The Keychain does not have the 2560-byte blob limit of Windows Credential
//! Manager, so no chunking is needed. The maximum size this backend accepts is
//! bounded by [`MAX_SECRET_BYTES`] and, in the worst case, by the OS item limit —
//! which has **not** been measured here (BLOCKED).

use super::{AccountId, SecretStore};
use crate::error::SecretError;
use crate::secret::{MAX_SECRET_BYTES, SecretBytes};
use async_trait::async_trait;
use security_framework::base::Error as SecurityError;
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use std::fmt;
use zeroize::Zeroizing;

/// Keychain service name shared by every CamDeck Fork secret item.
const SERVICE: &str = "CamDeckFork/secret/v1";
/// `errSecItemNotFound` from `SecBase.h`.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// Secret store backed by the macOS login Keychain.
pub struct MacKeychainStore {
    service: &'static str,
}

impl MacKeychainStore {
    /// Creates the backend; no Keychain access happens until an operation runs.
    pub fn new() -> Self {
        Self { service: SERVICE }
    }

    fn map_error(error: SecurityError) -> SecretError {
        match error.code() {
            ERR_SEC_ITEM_NOT_FOUND => SecretError::NotFound,
            code => SecretError::Backend(code as u32),
        }
    }
}

impl Default for MacKeychainStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MacKeychainStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MacKeychainStore")
            .field("service", &self.service)
            .finish()
    }
}

#[async_trait]
impl SecretStore for MacKeychainStore {
    fn backend_name(&self) -> &'static str {
        "macos-keychain"
    }

    async fn is_available(&self) -> bool {
        // Reading a non-existent item is cheap and does not prompt. A missing item
        // means the Keychain API works; any other failure means it does not.
        match get_generic_password(self.service, "__camdeck_probe__") {
            Ok(buffer) => {
                // Should not exist; if it does, wipe it and continue.
                let mut buffer = Zeroizing::new(buffer);
                use zeroize::Zeroize;
                buffer.zeroize();
                true
            }
            Err(error) => error.code() == ERR_SEC_ITEM_NOT_FOUND,
        }
    }

    async fn store(&self, account: &AccountId, secret: &SecretBytes) -> Result<(), SecretError> {
        let payload = secret.expose_secret();
        if payload.is_empty() {
            return Err(SecretError::Empty);
        }
        if payload.len() > MAX_SECRET_BYTES {
            return Err(SecretError::TooLarge);
        }
        let tag = account.namespace_tag();
        // The Keychain copies the bytes; the temporary buffer is zeroized on drop.
        let buffer = Zeroizing::new(payload.to_vec());
        set_generic_password(self.service, &tag, &buffer).map_err(Self::map_error)
    }

    async fn load(&self, account: &AccountId) -> Result<SecretBytes, SecretError> {
        let tag = account.namespace_tag();
        let mut buffer =
            Zeroizing::new(get_generic_password(self.service, &tag).map_err(Self::map_error)?);
        if buffer.is_empty() {
            return Err(SecretError::Corrupt);
        }
        SecretBytes::new(std::mem::take(&mut *buffer))
    }

    async fn delete(&self, account: &AccountId) -> Result<(), SecretError> {
        let tag = account.namespace_tag();
        delete_generic_password(self.service, &tag).map_err(Self::map_error)
    }
}
