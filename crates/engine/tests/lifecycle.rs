//! Real-process lifecycle tests for the engine supervisor.
//!
//! Every test in this file spawns the actual `camdeck-mock-sidecar` binary (built from
//! this crate) as a child process, drives it through the real inherited-pipe handshake
//! and the real loopback HTTP control API, and checks real OS process state. Nothing is
//! simulated: the Windows Job Object kills real grandchildren and the tests assert that
//! their PIDs are gone.
//!
//! Run with: `cargo test -p camdeck-engine --test lifecycle -- --nocapture`
//!
//! Windows-only: process-tree containment and the full supervision path are implemented
//! for Windows in C05; on other platforms `start()` fails closed with `Unsupported`.

#![cfg(windows)]

use camdeck_engine::client::{
    HttpClient, HttpClientError, HttpTimeouts, LoopbackEndpoint, MAX_REQUEST_PATH_BYTES,
};
use camdeck_engine::config::{EngineConfig, LOOPBACK_HOST, validate_yaml};
use camdeck_engine::supervisor::{
    EngineStatus, EngineSupervisor, LocalEngineSupervisor, RestartPolicy, SupervisorConfig,
    SupervisorError,
};
use camdeck_security::SessionKey;
use camdeck_security::hashing;
use camdeck_security::mac::{self, CONTROL_REQUEST_DOMAIN, CONTROL_RESPONSE_DOMAIN};
use camdeck_security::secret::random_bytes;
use camdeck_security::token::{self, CapabilityOps};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Absolute path of the mock sidecar built for this test run.
fn mock_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_camdeck-mock-sidecar"))
}

/// Per-test sandbox: temp root, engine working directory, session key.
struct Harness {
    tmp: TempDir,
    workdir: PathBuf,
    key: Arc<SessionKey>,
}

impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let workdir = tmp.path().join("engine");
        std::fs::create_dir_all(&workdir).expect("create workdir");
        Self {
            tmp,
            workdir,
            key: Arc::new(SessionKey::generate().expect("csprng")),
        }
    }

    fn config(&self) -> SupervisorConfig {
        SupervisorConfig::new(mock_binary(), Arc::clone(&self.key))
            .expect("absolute mock path")
            .with_working_dir(self.workdir.clone())
            .expect("absolute workdir")
            .with_restart_policy(RestartPolicy {
                max_restarts: 2,
                base_delay: Duration::from_millis(50),
                max_delay: Duration::from_millis(150),
            })
            .with_startup_timeout(Duration::from_secs(5))
    }

    fn touch_marker(&self, name: &str) {
        std::fs::write(self.workdir.join(name), b"").expect("write marker");
    }

    fn read_json(&self, name: &str) -> Option<serde_json::Value> {
        let text = std::fs::read(self.workdir.join(name)).ok()?;
        serde_json::from_slice(&text).ok()
    }

    fn read_pid(&self, name: &str) -> Option<u32> {
        std::fs::read_to_string(self.workdir.join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

async fn wait_until<F>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_dead(pid: u32, timeout: Duration) -> bool {
    wait_until(timeout, || !camdeck_engine::process_alive(pid)).await
}

async fn wait_for_running_pid(
    supervisor: &LocalEngineSupervisor,
    previous: Option<u32>,
    timeout: Duration,
) -> Option<u32> {
    let mut found = None;
    wait_until(timeout, || {
        if let EngineStatus::Running { pid, .. } = supervisor.status()
            && previous != Some(pid)
        {
            found = Some(pid);
            return true;
        }
        false
    })
    .await;
    found
}

async fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    wait_until(timeout, || path.exists()).await
}

/// Sends a raw HTTP/1.1 request and returns `(status_line, body)`.
async fn raw_request(endpoint: &LoopbackEndpoint, request: &str) -> (String, String) {
    let mut stream = TcpStream::connect(endpoint.socket_addr())
        .await
        .expect("connect to mock sidecar");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    let text = String::from_utf8_lossy(&response).to_string();
    let status_line = text.lines().next().unwrap_or_default().to_string();
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status_line, body)
}

