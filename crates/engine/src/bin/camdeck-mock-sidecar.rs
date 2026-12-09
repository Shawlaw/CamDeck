//! `camdeck-mock-sidecar` — the contract test double for the inherited-pipe
//! handshake and the loopback control API.
//!
//! This binary is **not shipped** in the desktop app. It exists so the C05 lifecycle
//! tests can prove the real mechanism (pipe injection, loopback-only API, signed
//! control requests, capability-token scope, job-object tree cleanup) before C10 adapts
//! the Go engine. It is the executable reference implementation of:
//!
//! - `camdeck_security::pipe` — the supervisor → engine handshake;
//! - `camdeck_engine::client` — the signed control-request / server-proof protocol.
//!
//! # Contract implemented here
//!
//! 1. Read the `CAMDECK-PIPE/1` handshake from stdin (session key + engine YAML).
//! 2. Parse the `api.listen` address out of the YAML and bind exactly that loopback
//!    port. Any non-loopback value is rejected.
//! 3. Record observable state for the tests under the working directory:
//!    `mock-handshake.json` (one-way key digest, config digest, config shape),
//!    `mock-argv.json`, `mock-env.json`, `mock-requests.log` (method/path/status only,
//!    never headers or signatures) and, when asked, `grandchild.pid`.
//! 4. Serve the control API on loopback:
//!    - `GET /control/health`, `/control/session`: a signed request
//!      (`X-CamDeck-Timestamp/Nonce/Signature`, HMAC-SHA-256 with the session key) is
//!      required, and every response carries `X-CamDeck-Server-Proof`, so neither side
//!      ever puts the key on the wire;
//!    - `GET /media/<stream>?op=read|snapshot|ptz`: `Authorization: Bearer
//!      <capability-token>`, scope checked by `camdeck_security::token::verify`;
//!    - `GET /control/redirect`: a `302` to prove clients never follow redirects.
//! 5. Behaviour toggles are marker files in the working directory (no argv needed, so
//!    the supervisor's argument vector stays `[binary_path]`):
//!    - `spawn-grandchild` — spawn a grandchild that sleeps (proves tree cleanup);
//!    - `crash-now` — created by the test after a healthy start; the mock removes it
//!      and exits with code 70 (proves crash detection + restart);
//!    - `crash-always` — exit with code 70 immediately (proves the restart budget).
//!
//! The mock never writes the session key, the capability token or the engine config to
//! disk: only SHA-256 digests and non-secret request lines are recorded.

use camdeck_engine::client::{
    HEADER_NONCE, HEADER_SERVER_PROOF, HEADER_SIGNATURE, HEADER_TIMESTAMP, MAX_CLOCK_SKEW_SECS,
};
use camdeck_security::mac::{self, CONTROL_REQUEST_DOMAIN, CONTROL_RESPONSE_DOMAIN};
use camdeck_security::pipe::{self, PROTOCOL_LINE_PREFIX};
use camdeck_security::secret::ct_eq_str;
use camdeck_security::token::{self, CapabilityOp};
use camdeck_security::{SessionKey, hashing};
use serde_json::json;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Exit code used to simulate a hard engine crash.
const CRASH_EXIT_CODE: i32 = 70;
/// Exit code used when the handshake is invalid.
const HANDSHAKE_INVALID_EXIT_CODE: i32 = 4;
/// Exit code used when the delivered engine config is unusable.
const CONFIG_INVALID_EXIT_CODE: i32 = 5;
/// Maximum accepted request head size.
const MAX_REQUEST_HEAD: usize = 16 * 1024;

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let code = if argv.iter().any(|arg| arg == "--grandchild") {
        run_grandchild()
    } else {
        run_sidecar()
    };
    std::process::exit(code);
}

