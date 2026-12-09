//! Loopback-only control-API client with signed requests, strict timeouts and no
//! redirect following.
//!
//! # Invariants
//!
//! - The endpoint type is only constructible through [`LoopbackEndpoint::parse`] or
//!   [`LoopbackEndpoint::new`], both of which accept **only** `127.0.0.1` / `::1`
//!   literals. `localhost`, `127.0.0.2`, `0.0.0.0`, IPv4-mapped IPv6 addresses and any
//!   host name are rejected, so the client can never be pointed at a remote host and
//!   cannot be tricked into a DNS resolution (there is no resolution: the socket
//!   address is built from the parsed literal).
//! - **The session key never travels over the socket.** Session-authenticated requests
//!   carry a timestamp, a random nonce and an HMAC-SHA-256 signature over
//!   `METHOD / PATH / TIMESTAMP / NONCE / HOST`; the server proves possession of the
//!   same key with a response header over the status and the request nonce. A process
//!   that wins the loopback port race therefore cannot learn the session key, and a
//!   forged server response is detected instead of being trusted. See
//!   `camdeck_security::mac`.
//! - Per-stream media requests use a short-lived capability token as a bearer
//!   credential (already scoped to one stream, one operation set and ≤ 60 s). That
//!   token is not the session key; a stolen token cannot drive the control API.
//! - Requests are hand-written HTTP/1.1 with a fixed header set: no proxy
//!   environment variables, no redirects (a `3xx` is an error, never followed), no
//!   chunked responses, bounded headers and bodies.
//! - Error variants carry an `io::ErrorKind` or a status code only, so they are safe to
//!   log and to surface in the UI.

use camdeck_security::mac::{self, CONTROL_REQUEST_DOMAIN, CONTROL_RESPONSE_DOMAIN};
use camdeck_security::secret::random_bytes;
use camdeck_security::token::CapabilityToken;
use camdeck_security::{SessionKey, hashing};
use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use zeroize::{Zeroize, Zeroizing};

/// Maximum accepted size of the response head (status line + headers).
pub const MAX_RESPONSE_HEAD_BYTES: usize = 16 * 1024;
/// Maximum accepted size of a response body.
pub const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024;
/// Maximum accepted size of a request path.
pub const MAX_REQUEST_PATH_BYTES: usize = 512;
/// Header carrying the request timestamp (Unix seconds).
pub const HEADER_TIMESTAMP: &str = "x-camdeck-timestamp";
/// Header carrying the per-request nonce (hex).
pub const HEADER_NONCE: &str = "x-camdeck-nonce";
/// Header carrying the request HMAC signature (hex).
pub const HEADER_SIGNATURE: &str = "x-camdeck-signature";
/// Header carrying the server's HMAC proof (hex).
pub const HEADER_SERVER_PROOF: &str = "x-camdeck-server-proof";
/// Maximum accepted clock skew for a signed request.
pub const MAX_CLOCK_SKEW_SECS: u64 = 30;
/// Nonce length in bytes (16 hex characters).
pub const NONCE_BYTES: usize = 8;