/// Builds the three signed-request headers for a control-API GET.
fn signed_headers(
    key: &SessionKey,
    host: &str,
    method: &str,
    path: &str,
    timestamp: u64,
) -> String {
    let timestamp = timestamp.to_string();
    let nonce = hashing::hex_encode(&random_bytes(8).expect("csprng"));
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
    format!(
        "X-CamDeck-Timestamp: {timestamp}\r\nX-CamDeck-Nonce: {nonce}\r\nX-CamDeck-Signature: {signature}\r\n"
    )
}

fn control_request(host: &str, path: &str, headers: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{headers}Connection: close\r\n\r\n")
}

fn status_code(status_line: &str) -> u16 {
    status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0)
}

fn secret_needles(key: &SessionKey) -> Vec<Vec<u8>> {
    let raw = key.expose_secret().to_vec();
    let base64 = key.to_base64().expose_secret().to_vec();
    let hex = hashing::hex_encode(&raw).into_bytes();
    let hex_upper = String::from_utf8(hex.clone())
        .unwrap()
        .to_uppercase()
        .into_bytes();
    vec![raw, base64, hex, hex_upper]
}

fn file_contains_any(path: &Path, needles: &[Vec<u8>]) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    needles.iter().any(|needle| {
        !needle.is_empty() && bytes.windows(needle.len()).any(|w| w == needle.as_slice())
    })
}

fn walk_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Normal lifecycle: start -> health -> authenticated control request -> stop.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_health_authenticated_request_stop() {
    let harness = Harness::new();
    let mut supervisor = LocalEngineSupervisor::new(harness.config());

    assert_eq!(
        supervisor.session_client().unwrap_err(),
        SupervisorError::NotRunning
    );

    let endpoint = supervisor.start().await.expect("engine start");
    let pid = match supervisor.status() {
        EngineStatus::Running { pid, port, .. } => {
            assert_eq!(port, endpoint.port());
            pid
        }
        other => panic!("expected Running, got {other:?}"),
    };
    assert!(camdeck_engine::process_alive(pid));

    // Signed health + session endpoints (the session key is never sent as a bearer).
    let client = supervisor.session_client().expect("session client");
    let health = client.get("/control/health").await.expect("health");
    assert_eq!(health.status, 200);
    assert_eq!(health.body_utf8().expect("utf8"), "{\"status\":\"ok\"}");
    assert!(
        health.header("x-camdeck-server-proof").is_some(),
        "server must prove key possession"
    );
    let session = client.get("/control/session").await.expect("session");
    assert_eq!(session.status, 200);
    assert!(session.body_utf8().expect("utf8").contains("\"pid\""));

    // The child's argv is exactly the binary path: no secret, no shell, no flags.
    let argv = harness.read_json("mock-argv.json").expect("argv dump");
    let argv = argv.as_array().expect("argv array");
    assert_eq!(
        argv.len(),
        1,
        "supervisor must pass no child arguments: {argv:?}"
    );
    assert_eq!(
        argv[0].as_str().expect("argv[0]"),
        mock_binary().to_string_lossy()
    );

    // Graceful stop.
    supervisor.stop().await.expect("stop");
    assert_eq!(supervisor.status(), EngineStatus::Stopped);
    assert!(
        wait_for_dead(pid, Duration::from_secs(5)).await,
        "child survived stop"
    );
    println!(
        "EVIDENCE lifecycle: pid {pid} started, signed health OK, server proof verified, stopped and reaped"
    );
}

