//! Additive, bounded **streaming** reader for the loopback media endpoints.
//!
//! [`crate::client::HttpClient`] deliberately caps a whole response body at
//! [`crate::client::MAX_RESPONSE_BODY_BYTES`] (256 KiB) and rejects chunked transfer
//! encoding. That is the right contract for JSON control responses, but a recording
//! consumer of `GET /api/stream.mp4` is an unbounded fMP4 byte stream (and Go's
//! `net/http` uses `Transfer-Encoding: chunked` because the engine does not know the
//! body length up front). This module adds a separate reader with different, explicit
//! invariants:
//!
//! * the response **head** stays bounded ([`crate::client::MAX_RESPONSE_HEAD_BYTES`]);
//! * the **body is never buffered whole**: [`MediaStream::read_chunk`] returns at most
//!   [`STREAM_READ_BUFFER_BYTES`] of decoded payload per call, so the caller controls
//!   memory (the recording worker writes each chunk straight into a
//!   `camdeck_storage::RecordingWriter`);
//! * `chunked`, `Content-Length` and close-delimited bodies are supported; a chunk-size
//!   line is bounded by [`MAX_STREAM_CHUNK_BYTES`] and a malformed/ambiguous framing
//!   (both `Content-Length` and `Transfer-Encoding`) is refused as a protocol error;
//! * no redirect is followed, a non-2xx status is a typed error before any body byte is
//!   read, and the credential is only ever written into the request header — never into
//!   the request line, a log or an error value;
//! * dropping the stream closes the socket, which cancels the engine consumer.
//!
//! The reader is additive: [`crate::client::HttpClient::get`] keeps the 256 KiB limit
//! and the existing tests keep asserting that limit.

use std::io::ErrorKind;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::client::{HttpClientError, MAX_RESPONSE_HEAD_BYTES, validate_request_path};

/// Maximum accepted declared size of one HTTP chunk (or one `Content-Length` body when
/// the caller reads it through this streaming API).
pub const MAX_STREAM_CHUNK_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum payload bytes returned by one [`MediaStream::read_chunk`] call.
pub const STREAM_READ_BUFFER_BYTES: usize = 64 * 1024;
/// Maximum length of a chunk-size or trailer line.
const MAX_LINE_BYTES: usize = 512;

/// A failure while reading a media stream.
///
/// Like [`HttpClientError`], no variant contains a token, a header value or response
/// payload bytes: they carry an IO category or a fixed protocol code only, so they are
/// safe to log and to surface as a typed IPC error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StreamError {
    /// The socket failed.
    #[error("media stream io failed ({0:?})")]
    Io(ErrorKind),
    /// The peer sent framing that is not valid HTTP/1.x.
    #[error("media stream protocol error")]
    Protocol,
    /// A declared chunk or body exceeded the streaming bound.
    #[error("media stream chunk too large")]
    TooLarge,
    /// The stream was already finished.
    #[error("media stream is closed")]
    Closed,
    /// The configured idle timeout elapsed while waiting for more bytes.
    ///
    /// No framing bytes are lost: every partial chunk-size line/trailer and the
    /// chunk-terminator progress live in [`MediaStream`], and this error is only returned
    /// when a raw socket read timed out. The caller may retry `read_chunk`.
    #[error("media stream idle timeout")]
    Timeout,
}

impl From<std::io::Error> for StreamError {
    fn from(error: std::io::Error) -> Self {
        StreamError::Io(error.kind())
    }
}

/// How the response body is delimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    /// `Content-Length: n`.
    Length(u64),
    /// `Transfer-Encoding: chunked`.
    Chunked,
    /// No length and no chunking: the body ends when the server closes.
    CloseDelimited,
}

impl std::fmt::Debug for MediaStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print headers: they can carry server diagnostics, and the request
        // credential is never a header we keep.
        f.debug_struct("MediaStream")
            .field("framing", &self.framing)
            .field("total_bytes", &self.total_bytes)
            .field("finished", &self.finished)
            .finish()
    }
}