/// A failure from the loopback control client.
///
/// No variant contains a credential, a response body or a request header.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HttpClientError {
    /// The URL does not address a loopback literal.
    #[error("endpoint is not loopback: {0}")]
    NotLoopback(String),
    /// Only `http://` is accepted for the loopback control API.
    #[error("unsupported URL scheme: {0}")]
    UnsupportedScheme(String),
    /// The URL is syntactically invalid.
    #[error("invalid control URL: {0}")]
    InvalidUrl(String),
    /// The request path is missing, too long or contains unsafe characters.
    #[error("invalid request path")]
    InvalidPath,
    /// The request deadline elapsed.
    #[error("control request timed out")]
    Timeout,
    /// The TCP connection could not be established.
    #[error("control connect failed ({0:?})")]
    Connect(ErrorKind),
    /// An I/O error occurred during the exchange.
    #[error("control io failed ({0:?})")]
    Io(ErrorKind),
    /// The peer did not speak HTTP/1.x as expected.
    #[error("control protocol error")]
    Protocol,
    /// The response headers or body exceeded the configured limits.
    #[error("control response too large")]
    ResponseTooLarge,
    /// The server rejected the request as unauthenticated (401).
    #[error("control request is not authorized")]
    Unauthorized,
    /// The server rejected the request as out of scope (403).
    #[error("control request is forbidden")]
    Forbidden,
    /// The server returned a redirect; redirects are never followed.
    #[error("control response redirect is not followed")]
    RedirectBlocked,
    /// The server returned another non-success status.
    #[error("unexpected control status {0}")]
    Status(u16),
    /// The server response did not prove possession of the session key.
    #[error("control server proof missing")]
    ServerProofMissing,
    /// The server response proof did not match: not the engine we handed the key to.
    #[error("control server proof invalid")]
    ServerProofInvalid,
    /// The OS CSPRNG failed while creating a nonce.
    #[error("random number generation failed")]
    Random,
    /// The system clock is before the Unix epoch.
    #[error("system clock is invalid")]
    Clock,
}

/// Host part of a validated loopback endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoopbackHost {
    /// `127.0.0.1`
    V4,
    /// `::1`
    V6,
}

/// A validated loopback endpoint (`http://127.0.0.1:<port>` or `http://[::1]:<port>`).
///
/// Construction is the validation: holding a value of this type is the proof that the
/// target is loopback.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LoopbackEndpoint {
    host: LoopbackHost,
    port: u16,
}

impl LoopbackEndpoint {
    /// Loopback endpoint on `127.0.0.1:<port>`.
    pub fn new(port: u16) -> Result<Self, HttpClientError> {
        if port == 0 {
            return Err(HttpClientError::InvalidUrl("port 0".to_string()));
        }
        Ok(Self {
            host: LoopbackHost::V4,
            port,
        })
    }

    /// Parses and validates an absolute loopback HTTP URL.
    ///
    /// Accepted forms: `http://127.0.0.1:<port>[/path]`, `http://[::1]:<port>[/path]`.
    pub fn parse(url: &str) -> Result<Self, HttpClientError> {
        let rest = match url.strip_prefix("http://") {
            Some(rest) => rest,
            None => {
                if let Some(scheme) = url.split("://").next() {
                    return Err(HttpClientError::UnsupportedScheme(scheme.to_string()));
                }
                return Err(HttpClientError::InvalidUrl(url.to_string()));
            }
        };
        let (authority, path_part) = match rest.find(['/', '?', '#']) {
            Some(index) => (&rest[..index], Some(&rest[index..])),
            None => (rest, None),
        };
        if let Some(path_part) = path_part
            && (!path_part.starts_with('/') || path_part.contains('#'))
        {
            return Err(HttpClientError::InvalidUrl(url.to_string()));
        }
        if authority.is_empty() || authority.contains('@') {
            return Err(HttpClientError::InvalidUrl(url.to_string()));
        }

        let (host_str, port_str) = if let Some(stripped) = authority.strip_prefix('[') {
            let Some(close) = stripped.find(']') else {
                return Err(HttpClientError::InvalidUrl(url.to_string()));
            };
            let (host, remainder) = stripped.split_at(close);
            let Some(port) = remainder[1..].strip_prefix(':') else {
                return Err(HttpClientError::InvalidUrl(url.to_string()));
            };
            (host, port)
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (host, port),
                None => return Err(HttpClientError::InvalidUrl(url.to_string())),
            }
        };

        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HttpClientError::InvalidUrl(url.to_string()));
        }
        let port: u16 = port_str
            .parse()
            .map_err(|_| HttpClientError::InvalidUrl(url.to_string()))?;
        if port == 0 {
            return Err(HttpClientError::InvalidUrl(url.to_string()));
        }

        let host = match host_str {
            "127.0.0.1" => LoopbackHost::V4,
            "::1" => LoopbackHost::V6,
            other => return Err(HttpClientError::NotLoopback(other.to_string())),
        };
        Ok(Self { host, port })
    }

    /// TCP port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Canonical host literal (`127.0.0.1` or `::1`).
    pub fn host_str(&self) -> &'static str {
        match self.host {
            LoopbackHost::V4 => "127.0.0.1",
            LoopbackHost::V6 => "::1",
        }
    }

    /// `Host` header value (`127.0.0.1:<port>` or `[::1]:<port>`).
    pub fn authority(&self) -> String {
        match self.host {
            LoopbackHost::V4 => format!("127.0.0.1:{}", self.port),
            LoopbackHost::V6 => format!("[::1]:{}", self.port),
        }
    }

    /// Base URL without a path.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.authority())
    }

    /// Socket address used for the connection (no DNS involved).
    pub fn socket_addr(&self) -> SocketAddr {
        match self.host {
            LoopbackHost::V4 => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port),
            LoopbackHost::V6 => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), self.port),
        }
    }
}