// ---------------------------------------------------------------------------
// 2. Unsigned/wrongly-signed/stale/replayed-out-of-window requests are rejected.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthorized_control_requests_are_rejected() {
    let harness = Harness::new();
    let mut supervisor = LocalEngineSupervisor::new(harness.config());
    let endpoint = supervisor.start().await.expect("engine start");
    let host = endpoint.authority();
    let now = token::now_unix().expect("clock");

    // Wrong session key: the signature cannot verify.
    let wrong_key = SessionKey::generate().expect("csprng");
    let (status, _) = raw_request(
        &endpoint,
        &control_request(
            &host,
            "/control/health",
            &signed_headers(&wrong_key, &host, "GET", "/control/health", now),
        ),
    )
    .await;
    assert_eq!(status_code(&status), 401, "wrong key: {status}");

    // No signature headers at all.
    let (status, _) = raw_request(&endpoint, &control_request(&host, "/control/health", "")).await;
    assert_eq!(status_code(&status), 401, "unsigned: {status}");

    // Tampered signature (flip one hex character).
    let mut headers = signed_headers(&harness.key, &host, "GET", "/control/health", now);
    let signature_start = headers.find("X-CamDeck-Signature: ").expect("signature") + 22;
    let last = headers[signature_start..]
        .find("\r\n")
        .map(|index| signature_start + index - 1)
        .expect("signature end");
    let byte = headers.as_bytes()[last];
    headers.replace_range(last..last + 1, if byte == b'a' { "b" } else { "a" });
    let (status, _) = raw_request(
        &endpoint,
        &control_request(&host, "/control/health", &headers),
    )
    .await;
    assert_eq!(status_code(&status), 401, "tampered signature: {status}");

    // Stale timestamp outside the accepted clock skew.
    let (status, _) = raw_request(
        &endpoint,
        &control_request(
            &host,
            "/control/health",
            &signed_headers(&harness.key, &host, "GET", "/control/health", now - 3600),
        ),
    )
    .await;
    assert_eq!(status_code(&status), 401, "stale timestamp: {status}");

    // A capability token is not a control credential.
    let capability = token::issue(
        &harness.key,
        "stream-1",
        CapabilityOps::READ,
        Duration::from_secs(60),
        now,
    )
    .expect("issue");
    let token_text = capability.expose_token().expect("token");
    let (status, _) = raw_request(
        &endpoint,
        &format!(
            "GET /control/health HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token_text}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(
        status_code(&status),
        401,
        "capability token on control API: {status}"
    );

    // Wrong Host header (DNS-rebinding shape) -> 403 even with a valid signature.
    let (status, _) = raw_request(
        &endpoint,
        &format!(
            "GET /control/health HTTP/1.1\r\nHost: evil.example\r\n{}\r\nConnection: close\r\n\r\n",
            signed_headers(&harness.key, "evil.example", "GET", "/control/health", now)
        ),
    )
    .await;
    assert_eq!(status_code(&status), 403, "bad host: {status}");

    // Foreign Origin -> 403.
    let (status, _) = raw_request(
        &endpoint,
        &format!(
            "GET /control/health HTTP/1.1\r\nHost: {host}\r\nOrigin: https://evil.example\r\n{}\r\nConnection: close\r\n\r\n",
            signed_headers(&harness.key, &host, "GET", "/control/health", now)
        ),
    )
    .await;
    assert_eq!(status_code(&status), 403, "bad origin: {status}");

    // The legitimate client still works after the rejected attempts.
    assert_eq!(
        supervisor
            .session_client()
            .expect("client")
            .get("/control/health")
            .await
            .expect("health")
            .status,
        200
    );

    supervisor.stop().await.expect("stop");
    println!(
        "EVIDENCE auth: wrong key 401, unsigned 401, tampered 401, stale 401, capability-on-control 401, bad Host 403, bad Origin 403"
    );
}

// ---------------------------------------------------------------------------
// 3. Crash detection, bounded restart, old process tree killed.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_is_detected_and_restarted_without_orphans() {
    let harness = Harness::new();
    harness.touch_marker("spawn-grandchild");

    let mut supervisor = LocalEngineSupervisor::new(harness.config());
    supervisor.start().await.expect("first start");

    let first_pid = match supervisor.status() {
        EngineStatus::Running { pid, .. } => pid,
        other => panic!("expected Running, got {other:?}"),
    };
    assert!(
        wait_for_file(
            &harness.workdir.join("grandchild.pid"),
            Duration::from_secs(5)
        )
        .await,
        "mock sidecar did not report its grandchild"
    );
    let first_grandchild = harness.read_pid("grandchild.pid").expect("grandchild pid");

    // Hard crash of the healthy engine (exit code 70, no cleanup). The supervisor must
    // detect it, kill the remaining tree and restart within the restart budget.
    harness.touch_marker("crash-now");
    let restarted = wait_for_running_pid(&supervisor, Some(first_pid), Duration::from_secs(20))
        .await
        .unwrap_or_else(|| {
            panic!(
                "supervisor did not restart within the budget; status = {:?}",
                supervisor.status()
            )
        });
    assert_ne!(restarted, first_pid);
    assert!(
        camdeck_engine::process_alive(restarted),
        "new engine process is not alive"
    );
    assert!(
        wait_for_dead(first_pid, Duration::from_secs(5)).await,
        "crashed child still alive"
    );
    assert!(
        wait_for_dead(first_grandchild, Duration::from_secs(5)).await,
        "grandchild of the crashed engine survived the job termination"
    );

    // The restarted engine serves the same session key.
    let client = supervisor.session_client().expect("client");
    assert_eq!(
        client.get("/control/health").await.expect("health").status,
        200
    );

    // Attempt counter reset after a successful restart.
    match supervisor.status() {
        EngineStatus::Running { attempt, .. } => assert_eq!(attempt, 0),
        other => panic!("expected Running, got {other:?}"),
    }

    supervisor.stop().await.expect("stop");
    assert!(wait_for_dead(restarted, Duration::from_secs(5)).await);
    println!(
        "EVIDENCE crash/restart: {first_pid} crashed -> restarted as {restarted}; old tree (grandchild {first_grandchild}) reaped"
    );
}