/// Grandchild mode: sleeps until killed (by the job object).
fn run_grandchild() -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(_) => return 1,
    };
    let _ = std::fs::write(
        cwd.join("grandchild.ready"),
        format!("{}", std::process::id()),
    );
    loop {
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn run_sidecar() -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(_) => return 1,
    };

    // 1. Inherited-pipe handshake (session key + in-memory engine config).
    let mut stdin = std::io::stdin().lock();
    let handshake = match pipe::read_handshake(&mut stdin) {
        Ok(handshake) => handshake,
        Err(error) => {
            let _ = std::fs::write(
                cwd.join("mock-handshake-error.txt"),
                format!("handshake rejected: {error}"),
            );
            return HANDSHAKE_INVALID_EXIT_CODE;
        }
    };

    // 2. Parse the loopback API listener from the delivered YAML.
    let config_text = String::from_utf8_lossy(handshake.engine_config()).to_string();
    let Some(port) = parse_api_port(&config_text) else {
        let _ = std::fs::write(
            cwd.join("mock-handshake-error.txt"),
            "engine config has no usable loopback api listen address",
        );
        return CONFIG_INVALID_EXIT_CODE;
    };
    if !config_text.contains("127.0.0.1") {
        let _ = std::fs::write(
            cwd.join("mock-handshake-error.txt"),
            "engine config is not loopback",
        );
        return CONFIG_INVALID_EXIT_CODE;
    }

    // 3. Record what the child could observe (no secrets, only digests).
    if let Err(error) = record_observations(&cwd, &handshake, &config_text, port) {
        let _ = std::fs::write(
            cwd.join("mock-handshake-error.txt"),
            format!("failed to record observations: {error}"),
        );
        return 1;
    }

    // 4. Optional grandchild for the process-tree cleanup test.
    if cwd.join("spawn-grandchild").exists()
        && let Err(error) = spawn_grandchild(&cwd)
    {
        let _ = std::fs::write(
            cwd.join("mock-handshake-error.txt"),
            format!("failed to spawn grandchild: {error}"),
        );
        return 1;
    }

    // 5. Crash toggles.
    if cwd.join("crash-always").exists() {
        return CRASH_EXIT_CODE;
    }
    // C17: emit engine-side output the way a real engine does, so the supervisor's bounded,
    // redacted capture can be proven end to end. The values are synthetic and must never
    // survive into the persisted record.
    println!(
        "camdeck-mock-sidecar: ready port={port} pid={}",
        std::process::id()
    );
    eprintln!(
        "camdeck-mock-sidecar: synthetic-warning source=rtsp://fixture-user:fixture-synthetic-rtsp-password@127.0.0.1:{port}/s1 passToken=fixture-synthetic-service-token-0123456789abcdef"
    );
    // A "chatty engine" marker: print past the supervisor's per-child forwarding budget so a
    // test can prove the output pipe is cut off instead of filling the disk.
    if cwd.join("chatty-output").exists() {
        for line in 0..2_500 {
            println!("camdeck-mock-sidecar: synthetic-chatty line={line}");
        }
    }
    // `crash-now` is created by the test *after* it observed a healthy engine, so the
    // crash is deterministic instead of racing the startup/health-check window. The
    // watcher removes the marker before exiting, so the restarted instance stays up.
    {
        let watcher_cwd = cwd.clone();
        std::thread::spawn(move || {
            loop {
                if watcher_cwd.join("crash-now").exists() {
                    let _ = std::fs::remove_file(watcher_cwd.join("crash-now"));
                    std::process::exit(CRASH_EXIT_CODE);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
    }

    // 6. Serve the loopback control API.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = std::fs::write(
                cwd.join("mock-handshake-error.txt"),
                format!("failed to start runtime: {error}"),
            );
            return 1;
        }
    };
    let (session_key, _engine_config) = handshake.into_parts();
    let session_key = Arc::new(session_key);
    runtime.block_on(serve(cwd, port, session_key))
}

/// Records the child-visible facts. Only digests and non-secret data are written.
fn record_observations(
    cwd: &Path,
    handshake: &pipe::Handshake,
    config_text: &str,
    port: u16,
) -> std::io::Result<()> {
    let key_sha256 = hashing::sha256_hex(handshake.session_key().expose_secret());
    let argv: Vec<String> = std::env::args().collect();
    let env: HashMap<String, String> = std::env::vars().collect();
    let observations = json!({
        "protocol_line_prefix": PROTOCOL_LINE_PREFIX,
        "session_key_sha256": key_sha256,
        "session_key_len": handshake.session_key().expose_secret().len(),
        "config_len": handshake.engine_config().len(),
        "config_sha256": handshake.config_digest_hex(),
        "config_has_loopback_listener": config_text.contains("127.0.0.1"),
        "config_has_wildcard_listener": config_text.contains("0.0.0.0"),
        "config_has_ice_server": config_text.to_ascii_lowercase().contains("stun:")
            || config_text.to_ascii_lowercase().contains("turn:"),
        "api_port": port,
        "pid": std::process::id(),
    });
    write_json(cwd.join("mock-handshake.json"), &observations)?;
    write_json(cwd.join("mock-argv.json"), &json!(argv))?;
    write_json(cwd.join("mock-env.json"), &json!(env))?;
    Ok(())
}