impl fmt::Display for LoopbackEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.base_url())
    }
}

/// Strict timeouts for control requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    /// Deadline for establishing the TCP connection.
    pub connect: Duration,
    /// Deadline for one complete request/response exchange.
    pub total: Duration,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_millis(500),
            total: Duration::from_secs(2),
        }
    }
}

/// The credential presented to the engine control API.
pub enum Credential {
    /// Full session key: control API requests are HMAC-signed, never bearer-authenticated.
    Session(Arc<SessionKey>),
    /// Per-stream capability token: media endpoints only.
    Capability(CapabilityToken),
}

/// The status line and headers of an HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    /// Status code.
    pub status: u16,
    /// Declared `Content-Length`, when present.
    pub content_length: Option<usize>,
    /// Headers with lowercased names.
    pub headers: BTreeMap<String, String>,
}

/// A parsed HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Response headers, names lowercased.
    pub headers: BTreeMap<String, String>,
    /// Body bytes (empty for non-2xx responses; the client never returns an error body).
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Looks up one response header by (case-insensitive) name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Body interpreted as UTF-8 (JSON responses are ASCII in practice).
    pub fn body_utf8(&self) -> Result<&str, HttpClientError> {
        std::str::from_utf8(&self.body).map_err(|_| HttpClientError::Protocol)
    }
}

/// Loopback control-API client bound to one credential.
pub struct HttpClient {
    endpoint: LoopbackEndpoint,
    credential: Credential,
    timeouts: HttpTimeouts,
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "HttpClient {{ endpoint: {}, credential: <redacted>, timeouts: {:?} }}",
            self.endpoint, self.timeouts
        )
    }
}

impl HttpClient {
    /// Client authenticating with the full session key (control API).
    pub fn new_session(
        endpoint: LoopbackEndpoint,
        session_key: Arc<SessionKey>,
        timeouts: HttpTimeouts,
    ) -> Self {
        Self {
            endpoint,
            credential: Credential::Session(session_key),
            timeouts,
        }
    }

    /// Client presenting one capability token (media endpoints).
    pub fn new_capability(
        endpoint: LoopbackEndpoint,
        token: CapabilityToken,
        timeouts: HttpTimeouts,
    ) -> Self {
        Self {
            endpoint,
            credential: Credential::Capability(token),
            timeouts,
        }
    }

    /// The validated endpoint.
    pub fn endpoint(&self) -> &LoopbackEndpoint {
        &self.endpoint
    }

    /// Performs one `GET` request and, for session-authenticated calls, verifies the
    /// server's proof of key possession before returning any data.
    pub async fn get(&self, path: &str) -> Result<HttpResponse, HttpClientError> {
        validate_request_path(path)?;
        match timeout(self.timeouts.total, self.exchange("GET", path)).await {
            Ok(result) => result,
            Err(_) => Err(HttpClientError::Timeout),
        }
    }