// ---------------------------------------------------------------------------
// 4. Dropping the supervisor kills the whole tree (no orphans on drop/panic path).
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drop_kills_child_tree() {
    let harness = Harness::new();
    harness.touch_marker("spawn-grandchild");

    let mut supervisor = LocalEngineSupervisor::new(harness.config());
    supervisor.start().await.expect("start");
    let pid = match supervisor.status() {
        EngineStatus::Running { pid, .. } => pid,
        other => panic!("expected Running, got {other:?}"),
    };
    assert!(
        wait_for_file(
            &harness.workdir.join("grandchild.pid"),
            Duration::from_secs(5)
        )
        .await
    );
    let grandchild = harness.read_pid("grandchild.pid").expect("grandchild pid");
    assert!(camdeck_engine::process_alive(pid));
    assert!(camdeck_engine::process_alive(grandchild));

    drop(supervisor);

    assert!(
        wait_for_dead(pid, Duration::from_secs(10)).await,
        "child survived drop"
    );
    assert!(
        wait_for_dead(grandchild, Duration::from_secs(10)).await,
        "grandchild survived drop"
    );
    println!("EVIDENCE drop: child {pid} and grandchild {grandchild} dead after supervisor drop");
}

// ---------------------------------------------------------------------------
// 5. No secret material in argv, environment or any file in the working directory.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_secret_in_argv_env_or_workdir() {
    let harness = Harness::new();
    harness.touch_marker("spawn-grandchild");
    let mut supervisor = LocalEngineSupervisor::new(harness.config());
    let endpoint = supervisor.start().await.expect("start");

    // Trigger one signed request so the request log exists.
    assert_eq!(
        supervisor
            .session_client()
            .expect("client")
            .get("/control/health")
            .await
            .expect("health")
            .status,
        200
    );
    assert!(
        wait_for_file(
            &harness.workdir.join("grandchild.pid"),
            Duration::from_secs(5)
        )
        .await
    );

    let observation = harness
        .read_json("mock-handshake.json")
        .expect("handshake dump");
    assert_eq!(observation["protocol_line_prefix"], "CAMDECK-PIPE/1");
    assert_eq!(observation["session_key_len"], 32);
    assert_eq!(observation["config_has_loopback_listener"], true);
    assert_eq!(observation["config_has_wildcard_listener"], false);
    assert_eq!(observation["config_has_ice_server"], false);
    let recorded_key_digest = observation["session_key_sha256"].as_str().expect("digest");
    assert_ne!(
        recorded_key_digest,
        hashing::hex_encode(harness.key.expose_secret()),
        "mock sidecar recorded the raw key instead of a digest"
    );
    assert_eq!(
        recorded_key_digest,
        hashing::sha256_hex(harness.key.expose_secret()),
        "mock sidecar received a different session key than the supervisor minted"
    );

    // The delivered config is exactly the in-memory loopback config for that port.
    let configured = EngineConfig::new(endpoint.port())
        .expect("config")
        .render_yaml()
        .expect("yaml");
    assert_eq!(
        observation["config_sha256"]
            .as_str()
            .expect("config digest"),
        hashing::sha256_hex(configured.as_bytes()),
        "pipe delivered a different engine config than the supervisor rendered"
    );

    // argv: exactly the binary path, no secret material.
    let argv = harness.read_json("mock-argv.json").expect("argv dump");
    let argv_values = argv.as_array().expect("argv array");
    assert_eq!(argv_values.len(), 1, "argv: {argv_values:?}");

    // Environment: the dump must not contain the key in any encoding.
    let env_text =
        std::fs::read_to_string(harness.workdir.join("mock-env.json")).expect("env dump");
    for needle in secret_needles(&harness.key) {
        assert!(
            !env_text
                .as_bytes()
                .windows(needle.len())
                .any(|w| w == needle.as_slice()),
            "session key material found in the child environment dump"
        );
    }

    // Every file under the temp root must be free of key material (raw, base64, hex).
    let needles = secret_needles(&harness.key);
    let mut files = Vec::new();
    walk_files(harness.tmp.path(), &mut files);
    assert!(!files.is_empty(), "expected observation files");
    for file in &files {
        assert!(
            !file_contains_any(file, &needles),
            "secret material found on disk: {}",
            file.display()
        );
    }

    // The only files present are written by the mock sidecar (the app writes nothing).
    let mut names: BTreeSet<String> = BTreeSet::new();
    for file in &files {
        if let Ok(relative) = file.strip_prefix(&harness.workdir) {
            names.insert(relative.to_string_lossy().to_string());
        }
    }
    let allowed: BTreeSet<String> = [
        "mock-handshake.json",
        "mock-argv.json",
        "mock-env.json",
        "mock-requests.log",
        "grandchild.pid",
        "grandchild.ready",
        // Test-created marker files (read by the mock sidecar, written by the test).
        "spawn-grandchild",
        "crash-now",
        "crash-always",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let unexpected: Vec<_> = names.difference(&allowed).cloned().collect();
    assert!(
        unexpected.is_empty(),
        "the supervisor wrote unexpected files into the engine working directory: {unexpected:?}"
    );

    supervisor.stop().await.expect("stop");
    println!(
        "EVIDENCE no-secret-on-disk: argv={:?}, files={:?}, key material absent from all of them",
        argv_values, names
    );
}

