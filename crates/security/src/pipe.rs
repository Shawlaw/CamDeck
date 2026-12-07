//! The inherited-pipe handshake: supervisor → engine child, over stdin only.
//!
//! # Protocol `CAMDECK-PIPE/1`
//!
//! The supervisor creates an *anonymous* pipe (`Stdio::piped()`), passes the read end
//! to the child as its **stdin** handle, writes the handshake and then closes the pipe
//! (EOF). Nothing secret is ever placed in argv, the environment, a configuration file
//! or a log; the only copy of the session key that exists on the child side is in its
//! process memory after it has read this frame.
//!
//! ```text
//! <line>  CAMDECK-PIPE/1 <session-key-b64url> <config-bytes-decimal> <config-sha256-hex>\n
//! <body>  exactly <config-bytes-decimal> bytes of UTF-8 engine YAML
//! <eof>   the writer closes stdin; the reader must see EOF right after the body
//! ```
//!
//! - The line is ASCII and at most [`MAX_HANDSHAKE_LINE_BYTES`] bytes.
//! - The session key is 32 random bytes encoded as 43 characters of
//!   base64url without padding (canonical form: the reader rejects any other
//!   encoding of the same bytes, so a second encoding cannot be used to smuggle a
//!   value past a comparison).
//! - The body is at most [`MAX_ENGINE_CONFIG_BYTES`] bytes and is *not* secret, but
//!   it must never be persisted: the engine config exists in memory only. The digest
//!   lets the child detect a truncated or re-ordered pipe.
//! - The reader verifies the digest, then requires EOF ([`PipeError::TrailingData`]
//!   otherwise). The writer writes the line and the body with `write_all` and flushes
//!   before closing.
//!
//! # Engine-side contract (C10)
//!
//! The Go reader that C10 implements must:
//! 1. read one line (bounded), split on single spaces into exactly four fields;
//! 2. reject any version other than `CAMDECK-PIPE/1`;
//! 3. decode the key as base64url-no-padding to exactly 32 bytes;
//! 4. read exactly the announced number of body bytes, verify SHA-256;
//! 5. require the next read to be EOF;
//! 6. keep the key in memory only and use it for the loopback control API as an HMAC
//!    key — it must **never** be logged, written to a file, copied into the environment
//!    or put on the wire. The control API contract is: signed requests
//!    (`X-CamDeck-Timestamp`/`Nonce`/`Signature`) and a `X-CamDeck-Server-Proof`
//!    response header; see `docs/adr/0002-secret-store-and-sidecar-ipc.md` §4 and
//!    `crates/engine/src/client.rs` for the canonical strings.
//!
//! Until C10 lands, `camdeck-mock-sidecar` in `crates/engine` is the reference
//! implementation of this contract and the lifecycle tests exercise it end-to-end.

use crate::error::SecretError;
use crate::hashing;
use crate::secret::{SessionKey, ct_eq_str};
use std::io::{BufRead, Read, Write};
use zeroize::Zeroizing;

/// Handshake line prefix and protocol version.
pub const PROTOCOL_LINE_PREFIX: &str = "CAMDECK-PIPE/1";
/// Maximum size of the handshake line, including the trailing newline.
pub const MAX_HANDSHAKE_LINE_BYTES: usize = 512;
/// Maximum size of the in-memory engine configuration.
pub const MAX_ENGINE_CONFIG_BYTES: usize = 256 * 1024;
/// Length of the canonical base64url encoding of a 32-byte session key.
pub const SESSION_KEY_B64_LEN: usize = 43;
/// Length of a lowercase hex SHA-256 digest.
pub const CONFIG_DIGEST_HEX_CHARS: usize = 64;

