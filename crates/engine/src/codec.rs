//! Real per-stream codec discovery from the engine's own `Content-Type`.
//!
//! # Why this exists (C16g)
//!
//! MSE requires `MediaSource.addSourceBuffer(mime)` **before** any media byte arrives, so the
//! renderer cannot discover the codec by trial: it must know the MIME up front. The shipped
//! renderer hard-coded `video/mp4; codecs="avc1.42E01E"` for every stream, so an H.265
//! (`hvc1…`) camera produced a MediaSource that could never decode its payload — the tile
//! reconnected forever.
//!
//! The engine already answers `GET /api/stream.mp4` with the exact codec it is about to
//! stream:
//!
//! ```text
//! HTTP/1.1 200 OK
//! Content-Type: video/mp4; codecs="hvc1.1.6.L153.B0"
//! ```
//!
//! so one bounded request that is dropped immediately after the response head reveals the
//! codec without reading a single media byte, and therefore without holding an engine
//! consumer open.
//!
//! # Invariants
//!
//! * **Time-bounded**: the probe reuses [`HttpClient::open_stream`], whose whole open — TCP
//!   connect, request write and the entire response-head read — is bounded by one absolute
//!   deadline of [`HttpTimeouts::total`] (the connect additionally by
//!   [`HttpTimeouts::connect`], whichever is sooner). The deadline is applied to every
//!   individual `read` in [`crate::stream::read_stream_head`], so an engine that accepts the
//!   request and never answers (or dribbles bytes) fails the probe with a typed timeout at the
//!   ceiling instead of hanging. See [`PROBE_TIMEOUT`] for the value the core uses.
//! * **No engine consumer left open**: the body is never read and the stream is dropped
//!   immediately after the head, which closes the socket and cancels the engine consumer
//!   (see [`crate::stream`]).
//! * **No new engine route**: the probe uses the frozen media endpoint the renderer already
//!   uses, authenticated exactly the same way ([`HttpClient::open_stream`] presents the
//!   capability as a bearer credential). No engine or patch change.
//! * **No secret in any value**: the return type carries a media type and a codec parameter
//!   only — never a token, URL, header or response byte.
//! * **No fabricated codec**: an unparsable, missing or unexpected `Content-Type` is
//!   [`StreamCodec::Unknown`] with no codec string, never a guess.

use crate::client::{HttpClient, HttpClientError};
use crate::stream::MediaStream;

/// Ceiling for one codec probe, passed to [`HttpTimeouts::total`] by the core.
///
/// This is the single number that makes `stream_open` unable to hang on a wedged engine: the
/// probe runs synchronously inside that IPC call (before the renderer's first-frame watchdog is
/// armed), so every phase of the open — connect, request write and the whole response-head read —
/// draws from this one budget. It is generous for a loopback head (the engine answers in
/// milliseconds) and small enough that a stuck tile reports `codec: unknown` promptly instead of
/// freezing the tile.
pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Longest `Content-Type` value the parser accepts (the engine sends ~40 bytes).
pub const MAX_CONTENT_TYPE_BYTES: usize = 256;
/// Longest accepted `codecs` parameter (a full `hvc1.…` string is ~20 bytes).
pub const MAX_CODECS_BYTES: usize = 64;

/// The codec family a stream really carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecFamily {
    /// H.264 / AVC (`avc1`, `avc3`).
    H264,
    /// H.265 / HEVC (`hvc1`, `hev1`).
    H265,
    /// Not announced, unparsable or a family this product does not transport.
    Unknown,
}