// ---------------------------------------------------------------------------
// 6. Non-loopback endpoints and configs are rejected; redirects are not followed.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_loopback_is_rejected() {
    for rejected in [
        "http://10.0.0.1:8080/",
        "http://localhost:8080/",
        "http://127.0.0.2:8080/",
        "http://0.0.0.0:8080/",
        "http://[::]:8080/",
        "https://127.0.0.1:8080/",
        "http://example.com:8080/",
    ] {
        assert!(
            LoopbackEndpoint::parse(rejected).is_err(),
            "must reject {rejected}"
        );
    }
    assert!(camdeck_engine::validate_request_path("/a\r\nX: y").is_err());
    assert!(
        camdeck_engine::validate_request_path(&format!("/{}", "a".repeat(MAX_REQUEST_PATH_BYTES)))
            .is_err()
    );

    let yaml = EngineConfig::new(4711)
        .expect("config")
        .render_validated_yaml()
        .expect("valid");
    assert!(yaml.contains("127.0.0.1:4711"), "{yaml}");
    assert!(!yaml.contains("0.0.0.0"));
    assert!(!yaml.to_ascii_lowercase().contains("stun:"));
    assert!(!yaml.to_ascii_lowercase().contains("turn:"));
    assert!(validate_yaml("api:\n  listen: \"0.0.0.0:1\"\n").is_err());
    assert!(validate_yaml("api:\n  listen: \"192.168.0.2:1\"\n").is_err());
    assert!(
        validate_yaml("api:\n  listen: \"127.0.0.1:1\"\nstun: stun.l.google.com:19302\n").is_err()
    );
    let _ = LOOPBACK_HOST;

    // Redirects are refused by the client (no follow, no credential replay).
    let harness = Harness::new();
    let mut supervisor = LocalEngineSupervisor::new(harness.config());
    supervisor.start().await.expect("start");
    let client = supervisor.session_client().expect("client");
    assert_eq!(
        client.get("/control/redirect").await.unwrap_err(),
        HttpClientError::RedirectBlocked
    );
    supervisor.stop().await.expect("stop");
    println!(
        "EVIDENCE loopback/redirect: non-loopback endpoints rejected, wildcard/ICE config rejected, 302 not followed"
    );
}