/// A failure while encoding, writing or reading the handshake.
///
/// No variant carries the session key, the engine config or any other payload.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PipeError {
    /// The pipe reported an I/O error of this kind.
    #[error("handshake pipe io error ({0:?})")]
    Io(std::io::ErrorKind),
    /// The handshake line is longer than [`MAX_HANDSHAKE_LINE_BYTES`] or unterminated.
    #[error("handshake line too long or unterminated")]
    LineTooLong,
    /// The handshake line does not follow the protocol.
    #[error("handshake format is invalid")]
    InvalidFormat,
    /// The protocol version is not supported by this build.
    #[error("unsupported handshake protocol version")]
    UnsupportedVersion,
    /// The engine config exceeds [`MAX_ENGINE_CONFIG_BYTES`].
    #[error("engine config exceeds the maximum size")]
    ConfigTooLarge,
    /// The announced digest does not match the received body.
    #[error("engine config digest mismatch")]
    DigestMismatch,
    /// Bytes were received after the handshake frame; the reader requires EOF.
    #[error("unexpected trailing bytes after the handshake frame")]
    TrailingData,
    /// The session key field is not a canonical 32-byte base64url value.
    #[error("handshake session key is invalid")]
    InvalidSessionKey,
}

fn map_io(error: &std::io::Error) -> PipeError {
    PipeError::Io(error.kind())
}

/// A decoded handshake: the session key and the in-memory engine config.
pub struct Handshake {
    session_key: SessionKey,
    engine_config: Vec<u8>,
    config_digest_hex: String,
}

impl Handshake {
    /// The session key delivered by the supervisor (memory only).
    pub fn session_key(&self) -> &SessionKey {
        &self.session_key
    }

    /// The engine YAML that was delivered in the same pipe frame.
    pub fn engine_config(&self) -> &[u8] {
        &self.engine_config
    }

    /// Lowercase hex SHA-256 of [`Handshake::engine_config`].
    pub fn config_digest_hex(&self) -> &str {
        &self.config_digest_hex
    }

    /// Splits the frame into its parts, wiping the config buffer when it is dropped.
    pub fn into_parts(self) -> (SessionKey, Zeroizing<Vec<u8>>) {
        (self.session_key, Zeroizing::new(self.engine_config))
    }
}

impl std::fmt::Debug for Handshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Handshake {{ session_key: <redacted>, config_len: {}, config_digest: {} }}",
            self.engine_config.len(),
            self.config_digest_hex
        )
    }
}

/// Encodes a handshake frame into one zeroizing buffer.
pub fn encode_handshake(
    session_key: &SessionKey,
    engine_config: &[u8],
) -> Result<Zeroizing<Vec<u8>>, PipeError> {
    if engine_config.is_empty() {
        return Err(PipeError::InvalidFormat);
    }
    if engine_config.len() > MAX_ENGINE_CONFIG_BYTES {
        return Err(PipeError::ConfigTooLarge);
    }
    let key_b64 = session_key.to_base64();
    let key_text = key_b64
        .expose_secret_utf8()
        .map_err(|_| PipeError::InvalidSessionKey)?;
    let digest = hashing::sha256_hex(engine_config);
    // `Zeroizing<String>` wipes the line (which contains the key) on drop.
    let line = Zeroizing::new(format!(
        "{PROTOCOL_LINE_PREFIX} {key_text} {} {digest}\n",
        engine_config.len()
    ));
    if line.len() > MAX_HANDSHAKE_LINE_BYTES {
        return Err(PipeError::LineTooLong);
    }
    let mut frame = Zeroizing::new(Vec::with_capacity(line.len() + engine_config.len()));
    frame.extend_from_slice(line.as_bytes());
    frame.extend_from_slice(engine_config);
    Ok(frame)
}

/// Writes a handshake frame and flushes it.
///
/// The caller must close the write end afterwards (the reader requires EOF) and must
/// not reuse this writer for anything else. Returns the config digest for diagnostics
/// (it is a one-way digest, safe to log).
pub fn write_handshake<W: Write>(
    writer: &mut W,
    session_key: &SessionKey,
    engine_config: &[u8],
) -> Result<String, PipeError> {
    let frame = encode_handshake(session_key, engine_config)?;
    writer.write_all(&frame).map_err(|e| map_io(&e))?;
    writer.flush().map_err(|e| map_io(&e))?;
    Ok(hashing::sha256_hex(engine_config))
}

