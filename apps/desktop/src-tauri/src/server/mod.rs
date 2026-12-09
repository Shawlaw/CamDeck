//! In-process loopback HTTP server: serves the UI **and** the same-origin control API.
//!
//! Why this exists (ADR-0004 §3.8, measured in C03 §2.6): the engine's loopback
//! middleware rejects the bundled Tauri origins (`tauri://localhost`,
//! `http://tauri.localhost`) with `403 forbidden origin` / `forbidden cross-site
//! request`, and the middleware must not be weakened. The shipping UI is therefore
//! served from `http://127.0.0.1:<port>/` by this server, with assets coming from the
//! Tauri bundle (`AssetResolver`), not from disk.
//!
//! The C04 gate review found a second reason to keep the renderer off Tauri IPC: a page
//! at a loopback origin is `Origin::Remote` to Tauri, so every `invoke` needs a
//! capability that lists that origin in `remote.urls`. A random runtime port cannot be
//! pinned in a build-time capability, and widening it to "any loopback port" would be a
//! standing grant. Instead [`CONTROL_PATH`] provides the typed renderer→core channel on
//! the same origin the UI is served from; no Tauri command is exposed to the page at all
//! and the capability file stays empty. See docs/ui/design.md §Renderer→core channel.
//!
//! Security properties enforced here:
//! * bind `127.0.0.1` only, ephemeral port by default, random per launch;
//! * exact `Host` validation (no DNS rebinding), rejection of any foreign `Origin` or
//!   `Sec-Fetch-Site: cross-site` request (mirrors the engine's checks);
//! * assets: GET/HEAD only, strict path allowlist (`/`, `/index.html`, `/favicon.svg`,
//!   `/assets/*`), no traversal, no SPA catch-all (unknown asset = 404, not HTML);
//! * control API: POST only, `application/json`, bounded body (64 KiB), strict JSON
//!   envelope, one command allowlist, same-origin only, no CORS headers;
//! * strict CSP and hardening headers on every response; no `eval`, no remote content.
//!
//! The origin is allocated **before** the engine supervisor is started (C08) so the
//! engine's exact-origin CORS configuration can be generated from it. The port is stable
//! for the lifetime of one app process; it is not promised constant across launches.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::ipc::types::{IpcError, OriginAllocation};

/// Same-origin control endpoint used by the renderer instead of Tauri IPC.
pub const CONTROL_PATH: &str = "/api/ipc";

/// Same-origin QR image route prefix (C16).
///
/// The frozen CSP is `img-src 'self'` with no `data:` source, so the QR PNG must be served
/// by this loopback server. The route exists only while a login session is pending; once
/// the session is confirmed/expired the provider returns `None` and the route is `404`.
pub const QR_PATH_PREFIX: &str = "/api/qr/";

/// Builds the Content-Security-Policy for one launch from the frozen ADR list.
///
/// ADR-0004 §3.8.1 (merged 721fc84) freezes exactly:
/// `default-src 'self'`; `script-src 'self'`; `style-src 'self' 'unsafe-inline'`;
/// **`img-src 'self'`** (no `data:`); `font-src 'self'`; `worker-src 'self'`;
/// `object-src 'none'`; `base-uri 'none'`; `frame-src 'none'`; `form-action 'none'`;
/// `media-src 'self' blob: <exact app origin> <exact engine origin>`;
/// `connect-src 'self' <exact app origin> <exact engine origin>`.
///
/// Only `'self'`, `blob:` (media only) and the two exact runtime origins may appear.
/// There is no `http://127.0.0.1:*` wildcard, no Tauri IPC origin and no `data:` source.
/// `app_origin` is the bound origin (`http://127.0.0.1:<app_port>`); `engine_origin` is
/// already normalized by [`normalize_engine_origin`].
pub fn build_csp(app_origin: &str, engine_origin: Option<&str>) -> String {
    let engine = if let Some(origin) = engine_origin {
        format!(" {origin}")
    } else {
        String::new()
    };
    format!(
        "default-src 'self'; \
script-src 'self'; \
style-src 'self' 'unsafe-inline'; \
img-src 'self'; \
media-src 'self' blob: {app_origin}{engine}; \
connect-src 'self' {app_origin}{engine}; \
font-src 'self'; \
worker-src 'self'; \
object-src 'none'; \
base-uri 'none'; \
frame-src 'none'; \
form-action 'none'"
    )
}

/// Injects the `<meta>` CSP copy required by the frozen ADR into an HTML asset.
///
/// The CSP is still delivered as a response header (authoritative); the meta copy is a
/// second line of defence. The policy contains no `"` characters, so it is safe in a
/// double-quoted `content` attribute.
fn inject_meta_csp(html: &[u8], csp: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(html);
    let tag = format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">");
    if let Some(index) = text.find("<head>") {
        let insert_at = index + "<head>".len();
        let mut out = String::with_capacity(text.len() + tag.len());
        out.push_str(&text[..insert_at]);
        out.push_str(&tag);
        out.push_str(&text[insert_at..]);
        return out.into_bytes();
    }
    let mut out = String::with_capacity(text.len() + tag.len());
    out.push_str(&tag);
    out.push_str(&text);
    out.into_bytes()
}

/// Shared, mutable current-engine-origin holder.
///
/// The engine port changes when the supervisor restarts the engine (ADR-0004 §5.3), so the
/// CSP cannot be a value computed once at `serve`: every response is built from the origin
/// that is current at that moment. The engine monitor thread updates this holder; the
/// control and asset responses read it. It only ever holds a normalized exact loopback
/// origin (never a wildcard).
#[derive(Clone, Default)]
pub struct SharedEngineOrigin {
    inner: Arc<Mutex<Option<String>>>,
}

impl SharedEngineOrigin {
    /// Creates the holder with an optional initial origin (normalized).
    pub fn new(origin: Option<String>) -> Self {
        let inner = Arc::new(Mutex::new(None));
        let holder = Self { inner };
        holder.set(origin);
        holder
    }

    /// Replaces the current engine origin; an invalid value clears it (fail closed).
    pub fn set(&self, origin: Option<String>) {
        let normalized = origin.as_deref().and_then(normalize_engine_origin);
        *self.inner.lock().expect("engine origin lock") = normalized;
    }

    /// The current exact engine origin, if one is running.
    pub fn get(&self) -> Option<String> {
        self.inner.lock().expect("engine origin lock").clone()
    }
}