    /// Performs one bodiless `POST` request (the engine's `POST /api/xiaomi/playback`).
    ///
    /// Same invariants as [`HttpClient::get`]: signed/hand-written headers, no redirects,
    /// bounded head/body, server-proof verification for session clients. There is no body
    /// and no `Content-Type`, so no renderer-supplied JSON can reach the engine through it.
    pub async fn post(&self, path: &str) -> Result<HttpResponse, HttpClientError> {
        validate_request_path(path)?;
        match timeout(self.timeouts.total, self.exchange("POST", path)).await {
            Ok(result) => result,
            Err(_) => Err(HttpClientError::Timeout),
        }
    }

    /// Opens one **streaming** media response (`/api/stream.mp4`, `/api/frame.mp4`).
    ///
    /// Additive to [`HttpClient::get`]: the body is not read here and has no 256 KiB
    /// limit; callers pull bounded chunks with
    /// [`crate::stream::MediaStream::read_chunk`] and drop the stream to cancel the
    /// engine consumer.
    ///
    /// # Deadlines (C16g repair 1)
    ///
    /// One **absolute** deadline — `now + HttpTimeouts::total` — bounds the whole open:
    /// the TCP connect, the request write, and the entire response-head read. The connect is
    /// additionally bounded by `HttpTimeouts::connect` (whichever is sooner). The head read
    /// applies that single deadline to *every* `read`, so a peer that accepts the connection and
    /// dribbles bytes forever still resolves as [`HttpClientError::Timeout`] at the ceiling
    /// instead of hanging.
    ///
    /// Before this, only the connect was bounded: `timeouts.total` was never applied on the
    /// streaming path, so a wedged engine (accept, never answer) left `open_stream` — and with it
    /// the `stream_open` IPC call that probed the codec — pending indefinitely. Only the body is
    /// left unbounded here, and the caller owns that (see
    /// [`crate::stream::MediaStream::set_read_timeout`]).
    ///
    /// The capability token (when the client presents one) is written only into the
    /// `Authorization` header by [`HttpClient::authorization`]; it never appears in the
    /// request line or in a returned error.
    pub async fn open_stream(
        &self,
        path: &str,
    ) -> Result<crate::stream::MediaStream, HttpClientError> {
        crate::stream::validate_media_path(path)?;
        let nonce =
            hashing::hex_encode(&random_bytes(NONCE_BYTES).map_err(|_| HttpClientError::Random)?);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs().to_string())
            .map_err(|_| HttpClientError::Clock)?;
        let authorization = self.authorization()?;
        let signed = self.signature_headers("GET", path, &timestamp, &nonce)?;
        let host = self.endpoint.authority();
        // One absolute deadline for the whole open. Computed before the connect so a slow connect
        // eats into the same budget rather than extending it.
        let deadline = tokio::time::Instant::now() + self.timeouts.total;

