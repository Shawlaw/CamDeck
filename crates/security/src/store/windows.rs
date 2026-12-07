//! Windows Credential Manager backend (`CRED_TYPE_GENERIC`).
//!
//! # Storage scheme
//!
//! One account maps to one namespace under
//! `CamDeckFork/secret/v1/<account-tag>/`, where `<account-tag>` is
//! [`crate::store::AccountId::namespace_tag`] — 128 bits of SHA-256, so the target
//! names stored in the user's vault do not reveal the account identifier.
//!
//! Because a single generic credential can hold at most
//! `CRED_MAX_CREDENTIAL_BLOB_SIZE` (2560) bytes, larger secrets are **chunked**:
//!
//! ```text
//! CamDeckFork/secret/v1/<tag>/m                  <- 64-byte metadata, written LAST
//! CamDeckFork/secret/v1/<tag>/g<gen>/0           <- chunk 0, <= 2560 B
//! CamDeckFork/secret/v1/<tag>/g<gen>/1           <- chunk 1, <= 2560 B
//! ...                                            <- at most 13 chunks (32 KiB / 2560 B)
//! ```
//!
//! `m` is a fixed 64-byte little-endian record:
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0 | 8 | magic `CDKMETA1` |
//! | 8 | 8 | random generation id (also in the chunk names) |
//! | 16 | 8 | total payload length (u64 LE) |
//! | 24 | 4 | chunk length (u32 LE, == 2560) |
//! | 28 | 4 | chunk count (u32 LE) |
//! | 32 | 32 | SHA-256 of the payload |
//!
//! # Atomic replace and cleanup
//!
//! `store` writes every chunk of a **new random generation** first, then commits by
//! writing `m` (the only record a reader follows). A reader therefore either sees the
//! complete old value or the complete new value, never a mix. After the commit,
//! chunks of older generations are deleted best-effort; if that cleanup fails the
//! value is still correct and the leftovers are purged by the next `store`/`delete`.
//! If a write fails before the commit, the already written new chunks are deleted and
//! the old `m` is left untouched, so the previous value remains readable.
//!
//! `load` verifies length, chunk count and SHA-256 before returning anything. A
//! corrupt or tampered record yields [`SecretError::Corrupt`] — never a partial or
//! spliced secret.
//!
//! # Residual risk
//!
//! Any process running as the same Windows user can call the same Credential Manager
//! APIs. This backend protects against offline disclosure (other users, copied
//! profiles, backups, logs, crash reports), not against same-user malware. See
//! `docs/security/credentials.md`.

#![allow(unsafe_code)]

use super::{AccountId, SecretStore};
use crate::error::SecretError;
use crate::hashing;
use crate::secret::{MAX_SECRET_BYTES, SecretBytes};
use async_trait::async_trait;
use std::ffi::c_void;
use std::ptr;
use zeroize::{Zeroize, Zeroizing};

use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME, GetLastError};
use windows_sys::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
    CredDeleteW, CredEnumerateW, CredFree, CredReadW, CredWriteW,
};

/// Root of every target name this backend owns.
const TARGET_PREFIX: &str = "CamDeckFork/secret/v1";
/// Metadata record name inside one account namespace.
const META_NAME: &str = "m";
/// Generation directory prefix inside one account namespace.
const GENERATION_PREFIX: &str = "g";
/// Magic of the fixed-size metadata record.
const META_MAGIC: &[u8; 8] = b"CDKMETA1";
/// Size of the fixed metadata record.
const META_LEN: usize = 8 + 8 + 8 + 4 + 4 + 32;
/// Maximum payload bytes per chunk (the Credential Manager blob limit).
const CHUNK_MAX: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;
/// Maximum number of chunks for one secret.
const MAX_CHUNKS: usize = MAX_SECRET_BYTES.div_ceil(CHUNK_MAX);

/// Fixed-size metadata record of one stored secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Meta {
    generation: [u8; 8],
    total_len: u64,
    chunk_len: u32,
    chunk_count: u32,
    digest: [u8; 32],
}