impl std::fmt::Debug for SharedEngineOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedEngineOrigin")
            .field("origin", &self.get())
            .finish()
    }
}

/// Normalizes a loopback engine origin (`http://127.0.0.1:<port>`) or rejects it.
///
/// C08 supplies this at supervisor start; C07's mock build uses the exact synthetic mock
/// origin. Anything that is not a bare loopback http origin (path, credentials, wildcard,
/// non-loopback host, port 0) is refused so it can never enter the CSP.
pub fn normalize_engine_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let port_part = trimmed.strip_prefix("http://127.0.0.1:")?;
    if port_part.is_empty() || !port_part.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port_part.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some(format!("http://127.0.0.1:{port}"))
}

/// Maximum accepted request line/header sizes.
const MAX_REQUEST_LINE: usize = 8 * 1024;
const MAX_HEADER_LINE: usize = 2 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Maximum accepted control-API body (a layout payload is well under 1 KiB).
pub const MAX_CONTROL_BODY: usize = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// One asset resolved from the Tauri bundle.
#[derive(Debug, Clone)]
pub struct ServedAsset {
    /// Raw bytes.
    pub bytes: Vec<u8>,
    /// MIME type as reported by Tauri's asset resolver (or the test fixture).
    pub mime: String,
}

/// Read-only asset source. The production implementation wraps Tauri's `AssetResolver`
/// so the loopback server can only ever serve the bundled app, never arbitrary files.
pub trait AssetSource: Send + Sync + 'static {
    /// Returns the asset for a bundle-relative path such as `index.html` or
    /// `assets/index-abc.js`.
    fn get(&self, path: &str) -> Option<ServedAsset>;
}

/// Typed renderer→core dispatcher.
///
/// Implementations validate the command arguments and return an already-serialized
/// `{ ok, data | error }` JSON envelope; the HTTP layer only moves bytes.
pub trait ControlHandler: Send + Sync + 'static {
    /// Handles one command. `payload` is the JSON object from the envelope.
    fn handle(&self, command: &str, payload: &Value) -> String;
}

/// Same-origin QR image source (C16).
///
/// Returns `None` when no login session with that id is pending, which the server maps to
/// a plain `404` (never a redirect to a remote host).
pub trait QrImageProvider: Send + Sync + 'static {
    /// PNG bytes for a pending QR session.
    fn qr_png(&self, session_id: &str) -> Option<Vec<u8>>;
}

/// Running UI server.
pub struct UiServer {
    origin: String,
    port: u16,
    allocation: OriginAllocation,
    engine_origin: SharedEngineOrigin,
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

/// A bound-but-not-yet-serving UI port.
///
/// The port must be known before the `AppState` is built (the origin is part of the state
/// and C08 configures engine CORS from it), and the control handler needs the state. The
/// two-phase bind/serve API breaks that cycle without a mutable origin.
pub struct BoundUiServer {
    listener: TcpListener,
    origin: String,
    port: u16,
    allocation: OriginAllocation,
}

impl BoundUiServer {
    /// Binds the loopback port.
    pub fn bind(preferred_port: Option<u16>) -> io::Result<Self> {
        let listener = match preferred_port {
            Some(port) if port != 0 => TcpListener::bind((Ipv4Addr::LOCALHOST, port))?,
            _ => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?,
        };
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let allocation = match preferred_port {
            Some(port) if port != 0 => OriginAllocation::FixedEnv,
            _ => OriginAllocation::Ephemeral,
        };
        Ok(Self {
            listener,
            origin: format!("http://127.0.0.1:{port}"),
            port,
            allocation,
        })
    }

    /// The origin the page will be served from.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Bound port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Allocation kind.
    pub fn allocation(&self) -> OriginAllocation {
        self.allocation
    }

    /// Starts the accept loop with the asset source and control handler.
    ///
    /// `engine_origin` must be the exact engine origin for this launch (C08 passes it;
    /// the mock build passes the synthetic mock origin); `None` means no engine is
    /// running yet and the policy only allows same-origin media/control.
    pub fn serve(
        self,
        source: Arc<dyn AssetSource>,
        control: Arc<dyn ControlHandler>,
        qr: Arc<dyn QrImageProvider>,
        engine_origin: SharedEngineOrigin,
    ) -> io::Result<UiServer> {
        let Self {
            listener,
            origin,
            port,
            allocation,
        } = self;
        let engine_origin_for_server = engine_origin.clone();
        let expected_host = format!("127.0.0.1:{port}");
        let expected_origin = origin.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&shutdown);
        let accept_thread = thread::Builder::new()
            .name("camdeck-ui-server".to_string())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _addr)) => {
                            // C16d: the accept loop needs a non-blocking listener (it polls a
                            // shutdown flag), and on Windows an accepted socket **inherits**
                            // the listener's non-blocking flag. A non-blocking socket makes
                            // `read` return `WouldBlock` whenever the client has not sent its
                            // request bytes yet — a routine race for the renderer's
                            // concurrent first-paint requests, which used to be answered with
                            // `400 Bad Request`. Restore blocking mode per connection before
                            // the stream is wrapped; the read/write timeouts still bound it.
                            let stream = match stream.set_nonblocking(false) {
                                Ok(()) => stream,
                                // A connection that cannot be switched back to blocking mode
                                // is refused rather than served with racy non-blocking I/O.
                                Err(_) => continue,
                            };
                            let source = Arc::clone(&source);
                            let control = Arc::clone(&control);
                            let qr = Arc::clone(&qr);
                            let host = expected_host.clone();
                            let origin = expected_origin.clone();
                            let engine_origin = engine_origin.clone();
                            let _ = thread::Builder::new()
                                .name("camdeck-ui-conn".to_string())
                                .spawn(move || {
                                    let _ = serve_connection(
                                        stream,
                                        source,
                                        control,
                                        qr,
                                        &host,
                                        &origin,
                                        &engine_origin,
                                    );
                                });
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => break,
                    }
                }
            })?;
        Ok(UiServer {
            origin,
            port,
            allocation,
            engine_origin: engine_origin_for_server,
            shutdown,
            accept_thread: Some(accept_thread),
        })
    }
}

impl UiServer {
    /// Binds and serves in one call (tests, harnesses).
    pub fn start(
        source: Arc<dyn AssetSource>,
        control: Arc<dyn ControlHandler>,
        qr: Arc<dyn QrImageProvider>,
        preferred_port: Option<u16>,
        engine_origin: SharedEngineOrigin,
    ) -> io::Result<Self> {
        BoundUiServer::bind(preferred_port)?.serve(source, control, qr, engine_origin)
    }