/// One open media response whose body can be read incrementally.
pub struct MediaStream {
    socket: TcpStream,
    framing: Framing,
    buffer: Vec<u8>,
    position: usize,
    chunk_remaining: u64,
    chunk_state: ChunkState,
    /// Partial chunk-size or trailer line, persisted across socket reads/timeouts so a
    /// cancel point can never discard framing bytes (C09B-R01).
    line: Vec<u8>,
    /// Bytes of the chunk-data terminator already validated (0 = none, 1 = `\r`).
    crlf_seen: u8,
    /// Applied to raw socket reads only; parser state is never lost on expiry.
    read_timeout: Option<std::time::Duration>,
    content_type: Option<String>,
    status: u16,
    total_bytes: u64,
    finished: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    /// Reading the next chunk-size line.
    Size,
    /// Reading `chunk_remaining` payload bytes.
    Data,
    /// Reading the CRLF that terminates a chunk.
    DataCrlf,
    /// Reading (and discarding) trailer lines until the empty line.
    Trailers,
    /// The zero chunk and its trailers were consumed.
    Done,
}

impl MediaStream {
    /// Wraps an already-connected socket and the head bytes read before the body.
    pub(crate) fn new(
        socket: TcpStream,
        status: u16,
        content_type: Option<String>,
        framing: Framing,
        leftover: Vec<u8>,
    ) -> Self {
        Self {
            socket,
            framing,
            buffer: leftover,
            position: 0,
            chunk_remaining: 0,
            chunk_state: ChunkState::Size,
            line: Vec::with_capacity(32),
            crlf_seen: 0,
            read_timeout: None,
            content_type,
            status,
            total_bytes: 0,
            finished: false,
        }
    }

    /// HTTP status of the opened stream (always 2xx; other statuses are errors).
    pub fn status(&self) -> u16 {
        self.status
    }

    /// `Content-Type` announced by the engine (e.g. `video/mp4`).
    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    /// Decoded payload bytes delivered so far.
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Whether the body was fully consumed.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Sets an idle timeout applied **only** to raw socket reads.
    ///
    /// `read_chunk` returns [`StreamError::Timeout`] when no byte arrives within the
    /// window. All parser state (partial size/trailer line, chunk terminator progress,
    /// chunk remaining) stays inside the stream, so retrying after a timeout resumes
    /// exactly where it stopped. This is deliberately not a cancellation of the parser.
    pub fn set_read_timeout(&mut self, timeout: Option<std::time::Duration>) {
        self.read_timeout = timeout;
    }

    /// Reads the next piece of the decoded body.
    ///
    /// Returns `Ok(None)` at the end of the body. The returned buffer is never larger than
    /// [`STREAM_READ_BUFFER_BYTES`], so a caller can stream an unbounded recording with a
    /// fixed memory budget.
    pub async fn read_chunk(&mut self) -> Result<Option<Vec<u8>>, StreamError> {
        if self.finished {
            return Ok(None);
        }
        match self.framing {
            Framing::Length(length) => self.read_length_chunk(length).await,
            Framing::CloseDelimited => self.read_close_delimited_chunk().await,
            Framing::Chunked => self.read_chunked_chunk().await,
        }
    }

    async fn read_length_chunk(&mut self, length: u64) -> Result<Option<Vec<u8>>, StreamError> {
        if length > MAX_STREAM_CHUNK_BYTES {
            return Err(StreamError::TooLarge);
        }
        if length == 0 {
            self.finished = true;
            return Ok(None);
        }
        let take = (length as usize).min(STREAM_READ_BUFFER_BYTES);
        let data = self.read_buffered(take).await?;
        if data.is_empty() {
            // Content-Length promised bytes but the peer closed early.
            return Err(StreamError::Protocol);
        }
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
        self.framing = Framing::Length(length - data.len() as u64);
        Ok(Some(data))
    }

    async fn read_close_delimited_chunk(&mut self) -> Result<Option<Vec<u8>>, StreamError> {
        if !self.fill().await? {
            self.finished = true;
            return Ok(None);
        }
        let available = self.buffer.len() - self.position;
        let take = available.min(STREAM_READ_BUFFER_BYTES);
        let data = self.buffer[self.position..self.position + take].to_vec();
        self.position += take;
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
        Ok(Some(data))
    }