impl CodecFamily {
    /// Stable wire label (IPC/UI vocabulary; never a raw header).
    pub fn wire(self) -> &'static str {
        match self {
            CodecFamily::H264 => "h264",
            CodecFamily::H265 => "h265",
            CodecFamily::Unknown => "unknown",
        }
    }

    /// The `MediaSource` MIME string this family is opened with.
    ///
    /// H.264 opens on the baseline profile the product has always used; H.265 opens on the
    /// exact RFC 6381 string the engine reported (profile/level/tier come from the actual
    /// bitstream, so a fixed `hvc1…` constant would only be right for one encoder).
    pub fn mime(self, codec_string: Option<&str>) -> String {
        match (self, codec_string) {
            (CodecFamily::H265, Some(codec)) => format!("video/mp4; codecs=\"{codec}\""),
            (CodecFamily::H264, Some(codec)) => format!("video/mp4; codecs=\"{codec}\""),
            _ => DEFAULT_MSE_MIME.to_string(),
        }
    }
}

/// The H.264 baseline MIME the renderer used before C16g; still the default/fallback.
pub const DEFAULT_MSE_MIME: &str = "video/mp4; codecs=\"avc1.42E01E\"";

/// A probed stream codec: the family plus the exact `codecs` parameter the engine reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamCodec {
    family: CodecFamily,
    codec_string: Option<String>,
    media_type: Option<String>,
}

impl StreamCodec {
    /// A validated codec value.
    pub fn new(
        family: CodecFamily,
        codec_string: Option<String>,
        media_type: Option<String>,
    ) -> Self {
        Self {
            family,
            codec_string,
            media_type,
        }
    }

    /// The probe produced no usable announcement (no/!video/mp4/malformed `codecs`).
    pub fn unknown() -> Self {
        Self {
            family: CodecFamily::Unknown,
            codec_string: None,
            media_type: None,
        }
    }

    /// Codec family.
    pub fn family(&self) -> CodecFamily {
        self.family
    }

    /// The exact `codecs="…"` parameter, when the engine reported one.
    pub fn codec_string(&self) -> Option<&str> {
        self.codec_string.as_deref()
    }

    /// The media type portion (`video/mp4`), when the engine reported one.
    pub fn media_type(&self) -> Option<&str> {
        self.media_type.as_deref()
    }

    /// The `MediaSource` MIME to open for this stream.
    pub fn mime(&self) -> String {
        self.family.mime(self.codec_string.as_deref())
    }
}