    /// The CSP that would be served right now (rebuilt from the current engine origin).
    pub fn csp(&self) -> String {
        build_csp(&self.origin, self.engine_origin.get().as_deref())
    }

    /// Full origin, e.g. `http://127.0.0.1:53412`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Bound loopback port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// How the port was allocated.
    pub fn allocation(&self) -> OriginAllocation {
        self.allocation
    }

    /// Stops the accept loop and closes the listening socket. Idempotent.
    pub fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for UiServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// --------------------------------------------------------------------------- requests

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

enum Rejection {
    BadRequest,
    ForbiddenHost,
    ForbiddenOrigin,
    ForbiddenCrossSite,
    MethodNotAllowed,
    UnsupportedMediaType,
    PayloadTooLarge,
    NotFound,
}

impl Rejection {
    fn status(&self) -> (u16, &'static str) {
        match self {
            Rejection::BadRequest => (400, "Bad Request"),
            Rejection::ForbiddenHost => (403, "Forbidden"),
            Rejection::ForbiddenOrigin => (403, "Forbidden"),
            Rejection::ForbiddenCrossSite => (403, "Forbidden"),
            Rejection::MethodNotAllowed => (405, "Method Not Allowed"),
            Rejection::UnsupportedMediaType => (415, "Unsupported Media Type"),
            Rejection::PayloadTooLarge => (413, "Payload Too Large"),
            Rejection::NotFound => (404, "Not Found"),
        }
    }

    fn body(&self) -> &'static str {
        match self {
            Rejection::BadRequest => "bad request",
            Rejection::ForbiddenHost => "forbidden host",
            Rejection::ForbiddenOrigin => "forbidden origin",
            Rejection::ForbiddenCrossSite => "forbidden cross-site request",
            Rejection::MethodNotAllowed => "method not allowed",
            Rejection::UnsupportedMediaType => "unsupported media type",
            Rejection::PayloadTooLarge => "payload too large",
            Rejection::NotFound => "not found",
        }
    }
}

fn serve_connection(
    mut stream: TcpStream,
    source: Arc<dyn AssetSource>,
    control: Arc<dyn ControlHandler>,
    qr: Arc<dyn QrImageProvider>,
    expected_host: &str,
    expected_origin: &str,
    engine_origin: &SharedEngineOrigin,
) -> io::Result<()> {
    // The CSP is rebuilt per request so an engine restart (new port) is reflected without
    // restarting the app. It always contains the exact app origin and at most one exact
    // engine origin; never a wildcard.
    let csp = build_csp(expected_origin, engine_origin.get().as_deref());
    let csp = csp.as_str();
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);

    let (request, rejection) = match parse_head(&mut reader) {
        Ok(request) => (request, None),
        Err(rejection) => (None, Some(rejection)),
    };
    let Some(request) = request else {
        let rejection = rejection.expect("rejection accompanies a missing request");
        return write_rejection(&mut stream, csp, &rejection, false);
    };

    // Host check first: DNS-rebinding protection. The page is only ever reachable as
    // 127.0.0.1:<port>.
    if request.header("host") != Some(expected_host) {
        return write_rejection(&mut stream, csp, &Rejection::ForbiddenHost, false);
    }
    // A browser sends Origin on POST. Whatever it sends must be our own origin; anything
    // else is refused rather than answered.
    if let Some(origin) = request.header("origin") {
        if origin != expected_origin {
            return write_rejection(&mut stream, csp, &Rejection::ForbiddenOrigin, false);
        }
    }
    if let Some(site) = request.header("sec-fetch-site") {
        if site.eq_ignore_ascii_case("cross-site") {
            return write_rejection(&mut stream, csp, &Rejection::ForbiddenCrossSite, false);
        }
    }

    let target_path = request.target.split(['?', '#']).next().unwrap_or_default();

    if target_path == CONTROL_PATH {
        return handle_control(&mut stream, &mut reader, &request, &control, csp);
    }

    // QR image: same-origin, GET/HEAD only, no-store, 404 once the session is not pending.
    if let Some(session_id) = qr_session_id(&request.target) {
        let head_only = request.method.eq_ignore_ascii_case("HEAD");
        if !request.method.eq_ignore_ascii_case("GET") && !head_only {
            return write_rejection(&mut stream, csp, &Rejection::MethodNotAllowed, false);
        }
        let Some(png) = qr.qr_png(&session_id) else {
            return write_rejection(&mut stream, csp, &Rejection::NotFound, head_only);
        };
        let mut extra = vec![
            ("Content-Type".to_string(), "image/png".to_string()),
            ("Cache-Control".to_string(), "no-store".to_string()),
        ];
        return write_response(&mut stream, csp, 200, "OK", &png, &mut extra, head_only);
    }

    // Static assets: GET/HEAD only.
    let head_only = request.method.eq_ignore_ascii_case("HEAD");
    if !request.method.eq_ignore_ascii_case("GET") && !head_only {
        return write_rejection(&mut stream, csp, &Rejection::MethodNotAllowed, false);
    }
    let Some((asset_path, expected_mime)) = map_path(&request.target) else {
        return write_rejection(&mut stream, csp, &Rejection::NotFound, head_only);
    };
    let Some(asset) = source.get(&asset_path) else {
        return write_rejection(&mut stream, csp, &Rejection::NotFound, head_only);
    };
    // The asset resolver has an SPA fallback that can return index.html for a missing
    // bundle file; serving HTML with a JS MIME would be confusing and hides build errors.
    if !mime_matches(&asset.mime, expected_mime) {
        return write_rejection(&mut stream, csp, &Rejection::NotFound, head_only);
    }
    // The frozen ADR requires the CSP as a response header *and* a <meta> copy in
    // the HTML document. Only index.html is HTML in the asset allowlist.
    let body = if asset_path == "index.html" {
        inject_meta_csp(&asset.bytes, csp)
    } else {
        asset.bytes.clone()
    };
    let mut extra = vec![
        ("Content-Type".to_string(), asset.mime.clone()),
        ("Cache-Control".to_string(), "no-store".to_string()),
    ];
    write_response(&mut stream, csp, 200, "OK", &body, &mut extra, head_only)
}