// ---------------------------------------------------------------------------
// 7. Capability tokens: valid, expired, wrong scope, tampered.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capability_tokens_are_scoped_and_expire() {
    let harness = Harness::new();
    let mut supervisor = LocalEngineSupervisor::new(harness.config());
    let endpoint = supervisor.start().await.expect("start");
    let host = endpoint.authority();
    let now = token::now_unix().expect("clock");

    // Valid read token for stream-1 -> 200.
    let valid = token::issue(
        &harness.key,
        "stream-1",
        CapabilityOps::READ,
        Duration::from_secs(60),
        now,
    )
    .expect("issue");
    let valid_client = HttpClient::new_capability(endpoint.clone(), valid, HttpTimeouts::default());
    let response = valid_client
        .get("/media/stream-1")
        .await
        .expect("valid token");
    assert_eq!(response.status, 200);
    assert!(response.body_utf8().expect("utf8").contains("stream-1"));

    // Expired token -> 401.
    let expired = token::issue(
        &harness.key,
        "stream-1",
        CapabilityOps::READ,
        Duration::from_secs(30),
        now - 120,
    )
    .expect("issue");
    let expired_client =
        HttpClient::new_capability(endpoint.clone(), expired, HttpTimeouts::default());
    assert_eq!(
        expired_client.get("/media/stream-1").await.unwrap_err(),
        HttpClientError::Unauthorized
    );

    // Correctly signed token for another stream -> 403 scope violation.
    let other_stream = token::issue(
        &harness.key,
        "stream-2",
        CapabilityOps::READ,
        Duration::from_secs(60),
        now,
    )
    .expect("issue");
    let other_client =
        HttpClient::new_capability(endpoint.clone(), other_stream, HttpTimeouts::default());
    assert_eq!(
        other_client.get("/media/stream-1").await.unwrap_err(),
        HttpClientError::Forbidden
    );

    // Valid read token used for a PTZ request -> 403 scope violation.
    let read_only = token::issue(
        &harness.key,
        "stream-1",
        CapabilityOps::READ,
        Duration::from_secs(60),
        now,
    )
    .expect("issue");
    let read_client =
        HttpClient::new_capability(endpoint.clone(), read_only, HttpTimeouts::default());
    assert_eq!(
        read_client.get("/media/stream-1?op=ptz").await.unwrap_err(),
        HttpClientError::Forbidden
    );

    // Tampered token (flip one MAC character) -> 401.
    let tamper_source = token::issue(
        &harness.key,
        "stream-1",
        CapabilityOps::READ,
        Duration::from_secs(60),
        now,
    )
    .expect("issue");
    let mut tampered = tamper_source
        .expose_token()
        .expect("token")
        .as_bytes()
        .to_vec();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).expect("ascii");
    let (status, _) = raw_request(
        &endpoint,
        &format!(
            "GET /media/stream-1 HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {tampered}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(status_code(&status), 401, "tampered token: {status}");

    // Garbage token -> 401.
    let (status, _) = raw_request(
        &endpoint,
        &format!(
            "GET /media/stream-1 HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer not-a-token\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(status_code(&status), 401, "garbage token: {status}");

    // The session key is not a capability token either (and is not sent as a bearer).
    let (status, _) = raw_request(
        &endpoint,
        &format!(
            "GET /media/stream-1 HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            harness
                .key
                .to_base64()
                .expose_secret_utf8()
                .expect("base64 is ascii")
        ),
    )
    .await;
    assert_eq!(
        status_code(&status),
        401,
        "session key on media API: {status}"
    );

    supervisor.stop().await.expect("stop");
    println!(
        "EVIDENCE tokens: valid 200, expired 401, wrong stream 403, wrong op 403, tampered 401, garbage 401"
    );
}

// ---------------------------------------------------------------------------
// 8. A fake "engine" that wins the port race cannot impersonate the real one.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fake_engine_without_server_proof_is_rejected() {
    // Stand up a loopback server that answers 200 without the session-key proof.
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind fake");
    let port = listener.local_addr().expect("addr").port();
    let attacker_key = Arc::new(SessionKey::generate().expect("csprng"));
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await;
            // Reads the request, answers like a healthy engine but cannot prove the key.
            let response = b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}";
            let _ = stream.write_all(response).await;
        }
    });

    let endpoint = LoopbackEndpoint::new(port).expect("endpoint");
    let client = HttpClient::new_session(
        endpoint.clone(),
        Arc::new(SessionKey::generate().expect("csprng")),
        HttpTimeouts::default(),
    );
    assert_eq!(
        client.get("/control/health").await.unwrap_err(),
        HttpClientError::ServerProofMissing,
        "a fake server without the key must not be trusted"
    );

    // A server that sends a proof made with a *different* key is rejected too.
    server.abort();
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind fake");
    let port = listener.local_addr().expect("addr").port();
    let proof_key = Arc::clone(&attacker_key);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await;
            let proof = camdeck_security::mac::sign_hex(
                &proof_key,
                CONTROL_RESPONSE_DOMAIN,
                &[b"200", b"0011223344556677"],
            );
            let body = "{\"status\":\"ok\"}";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nX-CamDeck-Server-Proof: {proof}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    let client = HttpClient::new_session(
        LoopbackEndpoint::new(port).expect("endpoint"),
        Arc::new(SessionKey::generate().expect("csprng")),
        HttpTimeouts::default(),
    );
    assert_eq!(
        client.get("/control/health").await.unwrap_err(),
        HttpClientError::ServerProofInvalid,
        "a forged proof must be detected"
    );
    server.abort();
    println!(
        "EVIDENCE server auth: missing proof -> ServerProofMissing, forged proof -> ServerProofInvalid (port-steal MITM detected without key disclosure)"
    );
}