        let mut stream = match timeout(
            self.timeouts.connect.min(self.timeouts.total),
            TcpStream::connect(self.endpoint.socket_addr()),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return Err(HttpClientError::Connect(error.kind())),
            Err(_) => return Err(HttpClientError::Timeout),
        };
        // The request write is bounded too: a peer that stops reading can otherwise block on a
        // full socket buffer before the head read is ever reached.
        match tokio::time::timeout_at(
            deadline,
            crate::stream::write_stream_request(
                &mut stream,
                &host,
                path,
                authorization.as_str(),
                signed.as_str(),
            ),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => return Err(HttpClientError::Timeout),
        }
        let head = crate::stream::read_stream_head(&mut stream, deadline).await?;
        if matches!(self.credential, Credential::Session(_)) {
            verify_server_proof(&self.credential, &head.headers, head.status, &nonce)?;
        }
        Ok(crate::stream::MediaStream::new(
            stream,
            head.status,
            head.content_type,
            head.framing,
            head.leftover,
        ))
    }

    async fn exchange(&self, method: &str, path: &str) -> Result<HttpResponse, HttpClientError> {
        let nonce =
            hashing::hex_encode(&random_bytes(NONCE_BYTES).map_err(|_| HttpClientError::Random)?);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs().to_string())
            .map_err(|_| HttpClientError::Clock)?;
        let authorization = self.authorization()?;
        let signed = self.signature_headers(method, path, &timestamp, &nonce)?;
        let request = Zeroizing::new(format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}{signed}Accept: application/json\r\nConnection: close\r\n\r\n",
            host = self.endpoint.authority(),
            auth = authorization.as_str(),
            signed = signed.as_str(),
        ));

        let mut stream = match timeout(
            self.timeouts.connect.min(self.timeouts.total),
            TcpStream::connect(self.endpoint.socket_addr()),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return Err(HttpClientError::Connect(error.kind())),
            Err(_) => return Err(HttpClientError::Timeout),
        };

        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|error| HttpClientError::Io(error.kind()))?;
        stream
            .flush()
            .await
            .map_err(|error| HttpClientError::Io(error.kind()))?;

        let mut head = Zeroizing::new(Vec::with_capacity(1024));
        let mut chunk = [0u8; 1024];
        let head_end = loop {
            if head.len() > MAX_RESPONSE_HEAD_BYTES {
                return Err(HttpClientError::ResponseTooLarge);
            }
            if let Some(position) = find_subslice(&head, b"\r\n\r\n") {
                break position;
            }
            let read = stream
                .read(&mut chunk)
                .await
                .map_err(|error| HttpClientError::Io(error.kind()))?;
            if read == 0 {
                return Err(HttpClientError::Protocol);
            }
            head.extend_from_slice(&chunk[..read]);
        };

        let ResponseHead {
            status,
            content_length,
            headers,
        } = parse_response_head(&head[..head_end])?;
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
        if matches!(self.credential, Credential::Session(_)) {
            verify_server_proof(&self.credential, &headers, status, &nonce)?;
        }

        let mut body = Vec::new();
        let mut already_read = head[head_end + 4..].to_vec();
        if let Some(length) = content_length {
            if length > MAX_RESPONSE_BODY_BYTES {
                return Err(HttpClientError::ResponseTooLarge);
            }
            body.reserve(length);
            let take = length.min(already_read.len());
            body.extend_from_slice(&already_read[..take]);
            already_read.clear();
            while body.len() < length {
                let mut buffer = [0u8; 4096];
                let read = stream
                    .read(&mut buffer)
                    .await
                    .map_err(|error| HttpClientError::Io(error.kind()))?;
                if read == 0 {
                    return Err(HttpClientError::Protocol);
                }
                body.extend_from_slice(&buffer[..read]);
                if body.len() > length {
                    return Err(HttpClientError::Protocol);
                }
            }
        } else {
            body.extend_from_slice(&already_read);
            loop {
                if body.len() > MAX_RESPONSE_BODY_BYTES {
                    return Err(HttpClientError::ResponseTooLarge);
                }
                let mut buffer = [0u8; 4096];
                let read = stream
                    .read(&mut buffer)
                    .await
                    .map_err(|error| HttpClientError::Io(error.kind()))?;
                if read == 0 {
                    break;
                }
                body.extend_from_slice(&buffer[..read]);
            }
        }
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn authorization(&self) -> Result<Zeroizing<String>, HttpClientError> {
        match &self.credential {
            Credential::Session(_) => Ok(Zeroizing::new(String::new())),
            Credential::Capability(token) => {
                let token = token
                    .expose_token()
                    .map_err(|_| HttpClientError::Protocol)?;
                if token.is_empty()
                    || !token.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'=')
                    })
                {
                    return Err(HttpClientError::Protocol);
                }
                Ok(Zeroizing::new(format!("Authorization: Bearer {token}\r\n")))
            }
        }
    }

    fn signature_headers(
        &self,
        method: &str,
        path: &str,
        timestamp: &str,
        nonce: &str,
    ) -> Result<Zeroizing<String>, HttpClientError> {
        let Credential::Session(key) = &self.credential else {
            return Ok(Zeroizing::new(String::new()));
        };
        let host = self.endpoint.authority();
        let signature = mac::sign_hex(
            key,
            CONTROL_REQUEST_DOMAIN,
            &[
                method.as_bytes(),
                path.as_bytes(),
                timestamp.as_bytes(),
                nonce.as_bytes(),
                host.as_bytes(),
            ],
        );
        Ok(Zeroizing::new(format!(
            "X-CamDeck-Timestamp: {timestamp}\r\nX-CamDeck-Nonce: {nonce}\r\nX-CamDeck-Signature: {signature}\r\n"
        )))
    }
}

