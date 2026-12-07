//! Typed, secret-free error surface for the security crate.
//!
//! # Invariant
//!
//! No variant of [`SecretError`] (or of [`crate::token::TokenError`], or of
//! [`crate::pipe::PipeError`]) may ever carry secret material: the payload of every
//! variant is limited to an OS error code, a backend name or a boolean condition.
//! That is why [`SecretError`] is `Clone`, `PartialEq` and `Display`: it is safe to
//! put into a log line, a crash report or a UI error banner. Callers must not work
//! around this by formatting the secret into a context string themselves.

/// A failure from a secret-store backend.
///
/// The variants deliberately describe *what* failed, never *what* was stored:
/// - `Backend(u32)` is the raw Win32/Security error code of the failing call.
/// - `Unavailable`/`Unsupported` mean the operation returned nothing and wrote
///   nothing; they are the fail-closed path, not a reason to fall back to plaintext.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SecretError {
    /// The platform secret store exists but cannot be used right now.
    ///
    /// Fail closed: never substitute a plaintext file, config value or environment
    /// variable for the requested operation.
    #[error("secret backend is unavailable")]
    Unavailable,
    /// No entry exists for the requested account.
    #[error("secret not found")]
    NotFound,
    /// The secret exceeds [`crate::secret::MAX_SECRET_BYTES`].
    #[error("secret exceeds the maximum supported size")]
    TooLarge,
    /// The account identifier is empty, too long or contains unsupported characters.
    #[error("invalid account identifier")]
    InvalidAccount,
    /// This build has no secret store for the current platform.
    ///
    /// Fail closed: this is a terminal error, not a fallback trigger.
    #[error("secret storage is not supported on this platform")]
    Unsupported,
    /// The backend rejected the operation; carries the raw OS error code only.
    #[error("secret backend failed (os error {0})")]
    Backend(u32),
    /// The stored entry is structurally invalid or fails its integrity digest.
    ///
    /// The backend returns this instead of partial data: a corrupt entry never
    /// yields a shortened or spliced secret.
    #[error("stored secret is corrupt")]
    Corrupt,
    /// The OS random number generator failed.
    #[error("random number generation failed")]
    Random,
    /// Secret material was expected to be UTF-8 text but was not.
    #[error("secret material is not valid UTF-8")]
    InvalidEncoding,
    /// The backend refused access (ACL, lock screen, locked keychain).
    #[error("secret backend denied access")]
    Denied,
    /// An empty secret was supplied where a non-empty value is required.
    #[error("secret material is empty")]
    Empty,
}