fn handle_control(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    request: &Request,
    control: &Arc<dyn ControlHandler>,
    csp: &str,
) -> io::Result<()> {
    if !request.method.eq_ignore_ascii_case("POST") {
        return write_rejection(stream, csp, &Rejection::MethodNotAllowed, false);
    }
    let content_type = request.header("content-type").unwrap_or_default();
    if !content_type
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        return write_control_error(
            stream,
            csp,
            &Rejection::UnsupportedMediaType,
            serde_json::to_string(&control_error_envelope(&Rejection::UnsupportedMediaType))
                .unwrap_or_default(),
        );
    }
    let Some(length) = request
        .header("content-length")
        .and_then(|value| value.parse::<usize>().ok())
    else {
        return write_control_error(
            stream,
            csp,
            &Rejection::BadRequest,
            serde_json::to_string(&control_error_envelope(&Rejection::BadRequest))
                .unwrap_or_default(),
        );
    };
    if length > MAX_CONTROL_BODY {
        return write_control_error(
            stream,
            csp,
            &Rejection::PayloadTooLarge,
            serde_json::to_string(&control_error_envelope(&Rejection::PayloadTooLarge))
                .unwrap_or_default(),
        );
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        // C16d: a body that arrives in pieces (or after the header in a second packet) is
        // not a malformed request; a transient socket condition is retried, not rejected.
        if read_exact_retrying(reader, &mut body).is_err() {
            return write_control_error(
                stream,
                csp,
                &Rejection::BadRequest,
                serde_json::to_string(&control_error_envelope(&Rejection::BadRequest))
                    .unwrap_or_default(),
            );
        }
    }
    let text = match String::from_utf8(body) {
        Ok(text) => text,
        Err(_) => {
            return write_control_error(
                stream,
                csp,
                &Rejection::BadRequest,
                serde_json::to_string(&control_error_envelope(&Rejection::BadRequest))
                    .unwrap_or_default(),
            )
        }
    };
    let envelope: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => {
            return write_control_error(
                stream,
                csp,
                &Rejection::BadRequest,
                serde_json::to_string(&control_error_envelope(&Rejection::BadRequest))
                    .unwrap_or_default(),
            )
        }
    };
    let (Some(command), Some(payload)) = (
        envelope.get("command").and_then(Value::as_str),
        envelope.get("payload"),
    ) else {
        let error = serde_json::json!({
            "ok": false,
            "error": IpcError::invalid("payload", "expected_command_envelope"),
        });
        return write_control_error(stream, csp, &Rejection::BadRequest, error.to_string());
    };
    let response = control.handle(command, payload);
    write_control_ok(stream, csp, response)
}

fn control_error_envelope(rejection: &Rejection) -> Value {
    let detail = match rejection {
        Rejection::PayloadTooLarge => IpcError::invalid("payload", "too_large"),
        Rejection::UnsupportedMediaType => IpcError::invalid("payload", "expected_json"),
        _ => IpcError::invalid("payload", "malformed_request"),
    };
    serde_json::json!({ "ok": false, "error": detail })
}

fn parse_head(reader: &mut BufReader<TcpStream>) -> Result<Option<Request>, Rejection> {
    let request_line = read_line(reader, MAX_REQUEST_LINE)?.ok_or(Rejection::BadRequest)?;
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(Rejection::BadRequest);
    };
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return Err(Rejection::BadRequest);
    }
    let headers = read_headers(reader)?;
    Ok(Some(Request {
        method: method.to_string(),
        target: target.to_string(),
        headers,
    }))
}

fn read_headers(reader: &mut BufReader<TcpStream>) -> Result<Vec<(String, String)>, Rejection> {
    let mut headers = Vec::new();
    let mut total = 0usize;
    loop {
        let line = read_line(reader, MAX_HEADER_LINE)?.ok_or(Rejection::BadRequest)?;
        total += line.len();
        if total > MAX_HEADER_BYTES {
            return Err(Rejection::BadRequest);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return Ok(headers);
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            return Err(Rejection::BadRequest);
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(Rejection::BadRequest);
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
}

/// Pause between two attempts of a transient socket condition (C16d).
const TRANSIENT_RETRY: Duration = Duration::from_millis(1);

/// Whether an I/O error is "no data yet" rather than a broken exchange.
///
/// Both kinds are retried: `WouldBlock` is what a non-blocking socket (or an elapsed
/// `SO_RCVTIMEO` on Windows, which surfaces as `WouldBlock`) returns, and `Interrupted` is a
/// delivered signal. Every retry loop is bounded by [`IO_TIMEOUT`], so the read timeout is
/// preserved; only the *interpretation* changes — never a rejection on the first race.
fn is_transient_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
    )
}

/// Reads one `\n`-terminated line, retrying transient I/O instead of rejecting it (C16d).
///
/// Returns `Ok(None)` on a clean EOF before any byte of the line, `Err(BadRequest)` for a
/// malformed/oversized/unterminated line and for a transient condition that outlives the
/// deadline. The accumulated bytes survive a retry, so a partially delivered request line
/// is never duplicated or dropped.
fn read_line(reader: &mut BufReader<TcpStream>, limit: usize) -> Result<Option<String>, Rejection> {
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut line: Vec<u8> = Vec::new();
    loop {
        match reader.fill_buf() {
            Ok([]) => {
                // EOF: a clean close between requests is `None`, a truncated line is 400.
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Err(Rejection::BadRequest)
                };
            }
            Ok(available) => {
                let end = available
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map(|index| index + 1)
                    .unwrap_or(available.len());
                line.extend_from_slice(&available[..end]);
                reader.consume(end);
                if line.len() > limit {
                    return Err(Rejection::BadRequest);
                }
                if line.last() == Some(&b'\n') {
                    return String::from_utf8(line)
                        .map(Some)
                        .map_err(|_| Rejection::BadRequest);
                }
            }
            Err(error) if is_transient_io(&error) => {
                if Instant::now() >= deadline {
                    return Err(Rejection::BadRequest);
                }
                thread::sleep(TRANSIENT_RETRY);
            }
            Err(_) => return Err(Rejection::BadRequest),
        }
    }
}

/// Reads exactly `body.len()` bytes, retrying transient I/O up to the deadline (C16d).
fn read_exact_retrying(reader: &mut BufReader<TcpStream>, body: &mut [u8]) -> io::Result<()> {
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut filled = 0usize;
    while filled < body.len() {
        match reader.read(&mut body[filled..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed mid-body",
                ));
            }
            Ok(read) => filled += read,
            Err(error) if is_transient_io(&error) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "control body read deadline elapsed",
                    ));
                }
                thread::sleep(TRANSIENT_RETRY);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Extracts the session id from a `/api/qr/<id>.png` target (query string ignored).