/// Verifies that the server proved possession of the session key for this request.
fn verify_server_proof(
    credential: &Credential,
    headers: &BTreeMap<String, String>,
    status: u16,
    nonce: &str,
) -> Result<(), HttpClientError> {
    let Credential::Session(key) = credential else {
        return Ok(());
    };
    let Some(proof) = headers.get(HEADER_SERVER_PROOF) else {
        return Err(HttpClientError::ServerProofMissing);
    };
    let status_text = status.to_string();
    if !mac::verify_hex(
        key,
        CONTROL_RESPONSE_DOMAIN,
        &[status_text.as_bytes(), nonce.as_bytes()],
        proof,
    ) {
        return Err(HttpClientError::ServerProofInvalid);
    }
    Ok(())
}

/// Validates an absolute request path (`/...`) against header-injection tricks.
pub fn validate_request_path(path: &str) -> Result<(), HttpClientError> {
    if path.is_empty() || path.len() > MAX_REQUEST_PATH_BYTES || !path.starts_with('/') {
        return Err(HttpClientError::InvalidPath);
    }
    let valid = path
        .bytes()
        .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b'#');
    if !valid {
        return Err(HttpClientError::InvalidPath);
    }
    Ok(())
}

/// Parses the status line and headers of an HTTP/1.x response head.
///
/// Parses the status line and headers of an HTTP/1.x response head.
///
/// Transfer encodings other than `identity` are rejected: the client only speaks
/// fixed-length or close-delimited responses, which keeps the parser small enough to
/// audit.
pub fn parse_response_head(head: &[u8]) -> Result<ResponseHead, HttpClientError> {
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
    let mut headers = BTreeMap::new();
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
            "transfer-encoding" if !value.eq_ignore_ascii_case("identity") => {
                return Err(HttpClientError::Protocol);
            }
            _ => {}
        }
        headers.entry(name).or_insert(value);
    }
    Ok(ResponseHead {
        status,
        content_length,
        headers,
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Constant-time comparison helper re-exported for the mock sidecar's header checks.
pub fn header_value_matches(presented: &str, expected: &str) -> bool {
    camdeck_security::secret::ct_eq_str(presented, expected)
}

/// Wipes a credential-derived buffer in place.
pub fn wipe(buffer: &mut String) {
    buffer.zeroize();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_accepts_loopback_literals_only() {
        assert_eq!(
            LoopbackEndpoint::parse("http://127.0.0.1:4711")
                .unwrap()
                .port(),
            4711
        );
        assert_eq!(
            LoopbackEndpoint::parse("http://127.0.0.1:4711/control/health")
                .unwrap()
                .authority(),
            "127.0.0.1:4711"
        );
        let v6 = LoopbackEndpoint::parse("http://[::1]:4711/x").expect("v6 loopback");
        assert_eq!(v6.authority(), "[::1]:4711");
        assert_eq!(v6.socket_addr().port(), 4711);

        for bad in [
            "http://10.0.0.1:4711",
            "http://192.168.1.10:4711/",
            "http://localhost:4711",
            "http://127.0.0.2:4711",
            "http://0.0.0.0:4711",
            "http://[::]:4711",
            "http://[::ffff:127.0.0.1]:4711",
            "https://127.0.0.1:4711",
            "ftp://127.0.0.1:4711",
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://user@127.0.0.1:4711",
            "http://127.0.0.1:4711#frag",
            "not a url",
            "",
        ] {
            assert!(
                LoopbackEndpoint::parse(bad).is_err(),
                "endpoint must be rejected: {bad}"
            );
        }
        assert!(matches!(
            LoopbackEndpoint::parse("https://127.0.0.1:1").unwrap_err(),
            HttpClientError::UnsupportedScheme(_)
        ));
        assert!(matches!(
            LoopbackEndpoint::parse("http://example.com:80").unwrap_err(),
            HttpClientError::NotLoopback(_)
        ));
    }

    #[test]
    fn request_path_rejects_injection() {
        assert!(validate_request_path("/control/health").is_ok());
        assert!(validate_request_path("/media/stream-1?op=read").is_ok());
        for bad in [
            "",
            "control/health",
            "/control/health\r\nX-Injected: 1",
            "/control health",
            "/\u{0}",
            "/control/health#frag",
        ] {
            assert!(
                validate_request_path(bad).is_err(),
                "path must be rejected: {bad:?}"
            );
        }
        assert!(
            validate_request_path(&format!("/{}", "a".repeat(MAX_REQUEST_PATH_BYTES))).is_err()
        );
    }

    #[test]
    fn response_head_parsing() {
        let head = parse_response_head(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: application/json",
        )
        .expect("head");
        assert_eq!(head.status, 200);
        assert_eq!(head.content_length, Some(5));
        assert_eq!(
            head.headers.get("content-type").map(String::as_str),
            Some("application/json")
        );

        let head = parse_response_head(b"HTTP/1.1 204 No Content").expect("head");
        assert_eq!(head.status, 204);
        assert_eq!(head.content_length, None);

        assert_eq!(
            parse_response_head(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked").unwrap_err(),
            HttpClientError::Protocol
        );
        assert_eq!(
            parse_response_head(b"HTTP/2 200 OK").unwrap_err(),
            HttpClientError::Protocol
        );
        assert_eq!(
            parse_response_head(b"HTTP/1.1 abc OK").unwrap_err(),
            HttpClientError::Protocol
        );
        assert_eq!(
            parse_response_head(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6")
                .unwrap_err(),
            HttpClientError::Protocol
        );
    }

    #[test]
    fn credential_bearer_and_debug_are_redacted() {
        let key = Arc::new(SessionKey::generate().expect("csprng"));
        let client = HttpClient::new_session(
            LoopbackEndpoint::new(4711).expect("endpoint"),
            key,
            HttpTimeouts::default(),
        );
        let debug = format!("{client:?}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains("Bearer"));
        assert_eq!(client.endpoint().port(), 4711);
        // Session credentials never produce an Authorization header.
        assert_eq!(client.authorization().expect("auth").as_str(), "");
        assert!(
            client
                .signature_headers("GET", "/control/health", "1700000000", "0011223344556677")
                .expect("headers")
                .contains("X-CamDeck-Signature:")
        );
    }

    #[test]
    fn server_proof_verification_requires_the_key() {
        let key = Arc::new(SessionKey::generate().expect("csprng"));
        let credential = Credential::Session(Arc::clone(&key));
        let nonce = "0011223344556677";
        let status = 200u16;
        let status_text = status.to_string();
        let proof = mac::sign_hex(
            &key,
            CONTROL_RESPONSE_DOMAIN,
            &[status_text.as_bytes(), nonce.as_bytes()],
        );
        let mut headers = BTreeMap::new();
        assert_eq!(
            verify_server_proof(&credential, &headers, status, nonce).unwrap_err(),
            HttpClientError::ServerProofMissing
        );
        headers.insert(HEADER_SERVER_PROOF.to_string(), proof);
        verify_server_proof(&credential, &headers, status, nonce).expect("valid proof");
        assert_eq!(
            verify_server_proof(&credential, &headers, 201, nonce).unwrap_err(),
            HttpClientError::ServerProofInvalid
        );
        assert_eq!(
            verify_server_proof(&credential, &headers, status, "ffffffffffffffff").unwrap_err(),
            HttpClientError::ServerProofInvalid
        );
    }

    #[test]
    fn timeouts_default_is_strict() {
        let timeouts = HttpTimeouts::default();
        assert!(timeouts.connect <= Duration::from_secs(1));
        assert!(timeouts.total <= Duration::from_secs(5));
    }
}