    async fn read_chunked_chunk(&mut self) -> Result<Option<Vec<u8>>, StreamError> {
        loop {
            match self.chunk_state {
                ChunkState::Done => {
                    self.finished = true;
                    return Ok(None);
                }
                ChunkState::Size => {
                    // `read_line` consumes into `self.line`, so a timeout (or any other
                    // pause) in the middle of a size line resumes without losing bytes.
                    let Some(line) = self.read_line().await? else {
                        return Err(StreamError::Protocol);
                    };
                    let size_text = line.split(';').next().unwrap_or("").trim();
                    if size_text.is_empty()
                        || size_text.len() > 16
                        || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit())
                    {
                        return Err(StreamError::Protocol);
                    }
                    let size =
                        u64::from_str_radix(size_text, 16).map_err(|_| StreamError::Protocol)?;
                    if size > MAX_STREAM_CHUNK_BYTES {
                        return Err(StreamError::TooLarge);
                    }
                    if size == 0 {
                        self.chunk_state = ChunkState::Trailers;
                    } else {
                        self.chunk_remaining = size;
                        self.chunk_state = ChunkState::Data;
                    }
                }
                ChunkState::Data => {
                    let take = (self.chunk_remaining as usize).min(STREAM_READ_BUFFER_BYTES);
                    let data = self.read_buffered(take).await?;
                    if data.is_empty() {
                        return Err(StreamError::Protocol);
                    }
                    self.chunk_remaining -= data.len() as u64;
                    if self.chunk_remaining == 0 {
                        self.chunk_state = ChunkState::DataCrlf;
                    }
                    self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
                    return Ok(Some(data));
                }
                ChunkState::DataCrlf => {
                    // Read exactly `\r\n`, resuming across socket reads and timeouts. The
                    // previous implementation compared whatever one `fill()` returned,
                    // so a legal `\r` / `\n` TCP split aborted a healthy stream.
                    while self.crlf_seen < 2 {
                        if self.position >= self.buffer.len() {
                            if !self.fill().await? {
                                return Err(StreamError::Protocol);
                            }
                            continue;
                        }
                        let byte = self.buffer[self.position];
                        self.position += 1;
                        let expected = if self.crlf_seen == 0 { b'\r' } else { b'\n' };
                        if byte != expected {
                            return Err(StreamError::Protocol);
                        }
                        self.crlf_seen += 1;
                    }
                    self.crlf_seen = 0;
                    self.chunk_state = ChunkState::Size;
                }
                ChunkState::Trailers => {
                    // Trailer section ends with an empty line. Values are not needed by
                    // the caller and are discarded rather than trusted.
                    let Some(line) = self.read_line().await? else {
                        return Err(StreamError::Protocol);
                    };
                    if line.is_empty() {
                        self.chunk_state = ChunkState::Done;
                    }
                }
            }
        }
    }

    /// Reads between 1 and `max` bytes from the decoded buffer, refilling as needed.
    async fn read_buffered(&mut self, max: usize) -> Result<Vec<u8>, StreamError> {
        if max == 0 {
            return Ok(Vec::new());
        }
        if !self.fill().await? {
            return Ok(Vec::new());
        }
        let available = self.buffer.len() - self.position;
        let take = available.min(max);
        let data = self.buffer[self.position..self.position + take].to_vec();
        self.position += take;
        Ok(data)
    }

    /// Reads one CRLF-terminated line, accumulating into `self.line` across awaits.
    ///
    /// Returns `Ok(None)` on EOF before a line was started. On EOF after a partial line,
    /// the caller's `Some(line)` never arrives and it reports a protocol error; on a
    /// timeout the partial line stays in `self.line` and the next call resumes it.
    async fn read_line(&mut self) -> Result<Option<String>, StreamError> {
        loop {
            if self.position >= self.buffer.len() {
                if !self.fill().await? {
                    return Ok(None);
                }
                continue;
            }
            let byte = self.buffer[self.position];
            self.position += 1;
            if byte == b'\n' {
                if self.line.last() == Some(&b'\r') {
                    self.line.pop();
                }
                let line = std::mem::take(&mut self.line);
                return String::from_utf8(line)
                    .map(Some)
                    .map_err(|_| StreamError::Protocol);
            }
            if self.line.len() >= MAX_LINE_BYTES {
                return Err(StreamError::Protocol);
            }
            self.line.push(byte);
        }
    }

    /// Ensures at least one buffered byte is available; `false` means EOF.
    ///
    /// The idle timeout wraps only this raw socket read, after every parsed byte has
    /// already updated the in-struct parser state.
    async fn fill(&mut self) -> Result<bool, StreamError> {
        if self.position < self.buffer.len() {
            return Ok(true);
        }
        self.buffer.clear();
        self.position = 0;
        let mut scratch = [0u8; STREAM_READ_BUFFER_BYTES];
        let read = match self.read_timeout {
            Some(duration) => {
                match tokio::time::timeout(duration, self.socket.read(&mut scratch)).await {
                    Ok(result) => result?,
                    Err(_) => return Err(StreamError::Timeout),
                }
            }
            None => self.socket.read(&mut scratch).await?,
        };
        if read == 0 {
            return Ok(false);
        }
        self.buffer.extend_from_slice(&scratch[..read]);
        Ok(true)
    }
}