// ---------------------------------------------------------------------------
// 9. Failed starts are bounded, surfaced and leave nothing behind.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_starts_are_bounded_and_surface_the_error() {
    let harness = Harness::new();
    harness.touch_marker("crash-always");
    let mut config = harness.config();
    config.restart = RestartPolicy {
        max_restarts: 2,
        base_delay: Duration::from_millis(25),
        max_delay: Duration::from_millis(50),
    };
    let mut supervisor = LocalEngineSupervisor::new(config);

    let error = supervisor.start().await.expect_err("start must fail");
    match error {
        SupervisorError::Failed { attempts, error } => {
            assert_eq!(attempts, 3, "expected 1 start + 2 restarts, got {attempts}");
            assert!(
                error.contains("exit code 70"),
                "unexpected error text: {error}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    match supervisor.status() {
        EngineStatus::Failed { attempts, .. } => assert_eq!(attempts, 3),
        other => panic!("expected Failed status, got {other:?}"),
    }
    supervisor.stop().await.expect("stop after failure");
    assert_eq!(supervisor.status(), EngineStatus::Stopped);
    println!("EVIDENCE bounded restarts: 3 attempts then Failed, no further spawns, stop OK");
}

// ---------------------------------------------------------------------------
// 10. Configuration validation rejects unsafe inputs before spawning anything.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_configuration_is_rejected_before_spawn() {
    let key = Arc::new(SessionKey::generate().expect("csprng"));
    assert_eq!(
        SupervisorConfig::new("camdeck-engine.exe", Arc::clone(&key)).unwrap_err(),
        SupervisorError::RelativeBinaryPath
    );
    let missing = if cfg!(windows) {
        PathBuf::from(r"C:\camdeck-c05-does-not-exist\engine.exe")
    } else {
        PathBuf::from("/camdeck-c05-does-not-exist/engine")
    };
    let mut supervisor =
        LocalEngineSupervisor::new(SupervisorConfig::new(missing, key).expect("config"));
    match supervisor.start().await.unwrap_err() {
        SupervisorError::BinaryMissing(path) => {
            assert!(path.contains("camdeck-c05-does-not-exist"), "{path}")
        }
        other => panic!("expected BinaryMissing, got {other:?}"),
    }
    assert_eq!(supervisor.status(), EngineStatus::Stopped);
    println!(
        "EVIDENCE spawn rejection: relative path and missing binary rejected before any process is created"
    );
}

#[allow(dead_code)]
fn _unused_socket_addr(endpoint: &LoopbackEndpoint) -> SocketAddr {
    endpoint.socket_addr()
}