///
/// Strict by construction: one path segment, no percent-encoding, ASCII alphanumerics plus
/// `-`/`_`, bounded length. Anything else is not a QR route request.
fn qr_session_id(target: &str) -> Option<String> {
    let raw_path = target.split(['?', '#']).next().unwrap_or_default();
    let rest = raw_path.strip_prefix(QR_PATH_PREFIX)?;
    let id = rest.strip_suffix(".png")?;
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    Some(id.to_string())
}

/// Maps a request target to a bundle-relative path and the MIME type it must have.
fn map_path(target: &str) -> Option<(String, &'static str)> {
    if target.len() > 512 || !target.starts_with('/') || target.contains("://") {
        return None;
    }
    let raw_path = target.split(['?', '#']).next().unwrap_or_default();
    let decoded = percent_decode(raw_path)?;
    if decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }
    if decoded
        .split('/')
        .any(|segment| segment == ".." || segment == ".")
    {
        return None;
    }
    match decoded.as_str() {
        "/" | "/index.html" => Some(("index.html".to_string(), "text/html")),
        "/favicon.svg" => Some(("favicon.svg".to_string(), "image/svg")),
        path if path.starts_with("/assets/") => {
            let relative = path.trim_start_matches('/').to_string();
            let mime = match path.rsplit('.').next() {
                Some("js") => "text/javascript",
                Some("css") => "text/css",
                Some("svg") => "image/svg",
                Some("png") => "image/png",
                Some("json") => "application/json",
                Some("woff2") => "font/woff2",
                _ => return None,
            };
            Some((relative, mime))
        }
        _ => None,
    }
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn mime_matches(actual: &str, expected: &str) -> bool {
    actual.to_ascii_lowercase().starts_with(expected)
}

fn hardening_headers(csp: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Content-Security-Policy", csp.to_string()),
        ("X-Content-Type-Options", "nosniff".to_string()),
        ("Referrer-Policy", "no-referrer".to_string()),
        ("Cross-Origin-Opener-Policy", "same-origin".to_string()),
        ("Cross-Origin-Resource-Policy", "same-origin".to_string()),
        (
            "Permissions-Policy",
            "camera=(), microphone=(), geolocation=(), payment=()".to_string(),
        ),
        ("X-Frame-Options", "DENY".to_string()),
    ]
}