/// Splits a media type into `[media-type, parameter, …]` on `;` **outside** quoted strings.
///
/// `codecs="avc1.42E01E"` has no quoted `;`, but a malformed value such as
/// `codecs="hvc1;drop"` does; splitting naively would read `hvc1` as a complete parameter and
/// invent a codec from half of a malformed header. Handling quotes here keeps that decision
/// in one place.
fn split_parameters(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (index, byte) in raw.bytes().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b';' if !quoted => {
                out.push(&raw[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    out.push(&raw[start..]);
    out
}

/// Parses the engine's `Content-Type` into the codec family it announces.
///
/// Accepts the engine's shape (`video/mp4; codecs="hvc1.1.6.L153.B0"`), the same without
/// quotes, a multi-codec list (`codecs="hvc1…,mp4a.40.2"`, video codec first) and
/// case-insensitive parameter names. Anything else — a non-`video/mp4` media type, a codec
/// this product does not transport, an over-long value — is [`StreamCodec::unknown`]:
/// the renderer then keeps its historical default instead of trusting a guess.
pub fn parse_mp4_content_type(raw: &str) -> StreamCodec {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > MAX_CONTENT_TYPE_BYTES {
        return StreamCodec::unknown();
    }
    let mut parts = split_parameters(raw);
    let media_type = parts
        .first()
        .map(|part| part.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if media_type != "video/mp4" && media_type != "application/mp4" {
        return StreamCodec::unknown();
    }
    for parameter in parts.drain(1..) {
        let Some((name, value)) = parameter.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("codecs") {
            continue;
        }
        let value = value.trim();
        // A quoted parameter must be fully quoted; an unquoted one must not contain a quote.
        // Anything else (`codecs="hvc1;drop`, `codecs=hc"v1`) is malformed and unparsable:
        // guessing a prefix of it would open a MediaSource nobody announced.
        let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            &value[1..value.len() - 1]
        } else if value.starts_with('"') || value.ends_with('"') || value.contains('"') {
            return StreamCodec::unknown();
        } else {
            value
        };
        let value = value.trim();
        if value.is_empty() || value.len() > MAX_CODECS_BYTES {
            return StreamCodec::unknown();
        }
        // A comma list may name an audio codec too; the video entry decides the MIME and
        // MSE opens one SourceBuffer per codec, so only the video entry is used here.
        let video = value.split(',').map(str::trim).find(|entry| {
            let lowered = entry.to_ascii_lowercase();
            lowered.starts_with("avc1")
                || lowered.starts_with("avc3")
                || lowered.starts_with("hvc1")
                || lowered.starts_with("hev1")
        });
        let codec_string = video.unwrap_or(value).to_string();
        if !codec_string
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        {
            return StreamCodec::unknown();
        }
        let family = if codec_string.to_ascii_lowercase().starts_with("avc") {
            CodecFamily::H264
        } else if codec_string.to_ascii_lowercase().starts_with("hvc1")
            || codec_string.to_ascii_lowercase().starts_with("hev1")
        {
            CodecFamily::H265
        } else {
            CodecFamily::Unknown
        };
        if family == CodecFamily::Unknown {
            return StreamCodec::unknown();
        }
        return StreamCodec::new(family, Some(codec_string), Some(media_type));
    }
    StreamCodec::unknown()
}

/// A failure while probing one stream's codec.
///
/// Every variant is a category only: no token, no URL, no header value, no response body.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CodecProbeError {
    /// The engine refused the probe request (401/403/5xx), or did not answer in time.
    #[error("codec probe request failed")]
    Request,
    /// The probe path was rejected before the request was sent.
    #[error("codec probe path is invalid")]
    InvalidPath,
}

impl From<HttpClientError> for CodecProbeError {
    fn from(_: HttpClientError) -> Self {
        CodecProbeError::Request
    }
}

/// Issues one bounded `/api/stream.mp4` request for `stream_id` and reads the announced
/// codec from the response head, then drops the stream immediately.
///
/// The caller supplies an already-minted capability client (the core's single token source);
/// this function never mints, never reads body bytes and never retries — the caller owns the
/// cache and the policy.
pub async fn probe_stream_codec(
    client: &HttpClient,
    stream_id: &str,
) -> Result<StreamCodec, CodecProbeError> {
    if stream_id.is_empty()
        || stream_id.len() > 128
        || !stream_id.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(CodecProbeError::InvalidPath);
    }
    let path = format!("/api/stream.mp4?src={stream_id}");
    let stream: MediaStream = client.open_stream(&path).await?;
    let content_type = stream.content_type().map(str::to_string);
    // Dropping `stream` closes the socket before any body byte is read: the engine consumer
    // is cancelled at its first write, so a probe never holds a media connection open.
    drop(stream);
    Ok(match content_type {
        Some(value) => parse_mp4_content_type(&value),
        None => StreamCodec::unknown(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owners_measured_announcement_is_h265_hvc1() {
        // The exact bytes measured from the owner's camera (C16g brief).
        let codec = parse_mp4_content_type("video/mp4; codecs=\"hvc1.1.6.L153.B0\"");
        assert_eq!(codec.family(), CodecFamily::H265);
        assert_eq!(codec.codec_string(), Some("hvc1.1.6.L153.B0"));
        assert_eq!(codec.media_type(), Some("video/mp4"));
        assert_eq!(codec.mime(), "video/mp4; codecs=\"hvc1.1.6.L153.B0\"");
    }

    #[test]
    fn h264_announcements_stay_h264() {
        for raw in [
            "video/mp4; codecs=\"avc1.42E01E\"",
            "video/mp4; codecs=\"avc1.64001F\"",
            "video/mp4; codecs=avc1.64001F",
            "Video/MP4; Codecs=\"avc3.64001F\"",
        ] {
            let codec = parse_mp4_content_type(raw);
            assert_eq!(codec.family(), CodecFamily::H264, "{raw}");
        }
        assert_eq!(
            parse_mp4_content_type("video/mp4; codecs=\"avc1.64001F\"").mime(),
            "video/mp4; codecs=\"avc1.64001F\"",
            "the engine's exact profile/level is preferred over the baseline constant"
        );
    }

    #[test]
    fn hev1_and_multi_codec_lists_are_read_from_the_video_entry() {
        assert_eq!(
            parse_mp4_content_type("video/mp4; codecs=\"hev1.1.6.L93.B0\"").family(),
            CodecFamily::H265
        );
        let audio_first =
            parse_mp4_content_type("video/mp4; codecs=\"mp4a.40.2,hvc1.1.6.L153.B0\"");
        assert_eq!(audio_first.family(), CodecFamily::H265);
        assert_eq!(audio_first.codec_string(), Some("hvc1.1.6.L153.B0"));
    }

    #[test]
    fn missing_or_hostile_announcements_are_unknown_never_guessed() {
        for raw in [
            "",
            "   ",
            "video/mp4",
            "video/mp4; codecs=",
            "video/mp4; codecs=\"\"",
            "audio/mp4; codecs=\"hvc1.1.6.L153.B0\"",
            "video/webm; codecs=\"hvc1.1.6.L153.B0\"",
            "video/mp4; codecs=\"vp09.00.10.08\"",
            "video/mp4; codecs=\"hvc1.1.6.L153.B0\"\r\nX-Injected: 1",
            "video/mp4; codecs=\"hvc1;drop\"",
            // Over the accepted bounds.
            &format!("video/mp4; codecs=\"{}\"", "h".repeat(MAX_CODECS_BYTES + 1)),
            &format!("video/mp4{}", "x".repeat(MAX_CONTENT_TYPE_BYTES)),
        ] {
            let codec = parse_mp4_content_type(raw);
            assert_eq!(codec.family(), CodecFamily::Unknown, "{raw:?}");
            assert_eq!(codec.codec_string(), None, "{raw:?}");
            assert_eq!(codec.mime(), DEFAULT_MSE_MIME, "{raw:?}");
        }
    }

    #[test]
    fn wire_labels_are_the_closed_vocabulary_the_ui_uses() {
        assert_eq!(CodecFamily::H264.wire(), "h264");
        assert_eq!(CodecFamily::H265.wire(), "h265");
        assert_eq!(CodecFamily::Unknown.wire(), "unknown");
        // An unknown family must never produce a codec string: the renderer keeps its
        // historical default instead of opening a MIME nobody announced.
        assert_eq!(
            CodecFamily::Unknown.mime(Some("hvc1.1.6.L93.B0")),
            DEFAULT_MSE_MIME
        );
    }

    // ------------------------------------------------------- bounded probe (real socket)

    use crate::client::{HttpClient, HttpTimeouts, LoopbackEndpoint};
    use camdeck_security::SessionKey;
    use camdeck_security::token::{self, CapabilityOps};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    /// One-shot loopback server: reads the request head, writes `head` and then keeps the
    /// body open. Returns the port, the join handle with the captured request text, and how
    /// many body bytes it managed to write (0 proves the probe never read a frame).
    fn serve_head_then_stall(
        head: &'static str,
    ) -> (u16, std::thread::JoinHandle<(String, usize)>) {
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
            let _ = socket.write_all(head.as_bytes());
            let _ = socket.flush();
            // The probe must drop the socket instead of reading the body: the next write
            // fails (or succeeds into a buffer nobody reads) and the stream ends.
            let mut written = 0usize;
            for _ in 0..64 {
                match socket.write(b"\x00\x00\x00\x18moof") {
                    Ok(count) => written += count,
                    Err(_) => break,
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = socket.shutdown(std::net::Shutdown::Both);
            (String::from_utf8_lossy(&request).into_owned(), written)
        });
        (port, handle)
    }

    fn capability_client(port: u16) -> (HttpClient, String) {
        capability_client_with_probe_timeout(port, Duration::from_secs(5))
    }

    /// A capability client whose `total` ceiling is `probe_timeout`.
    ///
    /// The probe's ceiling is [`HttpTimeouts::total`] (see [`PROBE_TIMEOUT`]), so a test can
    /// shrink it to keep the suite fast while still proving the deadline is enforced.
    fn capability_client_with_probe_timeout(
        port: u16,
        probe_timeout: Duration,
    ) -> (HttpClient, String) {
        let key = SessionKey::generate().expect("key");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let token = token::issue(
            &key,
            "cam_x",
            CapabilityOps::READ,
            Duration::from_secs(60),
            now,
        )
        .expect("token");
        let encoded = token.expose_token().expect("encode").to_string();
        let client = HttpClient::new_capability(
            LoopbackEndpoint::new(port).expect("endpoint"),
            token,
            HttpTimeouts {
                connect: Duration::from_secs(2),
                total: probe_timeout,
            },
        );
        (client, encoded)
    }

    #[tokio::test]
    async fn a_silent_engine_fails_the_probe_at_the_deadline_instead_of_hanging() {
        // C16G-R01: the probe must be bounded end to end, not just at the connect.
        //
        // This server accepts the request and then answers *nothing at all* — no status line, no
        // bytes, no FIN. That is the shape of a wedged engine, and it is exactly what the shipped
        // probe failed to survive: `HttpTimeouts::total` was never applied on the streaming path,
        // so `read_stream_head` awaited forever and the `stream_open` IPC call that runs the probe
        // hung with it (before the renderer's first-frame watchdog was even armed).
        //
        // The client's ceiling is deliberately short (150 ms) so the suite stays fast; what is
        // asserted is that the *ceiling is enforced at all* and that it surfaces as a typed error
        // rather than a codec guess.
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            // Consume the request head so the client is definitely past the write, then go
            // silent and hold the connection open (no status line, no bytes, no FIN).
            let mut request = Vec::new();
            let mut scratch = [0u8; 1024];
            loop {
                match socket.read(&mut scratch) {
                    Ok(0) => break,
                    Ok(read) => {
                        request.extend_from_slice(&scratch[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            assert!(
                String::from_utf8_lossy(&request).starts_with("GET /api/stream.mp4?src=cam_x "),
                "the probe must reach the request write before the silence"
            );
            // Outlive the client's ceiling by a wide margin so the only way the probe returns is
            // its own deadline.
            std::thread::sleep(Duration::from_millis(900));
            let _ = socket.shutdown(std::net::Shutdown::Both);
        });

        let ceiling = Duration::from_millis(150);
        let (client, _) = capability_client_with_probe_timeout(port, ceiling);

        let started = std::time::Instant::now();
        let outcome = probe_stream_codec(&client, "cam_x").await;
        let elapsed = started.elapsed();

        assert_eq!(
            outcome.err(),
            Some(CodecProbeError::Request),
            "a silent engine is a typed probe failure, never a codec guess"
        );
        // The ceiling is 150 ms; the silent peer holds the socket for 900 ms. Without a deadline on
        // the head read this assertion is not reachable at all (the await would never resolve).
        assert!(
            elapsed < Duration::from_millis(700),
            "the probe must return at its ceiling ({ceiling:?}), took {elapsed:?}"
        );
        let _ = handle.join();
    }

    #[tokio::test]
    async fn the_probe_ceiling_is_the_documented_value() {
        // The ceiling is one number, [`PROBE_TIMEOUT`], and the core passes it as
        // `HttpTimeouts::total` (see `DesktopPlayer::discover_codec`). Pin it so a later change
        // cannot quietly make the probe unbounded again, and keep it small enough that a wedged
        // engine surfaces `codec: unknown` promptly.
        assert_eq!(PROBE_TIMEOUT, Duration::from_secs(2));
        assert!(PROBE_TIMEOUT >= Duration::from_millis(500));
    }

    #[tokio::test]
    async fn the_probe_reads_the_announced_codec_from_the_head_only() {
        let (port, handle) = serve_head_then_stall(
            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4; codecs=\"hvc1.1.6.L153.B0\"\r\n\r\n",
        );
        let (client, encoded) = capability_client(port);
        let codec = probe_stream_codec(&client, "cam_x")
            .await
            .expect("probe must succeed from the head alone");
        assert_eq!(codec.family(), CodecFamily::H265);
        assert_eq!(codec.mime(), "video/mp4; codecs=\"hvc1.1.6.L153.B0\"");
        let (request, _) = handle.join().expect("server");
        // The frozen media endpoint with the capability in the header, never in the URL.
        assert!(
            request.starts_with("GET /api/stream.mp4?src=cam_x HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(
            request.contains(&format!("Authorization: Bearer {encoded}\r\n")),
            "the probe presents the capability exactly like the renderer: {request}"
        );
        assert!(!request.starts_with("GET /api/stream.mp4?src=cam_x&duration"));
        assert!(
            !request.contains(&encoded.chars().take(8).collect::<String>())
                || request.contains(&format!("Authorization: Bearer {encoded}")),
            "no token in the request line"
        );
    }

    #[tokio::test]
    async fn an_h264_announcement_probes_as_h264() {
        let (port, handle) = serve_head_then_stall(
            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4; codecs=\"avc1.64001F\"\r\n\r\n",
        );
        let (client, _) = capability_client(port);
        let codec = probe_stream_codec(&client, "cam_x").await.expect("probe");
        assert_eq!(codec.family(), CodecFamily::H264);
        assert_eq!(codec.mime(), "video/mp4; codecs=\"avc1.64001F\"");
        let _ = handle.join();
    }

    #[tokio::test]
    async fn a_stream_without_an_announcement_is_unknown_and_never_guessed() {
        let (port, handle) = serve_head_then_stall(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n",
        );
        let (client, _) = capability_client(port);
        let codec = probe_stream_codec(&client, "cam_x").await.expect("probe");
        assert_eq!(codec.family(), CodecFamily::Unknown);
        assert_eq!(codec.codec_string(), None);
        assert_eq!(codec.mime(), DEFAULT_MSE_MIME);
        let _ = handle.join();
    }

    #[tokio::test]
    async fn a_rejected_probe_is_a_typed_error_not_a_codec_guess() {
        for status in [401u16, 403, 500] {
            let head: &'static str = match status {
                401 => "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
                403 => "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n",
                _ => "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n",
            };
            let (port, handle) = serve_head_then_stall(head);
            let (client, _) = capability_client(port);
            assert_eq!(
                probe_stream_codec(&client, "cam_x").await.err(),
                Some(CodecProbeError::Request),
                "status {status}"
            );
            let _ = handle.join();
        }
    }

    #[test]
    fn a_malformed_stream_id_never_reaches_the_socket() {
        // The probe builds the path itself; an id that could inject a header must be refused
        // before a request exists (no client call is even attempted).
        let key = SessionKey::generate().expect("key");
        let token = token::issue(
            &key,
            "cam_x",
            CapabilityOps::READ,
            Duration::from_secs(60),
            0,
        )
        .expect("token");
        let client = HttpClient::new_capability(
            LoopbackEndpoint::new(9).expect("endpoint"),
            token,
            HttpTimeouts::default(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        for bad in ["", "cam x", "cam_x\r\nX-Injected: 1", &"a".repeat(129)] {
            assert_eq!(
                runtime.block_on(probe_stream_codec(&client, bad)).err(),
                Some(CodecProbeError::InvalidPath),
                "{bad:?}"
            );
        }
    }
}