fn write_json(path: PathBuf, value: &serde_json::Value) -> std::io::Result<()> {
    let text = serde_json::to_vec_pretty(value).unwrap_or_default();
    std::fs::write(path, text)
}

fn spawn_grandchild(cwd: &Path) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let child = std::process::Command::new(exe)
        .arg("--grandchild")
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::fs::write(cwd.join("grandchild.pid"), format!("{}", child.id()))?;
    // Dropping the handle does not affect the grandchild; its lifetime is owned by the
    // job object of the supervisor (which is exactly what the test asserts).
    drop(child);
    Ok(())
}

/// Finds `api.listen` in the delivered YAML and returns its port.
fn parse_api_port(yaml: &str) -> Option<u16> {
    let mut in_api = false;
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            in_api = trimmed == "api:";
            continue;
        }
        if !in_api {
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("listen:") {
            let value = value.trim().trim_matches('"');
            let (host, port) = value.rsplit_once(':')?;
            if host != "127.0.0.1" && host != "[::1]" {
                return None;
            }
            return port.parse().ok();
        }
    }
    None
}

/// Minimal loopback HTTP/1.1 server used by the tests.
async fn serve(cwd: PathBuf, port: u16, session_key: Arc<SessionKey>) -> i32 {
    let listener = match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(listener) => listener,
        Err(error) => {
            let _ = std::fs::write(
                cwd.join("mock-handshake-error.txt"),
                format!("failed to bind loopback api port {port}: {error}"),
            );
            return CONFIG_INVALID_EXIT_CODE;
        }
    };
    let expected_host = format!("127.0.0.1:{port}");
    loop {
        let Ok((stream, _peer)) = listener.accept().await else {
            continue;
        };
        let key = Arc::clone(&session_key);
        let cwd = cwd.clone();
        let expected_host = expected_host.clone();
        tokio::spawn(async move {
            let _ = handle_connection(stream, &cwd, &expected_host, key).await;
        });
    }
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut head = Vec::with_capacity(1024);
    let mut buffer = [0u8; 1024];
    loop {
        if head.len() > MAX_REQUEST_HEAD {
            return None;
        }
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        head.extend_from_slice(&buffer[..read]);
    }
    let text = String::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers
                .entry(name.trim().to_ascii_lowercase())
                .or_insert_with(|| value.trim().to_string());
        }
    }
    Some(Request {
        method,
        path,
        headers,
    })
}

fn bearer(headers: &HashMap<String, String>) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Verifies the HMAC-signed control request and returns its nonce (for the response
/// proof). Any failure is a 401: the key itself is never expected on the wire.
fn verify_signed_request(
    request: &Request,
    expected_host: &str,
    session_key: &SessionKey,
) -> Result<String, ()> {
    let timestamp = request.headers.get(HEADER_TIMESTAMP).ok_or(())?;
    let nonce = request.headers.get(HEADER_NONCE).ok_or(())?;
    let signature = request.headers.get(HEADER_SIGNATURE).ok_or(())?;
    if nonce.len() != 16 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(());
    }
    let request_time: u64 = timestamp.parse().map_err(|_| ())?;
    let now = now_unix();
    if now.abs_diff(request_time) > MAX_CLOCK_SKEW_SECS {
        return Err(());
    }
    let valid = mac::verify_hex(
        session_key,
        CONTROL_REQUEST_DOMAIN,
        &[
            request.method.as_bytes(),
            request.path.as_bytes(),
            timestamp.as_bytes(),
            nonce.as_bytes(),
            expected_host.as_bytes(),
        ],
        signature,
    );
    if valid { Ok(nonce.clone()) } else { Err(()) }
}

/// Response headers, including the server proof when the request was signed.
fn proof_headers(session_key: &SessionKey, nonce: Option<&str>, status: u16) -> String {
    match nonce {
        Some(nonce) => {
            let status_text = status.to_string();
            let proof = mac::sign_hex(
                session_key,
                CONTROL_RESPONSE_DOMAIN,
                &[status_text.as_bytes(), nonce.as_bytes()],
            );
            format!("{HEADER_SERVER_PROOF}: {proof}\r\n")
        }
        None => String::new(),
    }
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
    extra_headers: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\n{extra_headers}Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await
}