/// The parsed head of a streaming response (framing decided, body untouched).
pub(crate) struct StreamHead {
    pub(crate) status: u16,
    pub(crate) content_type: Option<String>,
    pub(crate) framing: Framing,
    pub(crate) headers: std::collections::BTreeMap<String, String>,
    pub(crate) leftover: Vec<u8>,
}

/// Reads the response head of a streaming request, bounded by `deadline`.
///
/// **The deadline is absolute and covers the whole head read, not one read call.** Every
/// individual `read` is armed against the *same* `deadline`, so a server that dribbles one byte
/// at a time cannot extend the total past the ceiling: once the instant passes, the next read
/// resolves `HttpClientError::Timeout`. Per-read timeouts alone would not have that property.
///
/// This is deliberately enforced here, where the blocking read happens, rather than only around
/// the connect: C16g shipped a probe that bounded the TCP connect but left the head read with no
/// deadline at all, so an engine that accepted the request and never answered hung the caller
/// indefinitely.
pub(crate) async fn read_stream_head(
    socket: &mut TcpStream,
    deadline: tokio::time::Instant,
) -> Result<StreamHead, HttpClientError> {
    let mut head = Vec::with_capacity(1024);
    let mut scratch = [0u8; 1024];
    let head_end = loop {
        if head.len() > MAX_RESPONSE_HEAD_BYTES {
            return Err(HttpClientError::ResponseTooLarge);
        }
        if let Some(position) = head.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        let read = match tokio::time::timeout_at(deadline, socket.read(&mut scratch)).await {
            Ok(result) => result.map_err(|error| HttpClientError::Io(error.kind()))?,
            // The absolute deadline elapsed: the peer accepted the request but never completed
            // the head. A typed timeout, never a hang.
            Err(_) => return Err(HttpClientError::Timeout),
        };
        if read == 0 {
            return Err(HttpClientError::Protocol);
        }
        head.extend_from_slice(&scratch[..read]);
    };

    let (status, content_type, headers) = parse_stream_head(&head[..head_end])?;
    if (300..400).contains(&status) {
        return Err(HttpClientError::RedirectBlocked);
    }
    if status == 401 {
        return Err(HttpClientError::Unauthorized);
    }
    if status == 403 {
        return Err(HttpClientError::Forbidden);
    }
    if !(200..300).contains(&status) {
        return Err(HttpClientError::Status(status));
    }

    let leftover = head[head_end + 4..].to_vec();
    let transfer_encoding = headers.get("transfer-encoding").cloned();
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok());
    let framing = match (transfer_encoding, content_length) {
        (Some(_), Some(_)) => return Err(HttpClientError::Protocol),
        (Some(ref encoding), None) if encoding.eq_ignore_ascii_case("chunked") => Framing::Chunked,
        (Some(_), None) => return Err(HttpClientError::Protocol),
        (None, Some(length)) => Framing::Length(length as u64),
        (None, None) => Framing::CloseDelimited,
    };
    Ok(StreamHead {
        status,
        content_type,
        framing,
        headers,
        leftover,
    })
}