impl Meta {
    fn encode(&self) -> [u8; META_LEN] {
        let mut out = [0u8; META_LEN];
        out[0..8].copy_from_slice(META_MAGIC);
        out[8..16].copy_from_slice(&self.generation);
        out[16..24].copy_from_slice(&self.total_len.to_le_bytes());
        out[24..28].copy_from_slice(&self.chunk_len.to_le_bytes());
        out[28..32].copy_from_slice(&self.chunk_count.to_le_bytes());
        out[32..64].copy_from_slice(&self.digest);
        out
    }

    fn decode(raw: &[u8]) -> Result<Self, SecretError> {
        if raw.len() != META_LEN || &raw[0..8] != META_MAGIC {
            return Err(SecretError::Corrupt);
        }
        let mut generation = [0u8; 8];
        generation.copy_from_slice(&raw[8..16]);
        let mut total_len = [0u8; 8];
        total_len.copy_from_slice(&raw[16..24]);
        let mut chunk_len = [0u8; 4];
        chunk_len.copy_from_slice(&raw[24..28]);
        let mut chunk_count = [0u8; 4];
        chunk_count.copy_from_slice(&raw[28..32]);
        let mut digest = [0u8; 32];
        digest.copy_from_slice(&raw[32..64]);
        Ok(Self {
            generation,
            total_len: u64::from_le_bytes(total_len),
            chunk_len: u32::from_le_bytes(chunk_len),
            chunk_count: u32::from_le_bytes(chunk_count),
            digest,
        })
    }

    /// Rejects records that cannot describe a legal secret before any allocation.
    fn validate(&self) -> Result<(), SecretError> {
        if self.chunk_len as usize != CHUNK_MAX {
            return Err(SecretError::Corrupt);
        }
        if self.total_len == 0 || self.total_len > MAX_SECRET_BYTES as u64 {
            return Err(SecretError::Corrupt);
        }
        let expected = expected_chunk_count(self.total_len as usize);
        if self.chunk_count as usize != expected || self.chunk_count as usize > MAX_CHUNKS {
            return Err(SecretError::Corrupt);
        }
        Ok(())
    }

    fn expected_chunk_len(&self, index: u32) -> Result<usize, SecretError> {
        if index >= self.chunk_count {
            return Err(SecretError::Corrupt);
        }
        let total = self.total_len as usize;
        let full_chunks = (self.chunk_count - 1) as usize;
        if index as usize == full_chunks {
            Ok(total - full_chunks * CHUNK_MAX)
        } else {
            Ok(CHUNK_MAX)
        }
    }
}

fn expected_chunk_count(total_len: usize) -> usize {
    total_len.div_ceil(CHUNK_MAX)
}

fn meta_target(tag: &str) -> String {
    format!("{TARGET_PREFIX}/{tag}/{META_NAME}")
}

fn chunk_target(tag: &str, generation: &[u8; 8], index: u32) -> String {
    format!(
        "{TARGET_PREFIX}/{tag}/{GENERATION_PREFIX}{}/{}",
        hashing::hex_encode(generation),
        index
    )
}

fn generation_prefix(tag: &str, generation: &[u8; 8]) -> String {
    format!(
        "{TARGET_PREFIX}/{tag}/{GENERATION_PREFIX}{}/",
        hashing::hex_encode(generation)
    )
}

fn namespace_filter(tag: &str) -> String {
    format!("{TARGET_PREFIX}/{tag}/*")
}

/// UTF-16, NUL-terminated representation required by the Win32 `W` APIs.
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copies a NUL-terminated UTF-16 string from a Win32 buffer.
///
/// Returns `None` for a null pointer, an unterminated buffer or invalid UTF-16; the
/// (short) length bound keeps a corrupt vault from causing an unbounded scan.
fn from_wide(value: *const u16) -> Option<String> {
    if value.is_null() {
        return None;
    }
    const MAX_NAME: usize = 32767;
    let mut len = 0usize;
    while unsafe { *value.add(len) } != 0 {
        len += 1;
        if len > MAX_NAME {
            return None;
        }
    }
    let slice = unsafe { std::slice::from_raw_parts(value, len) };
    String::from_utf16(slice).ok()
}

fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// Serializes all Credential Manager operations of this process.
///
/// The Windows credential vault is not transactional across the several calls one
/// operation needs (write chunks, write metadata, purge old generation, delete metadata,
/// enumerate leftovers). Concurrent operations from different threads inside the same
/// process can observe a transient `ERROR_NOT_FOUND` from `CredEnumerateW` and would then
/// silently skip cleanup steps. A short process-wide mutex removes that class of bug;
/// the critical sections are bounded Win32 calls and never hold across an `await`.
static VAULT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Runs `operation` while holding the process-wide vault lock.
fn with_vault<T>(operation: impl FnOnce() -> T) -> T {
    let _guard = VAULT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    operation()
}

/// Writes one generic credential. The blob is copied into a zeroizing buffer so the
/// temporary copy is wiped even though `CredWriteW` copies it again internally.
fn cred_write(target: &str, blob: &[u8]) -> Result<(), SecretError> {
    if blob.is_empty() || blob.len() > CHUNK_MAX {
        return Err(SecretError::TooLarge);
    }
    let mut target_wide = to_wide(target);
    let mut blob_copy = Zeroizing::new(blob.to_vec());
    let credential = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: target_wide.as_mut_ptr(),
        Comment: ptr::null_mut(),
        LastWritten: FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
        CredentialBlobSize: blob_copy.len() as u32,
        CredentialBlob: blob_copy.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: ptr::null_mut(),
        TargetAlias: ptr::null_mut(),
        UserName: ptr::null_mut(),
    };
    let ok = unsafe { CredWriteW(&credential, 0) };
    blob_copy.zeroize();
    if ok == 0 {
        return Err(SecretError::Backend(last_error()));
    }
    Ok(())
}

/// Reads one generic credential.
///
/// `Ok(None)` means "no such target" (`ERROR_NOT_FOUND`); every other failure is an
/// error, never a synthetic empty secret.
fn cred_read(target: &str) -> Result<Option<SecretBytes>, SecretError> {
    let target_wide = to_wide(target);
    let mut credential: *mut CREDENTIALW = ptr::null_mut();
    let ok = unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
    if ok == 0 {
        let code = last_error();
        if code == ERROR_NOT_FOUND {
            return Ok(None);
        }
        return Err(SecretError::Backend(code));
    }
    if credential.is_null() {
        return Err(SecretError::Corrupt);
    }
    // Copy out of the API-owned buffer, then free it with CredFree exactly once.
    let mut blob = unsafe {
        let record = &*credential;
        let len = record.CredentialBlobSize as usize;
        if len == 0 || len > CHUNK_MAX || record.CredentialBlob.is_null() {
            CredFree(credential as *const c_void);
            return Err(SecretError::Corrupt);
        }
        let mut copy = Zeroizing::new(vec![0u8; len]);
        ptr::copy_nonoverlapping(record.CredentialBlob, copy.as_mut_ptr(), len);
        CredFree(credential as *const c_void);
        copy
    };
    Ok(Some(SecretBytes::new(std::mem::take(&mut *blob))?))
}

/// Deletes one generic credential. `Ok(false)` means it did not exist.
fn cred_delete(target: &str) -> Result<bool, SecretError> {
    let target_wide = to_wide(target);
    let ok = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        let code = last_error();
        if code == ERROR_NOT_FOUND {
            return Ok(false);
        }
        return Err(SecretError::Backend(code));
    }
    Ok(true)
}

/// Enumerates target names matching a Credential Manager wildcard filter.
fn cred_enumerate(filter: &str) -> Result<Vec<String>, SecretError> {
    let filter_wide = to_wide(filter);
    let mut count: u32 = 0;
    let mut array: *mut *mut CREDENTIALW = ptr::null_mut();
    let ok = unsafe { CredEnumerateW(filter_wide.as_ptr(), 0, &mut count, &mut array) };
    if ok == 0 {
        let code = last_error();
        if code == ERROR_NOT_FOUND {
            return Ok(Vec::new());
        }
        return Err(SecretError::Backend(code));
    }
    let mut names = Vec::new();
    if !array.is_null() {
        for index in 0..count as usize {
            let entry = unsafe { *array.add(index) };
            if entry.is_null() {
                continue;
            }
            // SAFETY: `CredEnumerateW` returned a non-null array of `count` valid
            // pointers to `CREDENTIALW` records owned by the API until `CredFree`.
            let target_name = unsafe { (*entry).TargetName };
            let name = from_wide(target_name);
            if let Some(name) = name {
                names.push(name);
            }
        }
        unsafe { CredFree(array as *const c_void) };
    }
    Ok(names)
}