/// Reads and validates a handshake frame, requiring EOF immediately after it.
///
/// This is the reference reader for the contract that C10 will implement in Go, and
/// the reader used by `camdeck-mock-sidecar`.
pub fn read_handshake<R: BufRead>(reader: &mut R) -> Result<Handshake, PipeError> {
    let mut line = Zeroizing::new(Vec::new());
    {
        let mut bounded = reader.take((MAX_HANDSHAKE_LINE_BYTES + 2) as u64);
        bounded
            .read_until(b'\n', &mut line)
            .map_err(|e| map_io(&e))?;
    }
    if line.is_empty() {
        return Err(PipeError::InvalidFormat);
    }
    if line.len() > MAX_HANDSHAKE_LINE_BYTES + 1 || !line.ends_with(b"\n") {
        return Err(PipeError::LineTooLong);
    }
    let line =
        std::str::from_utf8(&line[..line.len() - 1]).map_err(|_| PipeError::InvalidFormat)?;
    let fields: Vec<&str> = line.split(' ').collect();
    if fields.len() != 4 {
        return Err(PipeError::InvalidFormat);
    }
    if fields[0] != PROTOCOL_LINE_PREFIX {
        return Err(PipeError::UnsupportedVersion);
    }
    let session_key = SessionKey::parse_base64(fields[1])
        .map_err(|_: SecretError| PipeError::InvalidSessionKey)?;
    let config_len: usize = fields[2].parse().map_err(|_| PipeError::InvalidFormat)?;
    if config_len == 0 {
        return Err(PipeError::InvalidFormat);
    }
    if config_len > MAX_ENGINE_CONFIG_BYTES {
        return Err(PipeError::ConfigTooLarge);
    }
    if fields[3].len() != CONFIG_DIGEST_HEX_CHARS {
        return Err(PipeError::InvalidFormat);
    }
    let announced_digest = fields[3].to_ascii_lowercase();

    let mut engine_config = vec![0u8; config_len];
    reader
        .read_exact(&mut engine_config)
        .map_err(|e| map_io(&e))?;
    let digest = hashing::sha256_hex(&engine_config);
    if !ct_eq_str(&digest, &announced_digest) {
        return Err(PipeError::DigestMismatch);
    }

    let mut extra = [0u8; 1];
    match reader.read(&mut extra) {
        Ok(0) => {}
        Ok(_) => return Err(PipeError::TrailingData),
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
            return Err(PipeError::TrailingData);
        }
        Err(error) => return Err(map_io(&error)),
    }

    Ok(Handshake {
        session_key,
        engine_config,
        config_digest_hex: digest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const CONFIG: &[u8] = b"api:\n  listen: 127.0.0.1:4711\nrtsp:\n  listen: \"\"\n";

    fn write_frame(key: &SessionKey, config: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        write_handshake(&mut frame, key, config).expect("write handshake");
        frame
    }

    #[test]
    fn handshake_roundtrip_preserves_key_and_config() {
        let key = SessionKey::generate().expect("csprng");
        let frame = write_frame(&key, CONFIG);
        let mut reader = Cursor::new(&frame[..]);
        let handshake = read_handshake(&mut reader).expect("read handshake");
        assert_eq!(handshake.session_key(), &key);
        assert_eq!(handshake.engine_config(), CONFIG);
        assert_eq!(handshake.config_digest_hex(), hashing::sha256_hex(CONFIG));
        assert!(!format!("{handshake:?}").contains(&key.fingerprint()));
        // First line carries exactly the documented fields.
        let first_line = frame.split(|b| *b == b'\n').next().expect("line");
        let text = std::str::from_utf8(first_line).expect("ascii");
        let fields: Vec<&str> = text.split(' ').collect();
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], PROTOCOL_LINE_PREFIX);
        assert_eq!(fields[1].len(), SESSION_KEY_B64_LEN);
        assert_eq!(fields[2], CONFIG.len().to_string());
        assert_eq!(fields[3].len(), CONFIG_DIGEST_HEX_CHARS);
    }

    #[test]
    fn handshake_is_deterministic_for_same_inputs() {
        let key = SessionKey::generate().expect("csprng");
        assert_eq!(write_frame(&key, CONFIG), write_frame(&key, CONFIG));
    }

    #[test]
    fn handshake_rejects_tampered_config() {
        let key = SessionKey::generate().expect("csprng");
        let mut frame = write_frame(&key, CONFIG);
        // Flip one body byte: the digest must reject it.
        let last = frame.len() - 1;
        frame[last] ^= 0x01;
        let mut reader = Cursor::new(&frame[..]);
        assert_eq!(
            read_handshake(&mut reader).unwrap_err(),
            PipeError::DigestMismatch
        );
    }

    #[test]
    fn handshake_rejects_truncated_config() {
        let key = SessionKey::generate().expect("csprng");
        let mut frame = write_frame(&key, CONFIG);
        frame.truncate(frame.len() - 5);
        let mut reader = Cursor::new(&frame[..]);
        assert_eq!(
            read_handshake(&mut reader).unwrap_err(),
            PipeError::Io(std::io::ErrorKind::UnexpectedEof)
        );
    }

    #[test]
    fn handshake_rejects_trailing_data() {
        let key = SessionKey::generate().expect("csprng");
        let mut frame = write_frame(&key, CONFIG);
        frame.extend_from_slice(b"\n");
        let mut reader = Cursor::new(&frame[..]);
        assert_eq!(
            read_handshake(&mut reader).unwrap_err(),
            PipeError::TrailingData
        );
    }

    #[test]
    fn handshake_rejects_wrong_version_and_format() {
        let key = SessionKey::generate().expect("csprng");
        let frame = write_frame(&key, CONFIG);
        let text = String::from_utf8(frame.clone()).expect("utf8 frame");

        let wrong_version = text.replacen(PROTOCOL_LINE_PREFIX, "CAMDECK-PIPE/2", 1);
        assert_eq!(
            read_handshake(&mut Cursor::new(wrong_version.as_bytes())).unwrap_err(),
            PipeError::UnsupportedVersion
        );

        let missing_digest = format!(
            "{}\n",
            text.split(' ').take(3).collect::<Vec<_>>().join(" ")
        );
        assert_eq!(
            read_handshake(&mut Cursor::new(missing_digest.as_bytes())).unwrap_err(),
            PipeError::InvalidFormat
        );

        let bad_key = text.replacen(
            key.to_base64().expose_secret_utf8().unwrap(),
            "not-a-valid-session-key",
            1,
        );
        assert_eq!(
            read_handshake(&mut Cursor::new(bad_key.as_bytes())).unwrap_err(),
            PipeError::InvalidSessionKey
        );

        assert_eq!(
            read_handshake(&mut Cursor::new(b"".as_slice())).unwrap_err(),
            PipeError::InvalidFormat
        );
    }

    #[test]
    fn handshake_rejects_unterminated_line_and_oversize_config() {
        let key = SessionKey::generate().expect("csprng");
        let long_line = format!("{PROTOCOL_LINE_PREFIX} no-newline-at-all");
        assert_eq!(
            read_handshake(&mut Cursor::new(long_line.as_bytes())).unwrap_err(),
            PipeError::LineTooLong
        );

        let oversized = vec![b'x'; MAX_ENGINE_CONFIG_BYTES + 1];
        assert_eq!(
            encode_handshake(&key, &oversized).unwrap_err(),
            PipeError::ConfigTooLarge
        );
        assert_eq!(
            encode_handshake(&key, b"").unwrap_err(),
            PipeError::InvalidFormat
        );
    }
}