fn write_rejection(
    stream: &mut TcpStream,
    csp: &str,
    rejection: &Rejection,
    head_only: bool,
) -> io::Result<()> {
    let (status, reason) = rejection.status();
    let mut extra = vec![
        (
            "Content-Type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        ),
        ("Cache-Control".to_string(), "no-store".to_string()),
    ];
    write_response(
        stream,
        csp,
        status,
        reason,
        rejection.body().as_bytes(),
        &mut extra,
        head_only,
    )
}

fn write_control_error(
    stream: &mut TcpStream,
    csp: &str,
    rejection: &Rejection,
    body: String,
) -> io::Result<()> {
    let (status, reason) = rejection.status();
    let mut extra = vec![
        (
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        ),
        ("Cache-Control".to_string(), "no-store".to_string()),
    ];
    write_response(
        stream,
        csp,
        status,
        reason,
        body.as_bytes(),
        &mut extra,
        false,
    )
}

fn write_control_ok(stream: &mut TcpStream, csp: &str, body: String) -> io::Result<()> {
    let mut extra = vec![
        (
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        ),
        ("Cache-Control".to_string(), "no-store".to_string()),
    ];
    write_response(stream, csp, 200, "OK", body.as_bytes(), &mut extra, false)
}

fn write_response(
    stream: &mut TcpStream,
    csp: &str,
    status: u16,
    reason: &str,
    body: &[u8],
    extra: &mut [(String, String)],
    head_only: bool,
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (name, value) in hardening_headers(csp) {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    for (name, value) in extra.iter() {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if !head_only {
        stream.write_all(body)?;
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::net::TcpStream as ClientStream;
    use std::sync::Mutex;

    struct FixtureAssets(BTreeMap<&'static str, (&'static str, &'static [u8])>);

    impl FixtureAssets {
        fn new() -> Self {
            let mut map = BTreeMap::new();
            map.insert(
                "index.html",
                (
                    "text/html; charset=utf-8",
                    b"<!doctype html><html><head><title>CamDeck Fork</title></head><body><div id=\"app\"></div></body></html>" as &[u8],
                ),
            );
            map.insert(
                "favicon.svg",
                (
                    "image/svg+xml",
                    b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>" as &[u8],
                ),
            );
            map.insert(
                "assets/app-abc.js",
                (
                    "text/javascript; charset=utf-8",
                    b"console.log('ui')" as &[u8],
                ),
            );
            map.insert(
                "assets/app-abc.css",
                (
                    "text/css; charset=utf-8",
                    b"body{background:#0b0f14}" as &[u8],
                ),
            );
            map.insert("favicon.svg", ("image/svg+xml", b"<svg/>" as &[u8]));
            Self(map)
        }
    }

    impl AssetSource for FixtureAssets {
        fn get(&self, path: &str) -> Option<ServedAsset> {
            self.0.get(path).map(|(mime, bytes)| ServedAsset {
                bytes: bytes.to_vec(),
                mime: mime.to_string(),
            })
        }
    }

    #[derive(Default)]
    struct FixtureControl {
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl ControlHandler for FixtureControl {
        fn handle(&self, command: &str, payload: &Value) -> String {
            self.calls
                .lock()
                .expect("control calls")
                .push((command.to_string(), payload.clone()));
            if command == "unknown_command" {
                return serde_json::json!({
                    "ok": false,
                    "error": IpcError::invalid("command", "unknown"),
                })
                .to_string();
            }
            serde_json::json!({
                "ok": true,
                "data": {"echo": command, "payload": payload},
            })
            .to_string()
        }
    }

    /// Synthetic QR provider: one pending session id serves PNG bytes, everything else 404.
    #[derive(Default)]
    struct FixtureQr {
        pending: Mutex<Option<(String, Vec<u8>)>>,
    }

    impl FixtureQr {
        fn with_pending(id: &str) -> Self {
            let holder = Self::default();
            *holder.pending.lock().unwrap() = Some((
                id.to_string(),
                vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
            ));
            holder
        }
    }

    impl QrImageProvider for FixtureQr {
        fn qr_png(&self, session_id: &str) -> Option<Vec<u8>> {
            self.pending
                .lock()
                .unwrap()
                .as_ref()
                .filter(|(id, _)| id == session_id)
                .map(|(_, bytes)| bytes.clone())
        }
    }

    fn start() -> (UiServer, Arc<FixtureControl>) {
        let control = Arc::new(FixtureControl::default());
        let server = UiServer::start(
            Arc::new(FixtureAssets::new()),
            control.clone() as Arc<dyn ControlHandler>,
            Arc::new(FixtureQr::with_pending("pending-session-1")) as Arc<dyn QrImageProvider>,
            None,
            SharedEngineOrigin::new(Some("http://127.0.0.1:39201".to_string())),
        )
        .expect("start server");
        (server, control)
    }

    #[test]
    fn qr_route_serves_pending_png_and_404s_otherwise() {
        let (server, _) = start();
        let response = get(server.port(), "/api/qr/pending-session-1.png");
        assert_eq!(status(&response), 200);
        assert!(response.contains("Content-Type: image/png"));
        assert!(response.contains("Cache-Control: no-store"));
        assert!(response.contains("img-src 'self';"));
        assert!(!response.contains("data:"));
        assert!(body(&response).contains("PNG"), "PNG body");
        let head = response.split("\r\n\r\n").next().expect("head");
        assert!(!head
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"));

        // Unknown/expired session: plain 404, never a redirect or an HTML fallback.
        let response = get(server.port(), "/api/qr/expired-session.png");
        assert_eq!(status(&response), 404);
        assert!(!response.contains("text/html"));

        // Traversal / encoded / absolute targets are not the QR route.
        for target in [
            "/api/qr/../index.html",
            "/api/qr/pending-session-1.png/extra",
            "/api/qr/%2e%2e.png",
            "/api/qr/.png",
        ] {
            assert_eq!(status(&get(server.port(), target)), 404, "{target}");
        }

        // POST is refused.
        let response = raw_request(
            server.port(),
            &format!(
                "POST /api/qr/pending-session-1.png HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 0\r\n\r\n",
                server.port()
            ),
        );
        assert_eq!(status(&response), 405);
    }

    #[test]
    fn qr_route_requires_the_exact_loopback_host_and_same_origin() {
        let (server, _) = start();
        let response = raw_request(
            server.port(),
            "GET /api/qr/pending-session-1.png HTTP/1.1\r\nHost: evil.example\r\n\r\n",
        );
        assert_eq!(status(&response), 403);
        let response = raw_request(
            server.port(),
            &format!(
                "GET /api/qr/pending-session-1.png HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://evil.example\r\n\r\n",
                server.port()
            ),
        );
        assert_eq!(status(&response), 403);
    }

    #[test]
    fn csp_is_built_from_the_frozen_source_list() {
        let app = "http://127.0.0.1:53100";
        let with_engine = build_csp(app, Some("http://127.0.0.1:39201"));
        assert!(with_engine.contains("img-src 'self';"));
        assert!(!with_engine.contains("data:"));
        assert!(with_engine
            .contains("media-src 'self' blob: http://127.0.0.1:53100 http://127.0.0.1:39201;"));
        assert!(with_engine
            .contains("connect-src 'self' http://127.0.0.1:53100 http://127.0.0.1:39201;"));
        assert!(!with_engine.contains("127.0.0.1:*"));
        assert!(!with_engine.contains("ipc.localhost"));
        assert!(!with_engine.contains("http://127.0.0.1:39202"));

        let without_engine = build_csp(app, None);
        assert!(without_engine.contains("media-src 'self' blob: http://127.0.0.1:53100;"));
        assert!(without_engine.contains("connect-src 'self' http://127.0.0.1:53100;"));
        assert!(!without_engine.contains("data:"));
        assert!(!without_engine.contains("127.0.0.1:*"));
        assert!(!without_engine.contains("ipc.localhost"));
    }

    #[test]
    fn engine_origin_normalization_rejects_widening() {
        assert_eq!(
            normalize_engine_origin("http://127.0.0.1:39201"),
            Some("http://127.0.0.1:39201".to_string())
        );
        assert_eq!(
            normalize_engine_origin("http://127.0.0.1:39201/"),
            Some("http://127.0.0.1:39201".to_string())
        );
        for bad in [
            "http://127.0.0.1:*",
            "http://127.0.0.1:0",
            "http://localhost:39201",
            "https://127.0.0.1:39201",
            "http://127.0.0.1:39201/engine",
            "http://user:pass@127.0.0.1:39201",
            "http://0.0.0.0:39201",
        ] {
            assert_eq!(normalize_engine_origin(bad), None, "must reject {bad}");
        }
    }

    fn raw_request(port: u16, request: &str) -> String {
        let mut stream = ClientStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        stream.write_all(request.as_bytes()).expect("write");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        // Some responses carry binary bodies (the QR PNG route); keep the head readable.
        String::from_utf8_lossy(&raw).into_owned()
    }

    fn get(port: u16, path: &str) -> String {
        raw_request(
            port,
            &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        )
    }

    fn post_control(port: u16, origin: &str, body: &str) -> String {
        raw_request(
            port,
            &format!(
                "POST /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    fn status(response: &str) -> u16 {
        response
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("status code")
    }

    fn body(response: &str) -> &str {
        response.split("\r\n\r\n").nth(1).unwrap_or_default()
    }

    #[test]
    fn serves_index_with_csp_and_no_cors() {
        let (server, _) = start();
        let app = server.origin().to_string();
        let response = get(server.port(), "/");
        assert_eq!(status(&response), 200);
        assert!(response.contains("Content-Type: text/html"));
        assert!(response.contains("Content-Security-Policy: default-src 'self'"));
        assert!(response.contains("img-src 'self';"));
        assert!(!response.contains("data:"));
        assert!(response.contains(&format!(
            "media-src 'self' blob: {app} http://127.0.0.1:39201;"
        )));
        assert!(response.contains(&format!("connect-src 'self' {app} http://127.0.0.1:39201;")));
        assert!(!response.contains("127.0.0.1:*"));
        assert!(!response.contains("ipc.localhost"));
        // The frozen ADR requires a <meta> CSP copy as well as the response header.
        assert!(response.contains("http-equiv=\"Content-Security-Policy\""));
        assert!(response.contains("X-Content-Type-Options: nosniff"));
        assert!(response.contains("Cross-Origin-Opener-Policy: same-origin"));
        assert!(!response
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"));
        assert!(response.contains("<div id=\"app\">"));
    }

    #[test]
    fn serves_assets_with_their_mime_type() {
        let (server, _) = start();
        let response = get(server.port(), "/assets/app-abc.js");
        assert_eq!(status(&response), 200);
        assert!(response.contains("Content-Type: text/javascript"));
        let response = get(server.port(), "/assets/app-abc.css");
        assert_eq!(status(&response), 200);
        assert!(response.contains("Content-Type: text/css"));
    }

    #[test]
    fn rejects_foreign_host_for_dns_rebinding() {
        let (server, _) = start();
        let response = raw_request(
            server.port(),
            "GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n",
        );
        assert_eq!(status(&response), 403);
        assert!(response.contains("forbidden host"));
    }

    #[test]
    fn rejects_foreign_origin_and_cross_site_fetch() {
        let (server, _) = start();
        let response = raw_request(
            server.port(),
            &format!(
                "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://tauri.localhost\r\n\r\n",
                server.port()
            ),
        );
        assert_eq!(status(&response), 403);
        assert!(response.contains("forbidden origin"));

        let response = raw_request(
            server.port(),
            &format!(
                "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: cross-site\r\n\r\n",
                server.port()
            ),
        );
        assert_eq!(status(&response), 403);
        assert!(response.contains("forbidden cross-site request"));
    }

    #[test]
    fn accepts_same_origin_asset_requests() {
        let (server, _) = start();
        let response = raw_request(
            server.port(),
            &format!(
                "GET /assets/app-abc.js HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {}\r\nSec-Fetch-Site: same-origin\r\n\r\n",
                server.port(),
                server.origin()
            ),
        );
        assert_eq!(status(&response), 200);
    }

    #[test]
    fn rejects_traversal_and_absolute_targets() {
        let (server, _) = start();
        for target in [
            "/assets/../index.html",
            "/assets/%2e%2e/index.html",
            "/../index.html",
            "http://127.0.0.1/index.html",
            "/assets/..%5cindex.html",
        ] {
            let response = get(server.port(), target);
            assert_eq!(status(&response), 404, "target {target} must not be served");
        }
    }

    #[test]
    fn missing_asset_is_404_not_html_fallback() {
        let (server, _) = start();
        let response = get(server.port(), "/assets/missing-xyz.js");
        assert_eq!(status(&response), 404);
        assert!(!response.contains("text/html"));
    }

    #[test]
    fn only_get_and_head_are_allowed_for_assets() {
        let (server, _) = start();
        let response = raw_request(
            server.port(),
            &format!(
                "POST / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 0\r\n\r\n",
                server.port()
            ),
        );
        assert_eq!(status(&response), 405);
    }

    #[test]
    fn head_has_no_body_but_reports_length() {
        let (server, _) = start();
        let response = raw_request(
            server.port(),
            &format!(
                "HEAD / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                server.port()
            ),
        );
        assert_eq!(status(&response), 200);
        let head = response.split("\r\n\r\n").next().expect("head");
        assert!(head.contains("Content-Length:"));
        let body = response.split("\r\n\r\n").nth(1).unwrap_or("");
        assert!(body.is_empty(), "HEAD must not write a body");
    }

    #[test]
    fn control_requires_post_json_and_same_origin() {
        let (server, control) = start();
        let response = raw_request(
            server.port(),
            &format!(
                "GET /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                server.port()
            ),
        );
        assert_eq!(status(&response), 405);

        let response = raw_request(
            server.port(),
            &format!(
                "POST /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}",
                server.port()
            ),
        );
        assert_eq!(status(&response), 415);

        let response = raw_request(
            server.port(),
            &format!(
                "POST /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://evil.example\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}",
                server.port()
            ),
        );
        assert_eq!(status(&response), 403);
        assert!(control.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn control_dispatches_and_returns_the_typed_envelope() {
        let (server, control) = start();
        let body = serde_json::json!({
            "command": "layout_get",
            "payload": {}
        })
        .to_string();
        let response = post_control(server.port(), server.origin(), &body);
        assert_eq!(status(&response), 200);
        assert!(response.contains("Content-Type: application/json"));
        let parsed: Value = serde_json::from_str(body_of(&response)).expect("json");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["data"]["echo"], "layout_get");
        assert_eq!(control.calls.lock().unwrap().len(), 1);
    }

    fn body_of(response: &str) -> &str {
        body(response)
    }

    #[test]
    fn control_rejects_oversized_and_malformed_bodies() {
        let (server, _) = start();
        let oversized = "x".repeat(MAX_CONTROL_BODY + 1);
        let response = post_control(
            server.port(),
            server.origin(),
            &serde_json::json!({"command": "noop", "payload": oversized}).to_string(),
        );
        assert_eq!(status(&response), 413);

        let response = post_control(server.port(), server.origin(), "{not json");
        assert_eq!(status(&response), 400);
        assert!(response.contains("invalid_argument"));
    }

    #[test]
    fn control_returns_unknown_command_as_a_typed_error() {
        let (server, _) = start();
        let body = serde_json::json!({"command": "unknown_command", "payload": {}}).to_string();
        let response = post_control(server.port(), server.origin(), &body);
        assert_eq!(status(&response), 200);
        let parsed: Value = serde_json::from_str(body_of(&response)).expect("json");
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["error"]["code"], "invalid_argument");
    }

    #[test]
    fn shutdown_closes_the_listener() {
        let (mut server, _) = start();
        let port = server.port();
        server.shutdown();
        thread::sleep(Duration::from_millis(80));
        let connect = ClientStream::connect_timeout(
            &format!("127.0.0.1:{port}").parse().expect("addr"),
            Duration::from_millis(300),
        );
        assert!(connect.is_err(), "listener must be closed after shutdown");
    }

    // ------------------------------------------------------------------ C16d: first paint

    /// Sends one request on an already-connected socket and returns the raw response.
    ///
    /// Deliberately split from `connect` so a test can open all sockets first (a burst of
    /// concurrent accepts, exactly like a browser's first paint) and only then send.
    fn exchange(mut stream: ClientStream, request: &str) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        stream.write_all(request.as_bytes()).expect("write");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        String::from_utf8_lossy(&raw).into_owned()
    }

    fn get_request(port: u16, path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
    }

    /// C16d regression: a fresh server must answer **every** concurrent first-paint request.
    ///
    /// The live defect: `accept` returned sockets that inherited the listener's non-blocking
    /// flag, so a request whose bytes had not arrived yet was read as an error and rejected.
    /// The CSS request lost the race and the page rendered unstyled. Eight (and more)
    /// simultaneous connections on a fresh server must all get their exact body.
    #[test]
    fn every_concurrent_first_paint_request_is_answered_on_a_fresh_server() {
        // The four assets the shell requests at once, plus enough extra connections to
        // exceed any single-thread scheduling luck.
        let paths = [
            "/",
            "/assets/app-abc.css",
            "/assets/app-abc.js",
            "/favicon.svg",
            "/assets/app-abc.css",
            "/assets/app-abc.js",
            "/",
            "/favicon.svg",
            "/assets/app-abc.css",
            "/assets/app-abc.js",
            "/favicon.svg",
            "/",
        ];
        assert!(
            paths.len() >= 8,
            "the regression requires at least 8 connections"
        );

        // Fresh server per iteration: the defect only shows before any keep-alive/handshake
        // warm-up, and a spent server would hide a regression.
        for round in 0..3 {
            let (server, _) = start();
            let port = server.port();

            // Open every socket first: this is what makes the accept burst concurrent.
            let mut clients = Vec::with_capacity(paths.len());
            for _ in 0..paths.len() {
                clients.push(ClientStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect"));
            }

            let port_copy = port;
            let workers: Vec<_> = clients
                .into_iter()
                .zip(paths.iter())
                .map(|(client, path)| {
                    let request = get_request(port_copy, path);
                    let path = *path;
                    thread::spawn(move || (path, exchange(client, &request)))
                })
                .collect();

            for worker in workers {
                let (path, response) = worker.join().expect("worker");
                assert_eq!(
                    status(&response),
                    200,
                    "round {round} {path} must be 200, got: {}",
                    response.lines().next().unwrap_or("<empty>")
                );
                let expected = match path {
                    "/" => "<div id=\"app\">",
                    "/assets/app-abc.css" => "body{background:#0b0f14}",
                    "/assets/app-abc.js" => "console.log('ui')",
                    "/favicon.svg" => "<svg",
                    other => panic!("unexpected path {other}"),
                };
                assert!(
                    body(&response).contains(expected),
                    "round {round} {path} must carry its body, got {response:?}"
                );
                assert!(
                    response.contains("Content-Security-Policy: default-src 'self'"),
                    "round {round} {path} must carry the frozen CSP"
                );
            }
        }
    }

    /// C16d: `read_line` retries a transient socket condition instead of rejecting it.
    ///
    /// Deterministic mechanism check, independent of how the socket became non-blocking: it
    /// drives `serve_connection` over a **deliberately non-blocking** accepted socket. The
    /// client connects first and withholds its request bytes for 150 ms, so the server's
    /// first `read` finds nothing queued and returns `WouldBlock` — exactly the live race.
    /// Before the fix that was answered with `400 Bad Request`.
    #[test]
    fn serve_connection_retries_a_nonblocking_stream_until_the_request_arrives() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        // Connect first, write later: the accept below therefore returns with no bytes
        // queued, which is the condition that used to be misread as a malformed request.
        let mut client = ClientStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");

        let (accepted, _) = listener.accept().expect("accept");
        // Force exactly the condition the defect produced: a non-blocking accepted socket.
        accepted.set_nonblocking(true).expect("nonblocking");
        let origin = format!("http://127.0.0.1:{port}");
        let host = format!("127.0.0.1:{port}");
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            client
                .write_all(get_request(port, "/assets/app-abc.css").as_bytes())
                .expect("write");
            let mut raw = Vec::new();
            let _ = client.read_to_end(&mut raw);
            String::from_utf8_lossy(&raw).into_owned()
        });

        serve_connection(
            accepted,
            Arc::new(FixtureAssets::new()),
            Arc::new(FixtureControl::default()),
            Arc::new(FixtureQr::default()),
            &host,
            &origin,
            &SharedEngineOrigin::default(),
        )
        .expect("connection served");

        let response = writer.join().expect("client");
        assert_eq!(
            status(&response),
            200,
            "a non-blocking stream must be retried, not rejected: {response:?}"
        );
        assert!(body(&response).contains("body{background:#0b0f14}"));
    }

    /// C16d: a request split across two writes (header now, rest later) is not a rejection.
    ///
    /// Browsers and Windows send the request line/headers/body in separate segments; the old
    /// code only tolerated that on a blocking socket.
    #[test]
    fn a_request_delivered_in_two_segments_is_answered() {
        let (server, _) = start();
        let mut client =
            ClientStream::connect((Ipv4Addr::LOCALHOST, server.port())).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let port = server.port();
        let head = format!("GET /assets/app-abc.css HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
        client.write_all(head.as_bytes()).expect("head write");
        thread::sleep(Duration::from_millis(40));
        client.write_all(b"\r\n").expect("tail write");
        let mut raw = Vec::new();
        let _ = client.read_to_end(&mut raw);
        let response = String::from_utf8_lossy(&raw).into_owned();
        assert_eq!(status(&response), 200);
        assert!(body(&response).contains("body{background:#0b0f14}"));
    }

    /// C16d: a control POST whose body arrives after the headers is dispatched normally.
    #[test]
    fn a_control_body_delivered_late_is_dispatched() {
        let (server, control) = start();
        let port = server.port();
        let body = serde_json::json!({"command": "layout_get", "payload": {}}).to_string();
        let mut client = ClientStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let head = format!(
            "POST /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            server.origin(),
            body.len()
        );
        client.write_all(head.as_bytes()).expect("head write");
        thread::sleep(Duration::from_millis(40));
        client.write_all(body.as_bytes()).expect("body write");
        let mut raw = Vec::new();
        let _ = client.read_to_end(&mut raw);
        let response = String::from_utf8_lossy(&raw).into_owned();
        assert_eq!(status(&response), 200);
        let parsed: Value = serde_json::from_str(body_of(&response)).expect("json");
        assert_eq!(parsed["ok"], true);
        assert_eq!(control.calls.lock().unwrap().len(), 1);
    }
}