/// Windows Credential Manager secret store.
///
/// Credentials are `CRED_TYPE_GENERIC` items persisted for the current local machine
/// user, chunked as described in the module documentation.
#[derive(Debug, Default)]
pub struct WindowsCredentialStore;

impl WindowsCredentialStore {
    /// Creates the backend. No OS state is touched until an operation is called.
    pub fn new() -> Self {
        Self
    }

    /// Probes the Credential Manager without reading any real user credential.
    fn probe(&self) -> bool {
        with_vault(|| {
            let probe_target = format!("{TARGET_PREFIX}/__probe__/m");
            let probe_wide = to_wide(&probe_target);
            let mut credential: *mut CREDENTIALW = ptr::null_mut();
            let ok =
                unsafe { CredReadW(probe_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
            if ok != 0 {
                // A stale probe entry from an interrupted run; free it, the store works.
                unsafe { CredFree(credential as *const c_void) };
                return true;
            }
            last_error() == ERROR_NOT_FOUND
        })
    }

    /// Deletes chunk records of generations other than `active`, best effort.
    ///
    /// Never touches the metadata record. Failures are ignored on purpose: the value
    /// is already committed, and leftover chunks are purged by the next call. The
    /// caller must hold the vault lock.
    fn purge_stale_generations(&self, tag: &str, active: &[u8; 8]) -> usize {
        let active_prefix = generation_prefix(tag, active);
        let all_prefix = format!("{TARGET_PREFIX}/{tag}/{GENERATION_PREFIX}");
        let mut removed = 0usize;
        let Ok(names) = cred_enumerate(&namespace_filter(tag)) else {
            return 0;
        };
        for name in names {
            if !name.starts_with(&all_prefix) || name.starts_with(&active_prefix) {
                continue;
            }
            if matches!(cred_delete(&name), Ok(true)) {
                removed += 1;
            }
        }
        removed
    }

    /// Enumerates a namespace, retrying a transient empty result while records remain.
    ///
    /// `CredEnumerateW` can report `ERROR_NOT_FOUND` while the vault is being modified
    /// by another process. The delete path therefore retries a bounded number of times
    /// instead of silently reporting success with records left behind. The caller must
    /// hold the vault lock.
    fn enumerate_namespace_settled(&self, tag: &str) -> Result<Vec<String>, SecretError> {
        let mut last = Vec::new();
        for attempt in 0..3u32 {
            match cred_enumerate(&namespace_filter(tag)) {
                Ok(names) if !names.is_empty() => return Ok(names),
                Ok(names) => {
                    last = names;
                    if attempt > 0 {
                        return Ok(last);
                    }
                }
                Err(error) => {
                    if attempt == 2 {
                        return Err(error);
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(last)
    }

    /// Removes **every** CamDeck Fork credential of the current user from the vault.
    ///
    /// Maintenance/reset primitive: logout-all, repair after a corrupted vault, and CI
    /// cleanup of throw-away entries. It only ever touches target names under
    /// [`TARGET_PREFIX`], never another application's credentials, and it cannot read
    /// secret values (it only enumerates target names and deletes them).
    pub fn purge_all(&self) -> Result<usize, SecretError> {
        with_vault(|| {
            let filter = format!("{TARGET_PREFIX}/*");
            let mut removed = 0usize;
            for name in cred_enumerate(&filter)? {
                if cred_delete(&name)? {
                    removed += 1;
                }
            }
            Ok(removed)
        })
    }
}

#[async_trait]
impl SecretStore for WindowsCredentialStore {
    fn backend_name(&self) -> &'static str {
        "windows-credential-manager"
    }

    async fn is_available(&self) -> bool {
        self.probe()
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
        with_vault(|| {
            let mut generation = [0u8; 8];
            getrandom::fill(&mut generation).map_err(|_| SecretError::Random)?;

            let chunk_count = expected_chunk_count(payload.len());
            let mut written: Vec<String> = Vec::with_capacity(chunk_count);
            for (index, chunk) in payload.chunks(CHUNK_MAX).enumerate() {
                let target = chunk_target(&tag, &generation, index as u32);
                match cred_write(&target, chunk) {
                    Ok(()) => written.push(target),
                    Err(error) => {
                        // Roll back this generation: the committed metadata is untouched.
                        for target in &written {
                            let _ = cred_delete(target);
                        }
                        return Err(error);
                    }
                }
            }

            let meta = Meta {
                generation,
                total_len: payload.len() as u64,
                chunk_len: CHUNK_MAX as u32,
                chunk_count: chunk_count as u32,
                digest: hashing::sha256(payload),
            };
            if let Err(error) = cred_write(&meta_target(&tag), &meta.encode()) {
                for target in &written {
                    let _ = cred_delete(target);
                }
                return Err(error);
            }

            // Commit point passed; the previous generation is now unreachable.
            let _ = self.purge_stale_generations(&tag, &generation);
            Ok(())
        })
    }

    async fn load(&self, account: &AccountId) -> Result<SecretBytes, SecretError> {
        let tag = account.namespace_tag();
        with_vault(|| {
            let Some(meta_bytes) = cred_read(&meta_target(&tag))? else {
                return Err(SecretError::NotFound);
            };
            let meta = Meta::decode(meta_bytes.expose_secret())?;
            meta.validate()?;

            let mut payload = Zeroizing::new(Vec::with_capacity(meta.total_len as usize));
            for index in 0..meta.chunk_count {
                let target = chunk_target(&tag, &meta.generation, index);
                let Some(chunk) = cred_read(&target)? else {
                    return Err(SecretError::Corrupt);
                };
                let chunk = chunk.expose_secret();
                if chunk.len() != meta.expected_chunk_len(index)? {
                    return Err(SecretError::Corrupt);
                }
                payload.extend_from_slice(chunk);
            }
            if payload.len() != meta.total_len as usize || hashing::sha256(&payload) != meta.digest
            {
                return Err(SecretError::Corrupt);
            }
            SecretBytes::new(std::mem::take(&mut *payload))
        })
    }

    async fn delete(&self, account: &AccountId) -> Result<(), SecretError> {
        let tag = account.namespace_tag();
        with_vault(|| {
            // Remove the metadata first: the value becomes unreadable immediately, so a
            // failure while purging chunks cannot expose a half-deleted secret.
            let meta_bytes = cred_read(&meta_target(&tag))?;
            let had_meta = cred_delete(&meta_target(&tag))?;
            let mut removed = usize::from(had_meta);

            // Delete the chunks we can name deterministically from the metadata; this
            // does not depend on enumeration being consistent.
            if let Some(meta_bytes) = meta_bytes.as_ref()
                && let Ok(meta) = Meta::decode(meta_bytes.expose_secret())
            {
                for index in 0..meta.chunk_count {
                    if cred_delete(&chunk_target(&tag, &meta.generation, index))? {
                        removed += 1;
                    }
                }
            }

            // Then reclaim any other record of this namespace (older generations from
            // an interrupted store, or a corrupt metadata record).
            for name in self.enumerate_namespace_settled(&tag)? {
                if cred_delete(&name)? {
                    removed += 1;
                }
            }
            if !had_meta && removed == 0 {
                return Err(SecretError::NotFound);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Throw-away credential namespace with synchronous cleanup on drop.
    ///
    /// The guard deletes the metadata record first, then every leftover chunk, so a
    /// panicking assertion inside a test cannot leave a credential in the user's
    /// vault. It performs no network access and stores only random test values.
    struct TestAccount {
        account: AccountId,
    }

    impl TestAccount {
        fn new() -> Self {
            let mut random = [0u8; 8];
            getrandom::fill(&mut random).expect("csprng");
            let raw = format!("camdeck-fork-c05-test-{}", hashing::hex_encode(&random));
            Self {
                account: AccountId::new(raw).expect("valid test account"),
            }
        }

        fn tag(&self) -> String {
            self.account.namespace_tag()
        }

        fn leftovers(&self) -> Vec<String> {
            with_vault(|| cred_enumerate(&namespace_filter(&self.tag())).expect("enumerate"))
        }
    }

    impl Drop for TestAccount {
        fn drop(&mut self) {
            let tag = self.account.namespace_tag();
            with_vault(|| {
                let _ = cred_delete(&meta_target(&tag));
                if let Ok(names) = cred_enumerate(&namespace_filter(&tag)) {
                    for name in names {
                        let _ = cred_delete(&name);
                    }
                }
            });
        }
    }

    /// Serializes the Credential Manager integration tests.
    ///
    /// The Windows vault is a single, non-transactional per-user resource: concurrent
    /// write/delete sequences from several test threads can make the vault lose a
    /// deletion (entries reappear after the test asserted they were gone). Tests that
    /// touch the real vault therefore run one at a time; the backend itself additionally
    /// serializes its own operations with `VAULT_LOCK`.
    static CREDENTIAL_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn store() -> WindowsCredentialStore {
        WindowsCredentialStore::new()
    }

    async fn require_backend(store: &WindowsCredentialStore) -> bool {
        if store.is_available().await {
            true
        } else {
            eprintln!("SKIP: Windows Credential Manager is not available on this machine");
            false
        }
    }

    fn random_secret(len: usize) -> SecretBytes {
        let mut raw = vec![0u8; len];
        getrandom::fill(&mut raw).expect("csprng");
        SecretBytes::new(raw).expect("valid secret")
    }

    #[tokio::test]
    async fn windows_credential_manager_roundtrip_and_delete() {
        let _serial = CREDENTIAL_TEST_LOCK.lock().await;
        let backend = store();
        if !require_backend(&backend).await {
            return;
        }
        let test = TestAccount::new();
        let secret = SecretBytes::from_utf8("camdeck-test-token-roundtrip").expect("valid");

        backend.store(&test.account, &secret).await.expect("store");
        let loaded = backend.load(&test.account).await.expect("load");
        assert_eq!(loaded.expose_secret(), secret.expose_secret());
        assert_eq!(test.leftovers().len(), 2, "metadata + one chunk");

        backend.delete(&test.account).await.expect("delete");
        assert_eq!(
            backend.load(&test.account).await.unwrap_err(),
            SecretError::NotFound
        );
        assert!(
            test.leftovers().is_empty(),
            "credentials left behind: {:?}",
            test.leftovers()
        );
        // Deleting again is reported as NotFound but leaves no residue.
        assert_eq!(
            backend.delete(&test.account).await.unwrap_err(),
            SecretError::NotFound
        );
        println!(
            "EVIDENCE windows roundtrip: stored/read/deleted account tag {}; leftover targets: {}",
            test.tag(),
            test.leftovers().len()
        );
    }

    #[tokio::test]
    async fn windows_credential_manager_chunks_payload_above_blob_limit() {
        let _serial = CREDENTIAL_TEST_LOCK.lock().await;
        let backend = store();
        if !require_backend(&backend).await {
            return;
        }
        let test = TestAccount::new();
        // 7000 B is larger than CRED_MAX_CREDENTIAL_BLOB_SIZE (2560 B) and needs
        // three chunks; it also crosses the second chunk boundary (2 * 2560 = 5120).
        eprintln!("EVIDENCE chunks test account tag {}", test.tag());
        let secret = random_secret(7000);
        assert!(secret.len() > CHUNK_MAX);

        backend.store(&test.account, &secret).await.expect("store");
        let leftovers = test.leftovers();
        assert_eq!(leftovers.len(), 1 + expected_chunk_count(secret.len()));
        let loaded = backend.load(&test.account).await.expect("load");
        assert_eq!(loaded.len(), 7000);
        assert_eq!(loaded.expose_secret(), secret.expose_secret());

        backend.delete(&test.account).await.expect("delete");
        assert!(test.leftovers().is_empty());
        println!(
            "EVIDENCE windows chunking: payload {} B -> {} chunks (limit {} B), roundtrip exact, cleanup empty",
            secret.len(),
            expected_chunk_count(secret.len()),
            CHUNK_MAX
        );
    }

    #[tokio::test]
    async fn windows_credential_manager_isolates_accounts() {
        let _serial = CREDENTIAL_TEST_LOCK.lock().await;
        let backend = store();
        if !require_backend(&backend).await {
            return;
        }
        let alice = TestAccount::new();
        let bob = TestAccount::new();
        eprintln!(
            "EVIDENCE isolation test account tags {} {}",
            alice.tag(),
            bob.tag()
        );
        assert_ne!(alice.tag(), bob.tag());
        let alice_secret = SecretBytes::from_utf8("alice-only-token").expect("valid");
        let bob_secret = SecretBytes::from_utf8("bob-only-token").expect("valid");

        backend
            .store(&alice.account, &alice_secret)
            .await
            .expect("store alice");
        backend
            .store(&bob.account, &bob_secret)
            .await
            .expect("store bob");
        assert_eq!(
            backend
                .load(&alice.account)
                .await
                .expect("load alice")
                .expose_secret(),
            b"alice-only-token"
        );
        assert_eq!(
            backend
                .load(&bob.account)
                .await
                .expect("load bob")
                .expose_secret(),
            b"bob-only-token"
        );

        // Deleting one account must not disturb the other.
        backend.delete(&alice.account).await.expect("delete alice");
        assert_eq!(
            backend.load(&alice.account).await.unwrap_err(),
            SecretError::NotFound
        );
        assert_eq!(
            backend
                .load(&bob.account)
                .await
                .expect("load bob")
                .expose_secret(),
            b"bob-only-token"
        );

        // A bucket that was never written is not readable through another account.
        let carol = TestAccount::new();
        assert_eq!(
            backend.load(&carol.account).await.unwrap_err(),
            SecretError::NotFound
        );
        println!("EVIDENCE windows isolation: two account namespaces never cross-read");
    }

    #[tokio::test]
    async fn windows_credential_manager_replace_purges_stale_generation() {
        let _serial = CREDENTIAL_TEST_LOCK.lock().await;
        let backend = store();
        if !require_backend(&backend).await {
            return;
        }
        let test = TestAccount::new();
        eprintln!("EVIDENCE replace test account tag {}", test.tag());
        let first = random_secret(6000);
        let second = random_secret(6000);
        assert_ne!(first.expose_secret(), second.expose_secret());

        backend
            .store(&test.account, &first)
            .await
            .expect("store v1");
        backend
            .store(&test.account, &second)
            .await
            .expect("store v2");

        let loaded = backend.load(&test.account).await.expect("load v2");
        assert_eq!(loaded.expose_secret(), second.expose_secret());
        // Only the committed generation plus metadata may remain.
        assert_eq!(
            test.leftovers().len(),
            1 + expected_chunk_count(second.len()),
            "stale generation was not purged"
        );
        backend.delete(&test.account).await.expect("delete");
        assert!(test.leftovers().is_empty());
        println!("EVIDENCE windows atomic replace: stale generation purged, newest value wins");
    }

    #[tokio::test]
    async fn windows_credential_manager_delete_clears_orphan_chunks() {
        let _serial = CREDENTIAL_TEST_LOCK.lock().await;
        let backend = store();
        if !require_backend(&backend).await {
            return;
        }
        let test = TestAccount::new();
        eprintln!("EVIDENCE orphan test account tag {}", test.tag());
        let mut generation = [0u8; 8];
        getrandom::fill(&mut generation).expect("csprng");
        // Simulate an interrupted store: chunks written for a generation whose
        // metadata commit never happened.
        cred_write(&chunk_target(&test.tag(), &generation, 0), b"orphan-chunk").expect("write");
        assert_eq!(test.leftovers().len(), 1);
        // No metadata => the value does not exist …
        assert_eq!(
            backend.load(&test.account).await.unwrap_err(),
            SecretError::NotFound
        );
        // … but a delete (or a later store) reclaims the orphan chunk.
        backend.delete(&test.account).await.expect("delete orphan");
        assert!(test.leftovers().is_empty());
        println!("EVIDENCE windows crash recovery: orphan chunks reclaimed, load failed closed");
    }

    /// Destructive maintenance test: removes every CamDeck Fork credential record for
    /// this user and asserts the namespace is empty afterwards.
    ///
    /// Ignored by default because it would also delete real credentials a developer had
    /// stored with the desktop app; run it explicitly for cleanup evidence:
    /// `cargo test -p camdeck-security -- --ignored`.
    #[tokio::test]
    #[ignore = "destructive maintenance: wipes the whole CamDeck Fork credential namespace"]
    async fn windows_credential_manager_purge_all_removes_every_namespace() {
        let _serial = CREDENTIAL_TEST_LOCK.lock().await;
        let backend = store();
        if !require_backend(&backend).await {
            return;
        }
        let test = TestAccount::new();
        let secret = random_secret(6000);
        backend.store(&test.account, &secret).await.expect("store");
        let removed = backend.purge_all().expect("purge all");
        assert!(removed >= 1, "purge_all removed nothing");
        let filter = format!("{TARGET_PREFIX}/*");
        let leftovers = cred_enumerate(&filter).expect("enumerate");
        assert!(
            leftovers.is_empty(),
            "credentials left after purge_all: {leftovers:?}"
        );
        println!("EVIDENCE windows purge_all: removed {removed} records; namespace is empty");
    }
    #[test]
    fn meta_record_roundtrip_and_tamper_rejection() {
        let meta = Meta {
            generation: [1, 2, 3, 4, 5, 6, 7, 8],
            total_len: 7000,
            chunk_len: CHUNK_MAX as u32,
            chunk_count: 3,
            digest: [9u8; 32],
        };
        let encoded = meta.encode();
        assert_eq!(encoded.len(), META_LEN);
        assert_eq!(Meta::decode(&encoded).expect("decode"), meta);
        meta.validate().expect("valid meta");

        // Wrong magic, truncated record and impossible fields are rejected.
        let mut wrong_magic = encoded;
        wrong_magic[0] = b'X';
        assert_eq!(
            Meta::decode(&wrong_magic).unwrap_err(),
            SecretError::Corrupt
        );
        assert_eq!(
            Meta::decode(&encoded[..META_LEN - 1]).unwrap_err(),
            SecretError::Corrupt
        );

        let mut bad_count = meta;
        bad_count.chunk_count = 2;
        assert_eq!(bad_count.validate().unwrap_err(), SecretError::Corrupt);

        let mut too_large = meta;
        too_large.total_len = MAX_SECRET_BYTES as u64 + 1;
        assert_eq!(too_large.validate().unwrap_err(), SecretError::Corrupt);

        let mut wrong_chunk_len = meta;
        wrong_chunk_len.chunk_len = 1024;
        assert_eq!(
            wrong_chunk_len.validate().unwrap_err(),
            SecretError::Corrupt
        );
    }

    #[test]
    fn chunk_planning_is_exact() {
        assert_eq!(expected_chunk_count(1), 1);
        assert_eq!(expected_chunk_count(CHUNK_MAX), 1);
        assert_eq!(expected_chunk_count(CHUNK_MAX + 1), 2);
        assert_eq!(expected_chunk_count(MAX_SECRET_BYTES), MAX_CHUNKS);

        let meta = Meta {
            generation: [0u8; 8],
            total_len: (CHUNK_MAX * 2 + 17) as u64,
            chunk_len: CHUNK_MAX as u32,
            chunk_count: 3,
            digest: [0u8; 32],
        };
        assert_eq!(meta.expected_chunk_len(0).unwrap(), CHUNK_MAX);
        assert_eq!(meta.expected_chunk_len(1).unwrap(), CHUNK_MAX);
        assert_eq!(meta.expected_chunk_len(2).unwrap(), 17);
        assert!(meta.expected_chunk_len(3).is_err());
    }

    #[test]
    fn target_names_do_not_contain_account_id() {
        let account = AccountId::new("1234567890").expect("valid");
        let tag = account.namespace_tag();
        let meta = meta_target(&tag);
        let chunk = chunk_target(&tag, &[0u8; 8], 0);
        assert!(meta.starts_with("CamDeckFork/secret/v1/"));
        assert!(chunk.starts_with("CamDeckFork/secret/v1/"));
        assert!(!meta.contains("1234567890"));
        assert!(!chunk.contains("1234567890"));
        // Target names stay far below CRED_MAX_GENERIC_TARGET_NAME_LENGTH.
        assert!(chunk.len() < 256);
    }
}