/// Parsed `(status, content-type, headers)` of a streaming response head.
pub(crate) type ParsedStreamHead = (
    u16,
    Option<String>,
    std::collections::BTreeMap<String, String>,
);

/// Parses the head of a streaming response.
///
/// Returns `(status, content-type, headers)`. It accepts `Transfer-Encoding: chunked`
/// (unlike [`parse_response_head`], which serves the bounded JSON client) but refuses
/// ambiguous `Content-Length` values and any header line without a colon. Framing is
/// decided by [`read_stream_head`], which also rejects both `Content-Length` and a
/// non-chunked `Transfer-Encoding`.
pub(crate) fn parse_stream_head(head: &[u8]) -> Result<ParsedStreamHead, HttpClientError> {
    let text = std::str::from_utf8(head).map_err(|_| HttpClientError::Protocol)?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or(HttpClientError::Protocol)?;
    let mut parts = status_line.split(' ');
    let version = parts.next().ok_or(HttpClientError::Protocol)?;
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HttpClientError::Protocol);
    }
    let status: u16 = parts
        .next()
        .ok_or(HttpClientError::Protocol)?
        .parse()
        .map_err(|_| HttpClientError::Protocol)?;
    if !(100..=599).contains(&status) {
        return Err(HttpClientError::Protocol);
    }
    let mut content_length: Option<usize> = None;
    let mut content_type: Option<String> = None;
    let mut headers = std::collections::BTreeMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpClientError::Protocol);
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        match name.as_str() {
            "content-length" => {
                let length: usize = value.parse().map_err(|_| HttpClientError::Protocol)?;
                if content_length.is_some() && content_length != Some(length) {
                    return Err(HttpClientError::Protocol);
                }
                content_length = Some(length);
            }
            "content-type" => {
                content_type = Some(value.clone());
            }
            _ => {}
        }
        headers.entry(name).or_insert(value);
    }
    Ok((status, content_type, headers))
}

/// Validates a media request path before opening a stream (same rule as the JSON client).
pub(crate) fn validate_media_path(path: &str) -> Result<(), HttpClientError> {
    validate_request_path(path)
}