async fn handle_connection(
    mut stream: TcpStream,
    cwd: &Path,
    expected_host: &str,
    session_key: Arc<SessionKey>,
) -> std::io::Result<()> {
    let Some(request) = read_request(&mut stream).await else {
        return write_response(
            &mut stream,
            400,
            "Bad Request",
            "{\"error\":\"bad_request\"}",
            "",
        )
        .await;
    };
    if request.method != "GET" {
        log_request(cwd, &request, 405);
        return write_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "{\"error\":\"method_not_allowed\"}",
            "",
        )
        .await;
    }

    // Strict Host and Origin checks: a browser page on another origin must not be able
    // to drive the engine control API (DNS-rebinding / CSRF defence in depth).
    if request.headers.get("host").map(String::as_str) != Some(expected_host) {
        log_request(cwd, &request, 403);
        return write_response(
            &mut stream,
            403,
            "Forbidden",
            "{\"error\":\"bad_host\"}",
            "",
        )
        .await;
    }
    let expected_origin = format!("http://{expected_host}");
    if let Some(origin) = request.headers.get("origin")
        && !ct_eq_str(origin, &expected_origin)
    {
        log_request(cwd, &request, 403);
        return write_response(
            &mut stream,
            403,
            "Forbidden",
            "{\"error\":\"bad_origin\"}",
            "",
        )
        .await;
    }

    let path_only = request.path.split('?').next().unwrap_or("/");
    let (status, reason, body, nonce) = route(&request, path_only, expected_host, &session_key);
    let extra_headers = proof_headers(&session_key, nonce.as_deref(), status);
    log_request(cwd, &request, status);
    write_response(&mut stream, status, reason, &body, &extra_headers).await
}

/// Returns `(status, reason, body, response-proof-nonce)`.
fn route(
    request: &Request,
    path: &str,
    expected_host: &str,
    session_key: &SessionKey,
) -> (u16, &'static str, String, Option<String>) {
    match path {
        "/control/health" | "/control/session" => {
            let nonce = match verify_signed_request(request, expected_host, session_key) {
                Ok(nonce) => nonce,
                Err(()) => {
                    return (
                        401,
                        "Unauthorized",
                        "{\"error\":\"unauthorized\"}".to_string(),
                        None,
                    );
                }
            };
            let body = if path == "/control/health" {
                "{\"status\":\"ok\"}".to_string()
            } else {
                json!({ "pid": std::process::id(), "marker": "mock-sidecar" }).to_string()
            };
            (200, "OK", body, Some(nonce))
        }
        "/control/redirect" => {
            let nonce = verify_signed_request(request, expected_host, session_key).ok();
            (
                302,
                "Found",
                "{\"error\":\"redirect_not_followed\"}".to_string(),
                nonce,
            )
        }
        other if other.starts_with("/media/") => {
            let (status, reason, body) = media_response(request, other, session_key);
            (status, reason, body, None)
        }
        _ => (
            404,
            "Not Found",
            "{\"error\":\"not_found\"}".to_string(),
            None,
        ),
    }
}

fn media_response(
    request: &Request,
    path: &str,
    session_key: &SessionKey,
) -> (u16, &'static str, String) {
    let stream = path.trim_start_matches("/media/");
    if stream.is_empty() {
        return (
            400,
            "Bad Request",
            "{\"error\":\"missing_stream\"}".to_string(),
        );
    }
    let op = request
        .path
        .split_once("?op=")
        .map(|(_, value)| value)
        .unwrap_or("read");
    let required = match op {
        "read" => CapabilityOp::Read,
        "snapshot" => CapabilityOp::Snapshot,
        "ptz" => CapabilityOp::Ptz,
        _ => {
            return (400, "Bad Request", "{\"error\":\"unknown_op\"}".to_string());
        }
    };
    let Some(presented) = bearer(&request.headers) else {
        return (
            401,
            "Unauthorized",
            "{\"error\":\"unauthorized\"}".to_string(),
        );
    };
    let now = now_unix();
    match token::verify(session_key, presented, stream, required, now) {
        Ok(verified) => (
            200,
            "OK",
            json!({ "stream": verified.stream, "op": op }).to_string(),
        ),
        Err(token::TokenError::ScopeMismatch) => (
            403,
            "Forbidden",
            "{\"error\":\"scope_violation\"}".to_string(),
        ),
        Err(_) => (
            401,
            "Unauthorized",
            "{\"error\":\"unauthorized\"}".to_string(),
        ),
    }
}

/// Appends one non-secret request line (no headers, no signatures, no tokens).
fn log_request(cwd: &Path, request: &Request, status: u16) {
    let line = format!("{} {} -> {status}\n", request.method, request.path);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(cwd.join("mock-requests.log"))
    {
        let _ = file.write_all(line.as_bytes());
    }
}
