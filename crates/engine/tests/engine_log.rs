//! C17: the engine child's lifecycle and output are persisted through the redacted sink.
//!
//! These tests spawn the real `camdeck-mock-sidecar` binary through the real supervisor
//! (Windows Job Object, inherited-pipe handshake, loopback health check) and capture what
//! the sink receives. They prove:
//!
//! * every lifecycle transition (start / running / exit / stopped) reaches the sink;
//! * the child's stdout **and** stderr are forwarded through the sink (a release build has
//!   no console, so before C17 this text was lost);
//! * credential-shaped values written by the child never reach the sink;
//! * an engine that logs in a loop is cut off at the per-child line budget instead of
//!   forwarding without bound.
//!
//! Run with: `cargo test -p camdeck-engine --test engine_log -- --nocapture`

#![cfg(windows)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use camdeck_engine::EngineLogSink;
use camdeck_engine::log::ENGINE_OUTPUT_LINE_BUDGET;
use camdeck_engine::supervisor::{
    EngineStatus, EngineSupervisor, LocalEngineSupervisor, RestartPolicy, SupervisorConfig,
};
use camdeck_security::SessionKey;
use tempfile::TempDir;

/// In-memory sink: every line the supervisor would persist.
#[derive(Debug, Default, Clone)]
struct Capture(Arc<Mutex<Vec<String>>>);

impl EngineLogSink for Capture {
    fn record(&self, line: &str) {
        self.0.lock().expect("capture lock").push(line.to_string());
    }
}

impl Capture {
    fn lines(&self) -> Vec<String> {
        self.0.lock().expect("capture lock").clone()
    }

    fn contains(&self, needle: &str) -> bool {
        self.lines().iter().any(|line| line.contains(needle))
    }
}

fn mock_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_camdeck-mock-sidecar"))
}

struct Harness {
    tmp: TempDir,
    workdir: PathBuf,
    key: Arc<SessionKey>,
}

impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let workdir = tmp.path().join("engine");
        std::fs::create_dir_all(&workdir).expect("workdir");
        Self {
            tmp,
            workdir,
            key: Arc::new(SessionKey::generate().expect("csprng")),
        }
    }

    fn config(&self, sink: Capture) -> SupervisorConfig {
        SupervisorConfig::new(mock_binary(), Arc::clone(&self.key))
            .expect("absolute mock path")
            .with_working_dir(self.workdir.clone())
            .expect("absolute workdir")
            .with_restart_policy(RestartPolicy {
                max_restarts: 1,
                base_delay: Duration::from_millis(50),
                max_delay: Duration::from_millis(100),
            })
            .with_startup_timeout(Duration::from_secs(5))
            .with_log_sink(Arc::new(sink))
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
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The synthetic credential-shaped values the mock engine writes to stderr.
const OUTPUT_NEEDLES: [&str; 2] = [
    "fixture-synthetic-rtsp-password",
    "fixture-synthetic-service-token-0123456789abcdef",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_lifecycle_and_both_stdio_streams_reach_the_sink_redacted() {
    let harness = Harness::new();
    let sink = Capture::default();
    let mut supervisor = LocalEngineSupervisor::new(harness.config(sink.clone()));

    let endpoint = supervisor.start().await.expect("engine start");
    let pid = match supervisor.status() {
        EngineStatus::Running { pid, port, .. } => {
            assert_eq!(port, endpoint.port());
            pid
        }
        other => panic!("expected Running, got {other:?}"),
    };

    // Both lifecycle lines and the child's two output streams must arrive.
    assert!(
        wait_until(Duration::from_secs(10), || {
            sink.contains("event=engine_start")
                && sink.contains("event=engine_running")
                && sink.contains("event=engine_output stream=stdout")
                && sink.contains("event=engine_output stream=stderr")
        })
        .await,
        "missing lifecycle/stdio records: {:#?}",
        sink.lines()
    );

    let lines = sink.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("event=engine_running")
                && line.contains(&format!("pid={pid}"))),
        "running record must carry the child pid: {lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("stream=stdout") && line.contains("ready port=")),
        "stdout text is not persisted: {lines:#?}"
    );
    // Redaction, proven end to end on text the child actually wrote.
    for needle in OUTPUT_NEEDLES {
        assert!(
            !lines.iter().any(|line| line.contains(needle)),
            "{needle} survived into the engine record: {lines:#?}"
        );
    }
    assert!(
        lines
            .iter()
            .any(|line| line.contains("stream=stderr") && line.contains("<url>")),
        "the source URL should be redacted to <url>: {lines:#?}"
    );
    // Every record stays one bounded, control-free line.
    for line in &lines {
        assert!(!line.contains('\n'), "record with newline: {line:?}");
        assert!(
            line.chars().count() <= camdeck_engine::log::MAX_ENGINE_LOG_LINE_CHARS + 4,
            "record not bounded: {} chars: {line}",
            line.chars().count()
        );
    }

    supervisor.stop().await.expect("stop");
    assert_eq!(supervisor.status(), EngineStatus::Stopped);
    assert!(
        wait_until(Duration::from_secs(5), || {
            sink.contains("event=engine_exit") && sink.contains("event=engine_stopped")
        })
        .await,
        "missing stop records: {:#?}",
        sink.lines()
    );
    assert!(
        sink.lines()
            .iter()
            .any(|line| line.contains("event=engine_stop_requested")),
        "the explicit stop request must be recorded: {:#?}",
        sink.lines()
    );
    let _ = harness.tmp;
    println!(
        "EVIDENCE engine-log: {} records captured, lifecycle+stdout+stderr, no token-shaped value survived",
        sink.lines().len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chatty_engine_is_cut_off_at_the_line_budget() {
    let harness = Harness::new();
    std::fs::write(harness.workdir.join("chatty-output"), b"").expect("marker");
    let sink = Capture::default();
    let mut supervisor = LocalEngineSupervisor::new(harness.config(sink.clone()));
    supervisor.start().await.expect("engine start");

    // The one marker is recorded exactly once, after the budget is exhausted.
    assert!(
        wait_until(Duration::from_secs(20), || sink
            .contains("event=engine_output_truncated"))
        .await,
        "the output budget was never enforced: {:#?}",
        sink.lines()
    );
    let lines = sink.lines();
    let truncated = lines
        .iter()
        .filter(|line| line.contains("event=engine_output_truncated"))
        .count();
    assert_eq!(truncated, 1, "exactly one truncation marker: {:#?}", lines);
    assert!(
        lines
            .iter()
            .any(|line| line.contains(&format!("forwarded_lines={ENGINE_OUTPUT_LINE_BUDGET}"))),
        "the marker must state the enforced budget: {:#?}",
        lines
    );
    let output_lines = lines
        .iter()
        .filter(|line| line.contains("event=engine_output "))
        .count();
    assert_eq!(
        output_lines, ENGINE_OUTPUT_LINE_BUDGET,
        "the child printed past the budget, but only the budget may be forwarded"
    );

    supervisor.stop().await.expect("stop");
    println!("EVIDENCE engine-log budget: {output_lines} lines forwarded, one truncation marker");
}