/// Writes one streaming GET request. The capability (if any) is only written as a header.
pub(crate) async fn write_stream_request(
    socket: &mut TcpStream,
    host: &str,
    path: &str,
    authorization: &str,
    signature_headers: &str,
) -> Result<(), HttpClientError> {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\n{authorization}{signature_headers}Accept: */*\r\nConnection: close\r\n\r\n"
    );
    socket
        .write_all(request.as_bytes())
        .await
        .map_err(|error| HttpClientError::Io(error.kind()))?;
    socket
        .flush()
        .await
        .map_err(|error| HttpClientError::Io(error.kind()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{
        HEADER_SERVER_PROOF, HttpClient, HttpTimeouts, LoopbackEndpoint, MAX_RESPONSE_BODY_BYTES,
    };
    use camdeck_security::SessionKey;
    use camdeck_security::mac::{self, CONTROL_RESPONSE_DOMAIN};
    use camdeck_security::token::{self, CapabilityOps, CapabilityToken};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::Duration;

    /// One-shot HTTP server: accepts one connection, captures the request, writes `response`.
    type Responder = Box<dyn FnOnce(&str) -> Vec<u8> + Send>;

    fn serve_once(response: Responder) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            let mut request = Vec::new();
            let mut scratch = [0u8; 1024];
            loop {
                let read = socket.read(&mut scratch).expect("read request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&scratch[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let request_text = String::from_utf8_lossy(&request).into_owned();
            let body = response(&request_text);
            socket.write_all(&body).expect("write response");
            socket.flush().expect("flush");
            request_text
        });
        (port, handle)
    }

    /// One-shot HTTP server that writes a fixed response in scripted segments, each after
    /// the given delay. It deterministically splits HTTP framing across TCP reads.
    fn serve_scripted(
        segments: Vec<(Duration, Vec<u8>)>,
    ) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            let mut request = Vec::new();
            let mut scratch = [0u8; 1024];
            loop {
                let read = socket.read(&mut scratch).expect("read request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&scratch[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            for (delay, bytes) in segments {
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                socket.write_all(&bytes).expect("write segment");
                socket.flush().expect("flush");
            }
            String::from_utf8_lossy(&request).into_owned()
        });
        (port, handle)
    }

    fn chunked_head() -> Vec<u8> {
        b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec()
    }

    fn capability_client(port: u16, token: CapabilityToken) -> HttpClient {
        HttpClient::new_capability(
            LoopbackEndpoint::new(port).expect("endpoint"),
            token,
            HttpTimeouts {
                connect: Duration::from_secs(2),
                total: Duration::from_secs(30),
            },
        )
    }

    fn mint_token(key: &SessionKey, stream: &str) -> CapabilityToken {
        token::issue(
            key,
            stream,
            CapabilityOps::READ,
            Duration::from_secs(60),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_secs(),
        )
        .expect("mint")
    }

    async fn collect(client: &HttpClient, path: &str) -> (u16, Option<String>, u64, Vec<u8>) {
        let mut stream = client.open_stream(path).await.expect("open stream");
        let status = stream.status();
        let content_type = stream.content_type().map(str::to_string);
        let mut body = Vec::new();
        while let Some(chunk) = stream.read_chunk().await.expect("chunk") {
            assert!(chunk.len() <= STREAM_READ_BUFFER_BYTES);
            body.extend_from_slice(&chunk);
        }
        let total = stream.total_bytes();
        assert!(stream.is_finished());
        (status, content_type, total, body)
    }

    #[tokio::test]
    async fn reassembles_a_chunked_body_larger_than_the_json_body_cap() {
        let payload = vec![0x5Au8; MAX_RESPONSE_BODY_BYTES * 2 + 17];
        let (port, handle) = serve_once(Box::new({
            let payload = payload.clone();
            move |_request| {
                let mut response =
                    b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\n\r\n"
                        .to_vec();
                for chunk in payload.chunks(7_000) {
                    response.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                    response.extend_from_slice(chunk);
                    response.extend_from_slice(b"\r\n");
                }
                response.extend_from_slice(b"0\r\nX-Trailer: ignored\r\n\r\n");
                response
            }
        }));
        let key = SessionKey::generate().expect("key");
        let token = mint_token(&key, "stream-1");
        let encoded = token.expose_token().expect("encode").to_string();
        let client = capability_client(port, token);
        let (status, content_type, total, body) =
            collect(&client, "/api/stream.mp4?src=stream-1").await;
        assert_eq!(status, 200);
        assert_eq!(content_type.as_deref(), Some("video/mp4"));
        assert_eq!(body, payload);
        assert_eq!(total as usize, payload.len());
        let request = handle.join().expect("server");
        assert!(
            request.starts_with("GET /api/stream.mp4?src=stream-1 HTTP/1.1\r\n"),
            "request line must not carry the token: {request}"
        );
        assert!(
            request.contains(&format!("Authorization: Bearer {encoded}\r\n")),
            "the capability travels in the header only"
        );
        assert!(!request.contains("duration="));
    }

    #[tokio::test]
    async fn chunk_terminator_split_across_two_reads_is_resumed() {
        // Legal HTTP/1.1 body: the CRLF that terminates the 5-byte data chunk arrives as
        // `\r` and `\n` in two separate TCP reads. C09B-R01: this must not abort.
        let (port, handle) = serve_scripted(vec![
            (Duration::ZERO, chunked_head()),
            (Duration::ZERO, b"5\r\nhello\r".to_vec()),
            (Duration::from_millis(60), b"\n".to_vec()),
            (Duration::ZERO, b"0\r\n\r\n".to_vec()),
        ]);
        let key = SessionKey::generate().expect("key");
        let client = capability_client(port, mint_token(&key, "s"));
        let (_, _, _, body) = collect(&client, "/api/stream.mp4?src=s").await;
        assert_eq!(body, b"hello");
        let _ = handle.join();
    }

    #[tokio::test]
    async fn timeout_in_the_middle_of_a_chunk_size_line_resumes_without_losing_bytes() {
        // The first size line is `1f\r\n` for 31 bytes of payload; only `1` arrives before
        // the idle timeout. The parser must keep that byte and resume rather than treat
        // the timeout as a protocol/crash.
        let payload = vec![b'x'; 31];
        let mut rest = b"f\r\n".to_vec();
        rest.extend_from_slice(&payload);
        rest.extend_from_slice(b"\r\n0\r\n\r\n");
        let (port, handle) = serve_scripted(vec![
            (Duration::ZERO, chunked_head()),
            (Duration::ZERO, b"1".to_vec()),
            (Duration::from_millis(350), rest),
        ]);
        let key = SessionKey::generate().expect("key");
        let client = capability_client(port, mint_token(&key, "s"));
        let mut stream = client
            .open_stream("/api/stream.mp4?src=s")
            .await
            .expect("open");
        stream.set_read_timeout(Some(Duration::from_millis(100)));
        assert_eq!(stream.read_chunk().await, Err(StreamError::Timeout));
        // The server sends the rest after 350 ms; the parser kept the partial `1` line.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            stream.read_chunk().await.expect("resumed chunk"),
            Some(payload.clone())
        );
        assert_eq!(stream.read_chunk().await.expect("eof"), None);
        assert_eq!(stream.total_bytes(), payload.len() as u64);
        let _ = handle.join();
    }

    #[tokio::test]
    async fn timeout_between_chunk_terminator_bytes_resumes() {
        // Data arrives, then `\r` is consumed and the timeout fires before `\n`.
        let (port, handle) = serve_scripted(vec![
            (Duration::ZERO, chunked_head()),
            (Duration::ZERO, b"5\r\nhello\r".to_vec()),
            (Duration::from_millis(350), b"\n0\r\n\r\n".to_vec()),
        ]);
        let key = SessionKey::generate().expect("key");
        let client = capability_client(port, mint_token(&key, "s"));
        let mut stream = client
            .open_stream("/api/stream.mp4?src=s")
            .await
            .expect("open");
        stream.set_read_timeout(Some(Duration::from_millis(100)));
        assert_eq!(
            stream.read_chunk().await.expect("data chunk"),
            Some(b"hello".to_vec())
        );
        // `\r` arrived with the data; the terminator is incomplete, so this is a timeout,
        // not a protocol error.
        assert_eq!(stream.read_chunk().await, Err(StreamError::Timeout));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(stream.read_chunk().await.expect("resumed eof"), None);
        let _ = handle.join();
    }

    #[tokio::test]
    async fn supports_content_length_and_close_delimited_bodies() {
        let payload = b"fmp4-bytes".to_vec();
        let (port, handle) = serve_once(Box::new({
            let payload = payload.clone();
            move |_request| {
                let mut response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: video/mp4\r\n\r\n",
                    payload.len()
                )
                .into_bytes();
                response.extend_from_slice(&payload);
                response
            }
        }));
        let key = SessionKey::generate().expect("key");
        let client = capability_client(port, mint_token(&key, "s"));
        let (_, _, _, body) = collect(&client, "/api/stream.mp4?src=s").await;
        assert_eq!(body, payload);
        handle.join().expect("server");

        let (port, handle) = serve_once(Box::new({
            let payload = payload.clone();
            move |_request| {
                let mut response = b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\n\r\n".to_vec();
                response.extend_from_slice(&payload);
                response
            }
        }));
        let key = SessionKey::generate().expect("key");
        let client = capability_client(port, mint_token(&key, "s"));
        let (_, _, _, body) = collect(&client, "/api/stream.mp4?src=s").await;
        assert_eq!(body, payload);
        handle.join().expect("server");
    }

    #[tokio::test]
    async fn rejects_ambiguous_or_malformed_framing() {
        for response in [
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
        ] {
            let (port, handle) = serve_once(Box::new({
                let response = response.to_string();
                move |_request| response.into_bytes()
            }));
            let key = SessionKey::generate().expect("key");
            let client = capability_client(port, mint_token(&key, "s"));
            let outcome = client.open_stream("/api/stream.mp4?src=s").await;
            match outcome {
                Err(HttpClientError::Protocol) => {}
                Err(other) => panic!("unexpected error: {other:?}"),
                Ok(mut stream) => {
                    assert_eq!(
                        stream.read_chunk().await.expect_err("malformed chunk size"),
                        StreamError::Protocol
                    );
                }
            }
            let _ = handle.join();
        }
    }

    #[tokio::test]
    async fn status_errors_are_typed_before_any_body_is_read() {
        for (status, expected) in [
            (302u16, HttpClientError::RedirectBlocked),
            (401, HttpClientError::Unauthorized),
            (403, HttpClientError::Forbidden),
            (503, HttpClientError::Status(503)),
        ] {
            let (port, handle) = serve_once(Box::new(move |_request| {
                format!("HTTP/1.1 {status} Nope\r\nContent-Length: 0\r\n\r\n").into_bytes()
            }));
            let key = SessionKey::generate().expect("key");
            let client = capability_client(port, mint_token(&key, "s"));
            assert_eq!(
                client.open_stream("/api/stream.mp4?src=s").await.err(),
                Some(expected)
            );
            let _ = handle.join();
        }
    }

    #[tokio::test]
    async fn session_stream_verifies_the_server_proof() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server_key = Arc::clone(&key);
        let (port, handle) = serve_once(Box::new(move |request| {
            let nonce = request
                .lines()
                .find_map(|line| line.strip_prefix("X-CamDeck-Nonce: "))
                .expect("nonce header")
                .trim();
            let proof = mac::sign_hex(
                &server_key,
                CONTROL_RESPONSE_DOMAIN,
                &[b"200", nonce.as_bytes()],
            );
            format!(
                "HTTP/1.1 200 OK\r\n{HEADER_SERVER_PROOF}: {proof}\r\nContent-Length: 2\r\n\r\nok"
            )
            .into_bytes()
        }));
        let client = HttpClient::new_session(
            LoopbackEndpoint::new(port).expect("endpoint"),
            key,
            HttpTimeouts {
                connect: Duration::from_secs(2),
                total: Duration::from_secs(5),
            },
        );
        let (_, _, _, body) = collect(&client, "/api/stream.mp4?src=s").await;
        assert_eq!(body, b"ok");
        handle.join().expect("server");
    }

    #[tokio::test]
    async fn missing_server_proof_is_rejected_for_session_streams() {
        let (port, handle) = serve_once(Box::new(|_request| {
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec()
        }));
        let key = Arc::new(SessionKey::generate().expect("key"));
        let client = HttpClient::new_session(
            LoopbackEndpoint::new(port).expect("endpoint"),
            key,
            HttpTimeouts {
                connect: Duration::from_secs(2),
                total: Duration::from_secs(5),
            },
        );
        assert_eq!(
            client.open_stream("/api/stream.mp4?src=s").await.err(),
            Some(HttpClientError::ServerProofMissing)
        );
        let _ = handle.join();
    }

    #[tokio::test]
    async fn the_token_is_only_used_in_the_header() {
        // A real minted token is a random, recognizable string: prove it never reaches
        // the request line (a URL would leak it into proxies/logs/history).
        let key = SessionKey::generate().expect("key");
        let token = mint_token(&key, "stream-1");
        let encoded = token.expose_token().expect("encode").to_string();
        let (port, handle) = serve_once(Box::new(|_request| {
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec()
        }));
        let client = capability_client(port, token);
        let _ = client.open_stream("/api/stream.mp4?src=stream-1").await;
        let request = handle.join().expect("server");
        let request_line = request.lines().next().expect("request line");
        assert!(
            !request_line.contains(&encoded),
            "token leaked into the URL"
        );
        assert!(
            request.contains(&format!("Authorization: Bearer {encoded}\r\n")),
            "the token must travel as a header"
        );
    }
}
