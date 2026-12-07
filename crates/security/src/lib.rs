//! CamDeck Fork security primitives: OS secret store, session keys, capability
//! tokens and the inherited-pipe handshake used to inject secrets into the engine.
//!
//! # Scope
//!
//! This crate owns the three security boundaries of the desktop application:
//!
//! 1. **Credential storage** ([`store`]) — per-account credentials live only in the
//!    platform secret store (Windows Credential Manager / macOS Keychain), are
//!    chunked above the platform blob limit, and every failure is **closed**: there is
//!    no plaintext file, environment or config fallback anywhere in this crate.
//! 2. **Secret material** ([`secret`]) — zeroizing buffers, redacted `Debug`, explicit
//!    `expose_secret()`, constant-time comparison, enforced size limits. Session keys
//!    are 256-bit values drawn from the OS CSPRNG.
//! 3. **Injection and authentication** ([`pipe`], [`token`]) — the session key and the
//!    in-memory engine configuration are handed to the engine child over an inherited
//!    anonymous pipe (never argv, environment, a temp file or a log), and every
//!    per-stream request uses a short-lived, minimally scoped capability token.
//!
//! The supervisor that spawns and supervises the engine child lives in
//! `camdeck-engine`; it consumes the primitives defined here.
//!
//! # Non-goals
//!
//! - Protecting against a malicious process running as the same OS user (it can call
//!   the same credential APIs). See `docs/security/credentials.md` for the residual
//!   risk register.
//! - Network transport security: the engine only listens on loopback and the control
//!   client refuses non-loopback endpoints (`camdeck-engine`).
//! - Telemetry, crash reporting and log shipping: none of them receive secret types.
//!
//! # Verifying the invariants
//!
//! `cargo test -p camdeck-security` covers unit and real-Credential-Manager
//! integration tests; `tests/zeroize.rs` proves that the heap buffer behind a
//! dropped [`SecretBytes`] is observed as zeroed by the allocator. The evidence for
//! the C05 security review lives under `.agent-local/evidence/C05/` and is referenced
//! from `docs/security/credentials.md`.

#![deny(missing_docs)]
#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod error;
pub mod hashing;
pub mod mac;
pub mod pipe;
pub mod secret;
pub mod store;
pub mod token;

pub use error::SecretError;
pub use secret::{MAX_SECRET_BYTES, SESSION_KEY_LEN, SecretBytes, SessionKey};
pub use store::{AccountId, SecretStore, UnsupportedSecretStore, open_default_store};
pub use token::{
    CapabilityOp, CapabilityOps, CapabilityToken, TokenError, VerifiedCapability, now_unix,
};
