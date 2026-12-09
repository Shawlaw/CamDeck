//! Engine sidecar supervision: spawn, in-memory config injection, health checks,
//! bounded restarts, and guaranteed process-tree cleanup.
//!
//! # Lifecycle
//!
//! ```text
//! start()
//!   ├─ pick a free 127.0.0.1 port
//!   ├─ render the engine YAML in memory and validate it (loopback only)
//!   ├─ create a Job Object with KILL_ON_JOB_CLOSE
//!   ├─ spawn the absolute binary path, CREATE_SUSPENDED, stdin = anonymous pipe
//!   ├─ assign the suspended child to the job, resume its primary thread
//!   ├─ write the handshake (session key + YAML) to stdin, then close it
//!   └─ health-check GET /control/health with the session key (timeout)
//! watchdog
//!   ├─ child exit  -> terminate the job (kills grandchildren) -> backoff -> restart
//!   ├─ restart budget exhausted -> status Failed(error), no further spawns
//!   └─ stop signal -> terminate the job, reap the child, status Stopped
//! stop()/Drop
//!   └─ terminate the job; closing the last job handle kills anything left
//! ```
//!
//! # Invariants
//!
//! - The binary path is absolute and validated; it is executed directly (no shell, no
//!   `PATH` lookup, no argument string). The only argument vector passed is
//!   `[binary_path]`.
//! - The engine listens on `127.0.0.1` only, on an ephemeral port; the generated
//!   config has no wildcard bind and no external ICE server.
//! - The session key reaches the child only over the inherited stdin pipe. It never
//!   appears in argv, the environment, a file, a log or an error message.
//! - Child stdout/stderr are **captured and redacted** (C17): the supervisor forwards at
//!   most [`crate::log::ENGINE_OUTPUT_LINE_BUDGET`] bounded lines per child to the
//!   [`EngineLogSink`] installed in [`SupervisorConfig::log_sink`], then records one
//!   truncation marker. The default sink discards everything, so a bare supervisor never
//!   writes a file; the desktop shell installs the rotated sink. Engine output can never
//!   reach the application log unredacted (see `crate::log`).
//! - Restarts use bounded exponential backoff and a hard attempt budget; there is no
//!   busy loop. Every restart uses a fresh port and a fresh handshake.
//! - No orphan processes: on crash detection, stop and drop, the whole job is
//!   terminated and the last job handle close is a second kill switch.

use crate::client::{HttpClient, HttpClientError, HttpTimeouts, LoopbackEndpoint};
use crate::config::{ConfigError, EngineConfig, LOOPBACK_HOST, StreamRegistration, XiaomiAccount};
use crate::job::{CHILD_CREATION_FLAGS, JobError, JobHandle, resume_primary_thread};
use crate::log::{
    EngineLogSink, NoEngineLog, format_engine_lifecycle_line, format_engine_output_line,
    format_engine_output_truncated_line, supervisor_error_class,
};
use async_trait::async_trait;
use camdeck_security::SessionKey;
use camdeck_security::pipe;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::time::{Instant, timeout};

/// Default deadline for spawn + handshake + health check.
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Default grace period for waiting after a stop/kill request.
pub const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(3);
/// Health-check path of the engine control API.
pub const HEALTH_PATH: &str = "/control/health";

/// Bounded exponential restart policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartPolicy {
    /// Maximum number of restarts after the first start (0 = no restart).
    pub max_restarts: u32,
    /// Delay before the first restart.
    pub base_delay: Duration,
    /// Upper bound for the exponentially growing delay.
    pub max_delay: Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            max_restarts: 3,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(2),
        }
    }
}

impl RestartPolicy {
    /// Delay before restart number `attempt` (1-based): `base * 2^(attempt-1)` capped.
    pub fn delay_for(&self, attempt: u32) -> Duration {
        if attempt == 0 {
            return Duration::ZERO;
        }
        let shift = (attempt - 1).min(16);
        let factor = 1u64 << shift;
        let millis = self
            .base_delay
            .as_millis()
            .saturating_mul(factor as u128)
            .min(u128::from(u64::MAX));
        Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX)).min(self.max_delay)
    }
}

/// Supervision configuration.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Absolute path of the engine binary (never resolved through `PATH`).
    pub binary_path: PathBuf,
    /// Session key injected over the inherited pipe.
    pub session_key: Arc<SessionKey>,
    /// Restart policy for crashes.
    pub restart: RestartPolicy,
    /// Deadline for spawn + handshake + health check.
    pub startup_timeout: Duration,
    /// Grace period used when stopping or killing.
    pub stop_grace: Duration,
    /// Timeouts of the control-API client.
    pub http_timeouts: HttpTimeouts,
    /// Optional working directory for the child (absolute; the app never writes secrets
    /// into it).
    pub working_dir: Option<PathBuf>,
    /// Exact loopback app origin pinned as the engine's `api.origin` (CORS). Required
    /// for the production renderer path (ADR-0004 §3.8.2); `None` keeps the C05
    /// lifecycle behaviour (no engine-side CORS).
    pub app_origin: Option<String>,
    /// Streams the Rust core registers with the engine (opaque id → loopback RTSP or
    /// Xiaomi cloud source).
    pub streams: Vec<StreamRegistration>,
    /// Account pass token for the engine's native `xiaomi:` source (rendered only into the
    /// in-memory YAML on the inherited pipe; never persisted, never logged).
    pub xiaomi_account: Option<XiaomiAccount>,
    /// Absolute ffmpeg binary pinned for the engine snapshot helper.
    pub ffmpeg_bin: Option<String>,
    /// Redacted, bounded sink for engine lifecycle lines and captured stdout/stderr (C17).
    ///
    /// Defaults to [`NoEngineLog`]; the desktop shell installs the rotated file sink. The
    /// supervisor never interprets engine output: it formats a names/codes-only line and
    /// hands it to the sink, which also owns the wall clock.
    pub log_sink: Arc<dyn EngineLogSink>,
}

impl SupervisorConfig {
    /// Creates a configuration, validating the binary path.
    pub fn new(
        binary_path: impl Into<PathBuf>,
        session_key: Arc<SessionKey>,
    ) -> Result<Self, SupervisorError> {
        let binary_path = binary_path.into();
        if !binary_path.is_absolute() {
            return Err(SupervisorError::RelativeBinaryPath);
        }
        if binary_path.file_name().is_none()
            || binary_path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(SupervisorError::InvalidBinaryPath);
        }
        Ok(Self {
            binary_path,
            session_key,
            restart: RestartPolicy::default(),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            stop_grace: DEFAULT_STOP_GRACE,
            http_timeouts: HttpTimeouts::default(),
            working_dir: None,
            app_origin: None,
            streams: Vec::new(),
            xiaomi_account: None,
            ffmpeg_bin: None,
            log_sink: Arc::new(NoEngineLog),
        })
    }

    /// Installs the redacted engine log sink (C17; defaults to [`NoEngineLog`]).
    pub fn with_log_sink(mut self, sink: Arc<dyn EngineLogSink>) -> Self {
        self.log_sink = sink;
        self
    }

    /// Pins the exact loopback app origin as the engine's CORS `api.origin`.
    pub fn with_app_origin(mut self, origin: impl Into<String>) -> Result<Self, SupervisorError> {
        let origin = origin.into();
        crate::config::validate_app_origin(&origin)?;
        self.app_origin = Some(origin);
        Ok(self)
    }

    /// Registers the streams the Rust core owns (replaces any previous list).
    pub fn with_streams(mut self, streams: Vec<StreamRegistration>) -> Self {
        self.streams = streams;
        self
    }

    /// Installs an already-zeroizing pass token (desktop shell path; no `String` copy).
    ///
    /// It is rendered into the in-memory YAML that is written to the child's inherited
    /// stdin and then closed; it is never written to a file, argv, the environment or a log.
    /// There is deliberately no `String` overload (C16b).
    pub fn with_xiaomi_secret(
        mut self,
        user_id: impl Into<String>,
        pass_token: std::sync::Arc<camdeck_security::SecretBytes>,
    ) -> Result<Self, SupervisorError> {
        self.xiaomi_account =
            Some(XiaomiAccount::from_secret(user_id, pass_token).map_err(SupervisorError::Config)?);
        Ok(self)
    }
    /// Pins the absolute ffmpeg binary used by the engine snapshot helper.
    pub fn with_ffmpeg_bin(mut self, path: impl Into<PathBuf>) -> Result<Self, SupervisorError> {
        let path = path.into();
        if !path.is_absolute() {
            return Err(SupervisorError::Config(ConfigError::RelativeFfmpeg));
        }
        self.ffmpeg_bin = Some(path.to_string_lossy().into_owned());
        Ok(self)
    }

    /// Sets an absolute working directory for the child process.
    pub fn with_working_dir(mut self, dir: impl Into<PathBuf>) -> Result<Self, SupervisorError> {
        let dir = dir.into();
        if !dir.is_absolute() {
            return Err(SupervisorError::RelativeWorkingDirectory);
        }
        self.working_dir = Some(dir);
        Ok(self)
    }

    /// Overrides the restart policy.
    pub fn with_restart_policy(mut self, restart: RestartPolicy) -> Self {
        self.restart = restart;
        self
    }

    /// Overrides the startup timeout.
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// Budget for `start()` to reach a settled state (Running or Failed).
    fn start_budget(&self) -> Duration {
        let mut budget = self.startup_timeout;
        for attempt in 1..=self.restart.max_restarts {
            budget += self.restart.delay_for(attempt);
            budget += self.startup_timeout;
        }
        budget + Duration::from_secs(2)
    }
}

/// Observable supervisor state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStatus {
    /// No child is running and none is starting.
    Stopped,
    /// A start attempt is in progress.
    Starting {
        /// Start attempt number (0 for the first start, 1..n for restarts).
        attempt: u32,
    },
    /// The engine is healthy and its control API is reachable.
    Running {
        /// Process id of the engine child.
        pid: u32,
        /// Loopback port of the control API.
        port: u16,
        /// Start attempt number.
        attempt: u32,
    },
    /// A restart is scheduled after the given delay.
    Restarting {
        /// Next start attempt number.
        attempt: u32,
        /// Delay in milliseconds before the next attempt.
        delay_ms: u64,
        /// Why the previous attempt ended (no credentials, only metadata).
        reason: String,
    },
    /// The restart budget is exhausted; the supervisor stopped trying.
    Failed {
        /// Number of start attempts that were made.
        attempts: u32,
        /// Last error (never contains credentials).
        error: String,
    },
}

impl EngineStatus {
    /// Whether the engine is currently healthy.
    pub fn is_running(&self) -> bool {
        matches!(self, EngineStatus::Running { .. })
    }

    /// Error text for `Failed`, otherwise `None`.
    pub fn error_message(&self) -> Option<&str> {
        match self {
            EngineStatus::Failed { error, .. } => Some(error),
            EngineStatus::Restarting { reason, .. } => Some(reason),
            _ => None,
        }
    }
}

/// A failure of the supervisor. Messages never contain credentials or the session key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SupervisorError {
    /// The configured binary path is not absolute.
    #[error("engine binary path must be absolute")]
    RelativeBinaryPath,
    /// The configured binary path is unusable.
    #[error("engine binary path is invalid")]
    InvalidBinaryPath,
    /// The working directory must be absolute.
    #[error("engine working directory must be absolute")]
    RelativeWorkingDirectory,
    /// The configured binary does not exist or is not a file.
    #[error("engine binary is missing or not a file: {0}")]
    BinaryMissing(String),
    /// Process-tree containment failed (fail closed, the engine is not run).
    #[error("engine job object failed: {0}")]
    Job(#[from] JobError),
    /// The child process could not be spawned or its stdio could not be used.
    #[error("engine spawn failed ({0:?})")]
    Spawn(ErrorKind),
    /// The handshake pipe failed.
    #[error("engine handshake failed: {0}")]
    Handshake(#[from] pipe::PipeError),
    /// The generated engine configuration was rejected by validation.
    #[error("engine configuration rejected: {0}")]
    Config(#[from] ConfigError),
    /// The health check failed.
    #[error("engine health check failed: {0}")]
    Health(#[from] HttpClientError),
    /// The engine did not become healthy before the deadline.
    #[error("engine startup timed out")]
    StartupTimeout,
    /// The child exited before it ever became healthy (fast crash during startup).
    #[error("engine exited during startup (exit code {exit_code})")]
    ExitedDuringStartup {
        /// Process exit code (`-1` when unavailable).
        exit_code: i32,
    },
    /// The restart budget is exhausted.
    #[error("engine failed after {attempts} attempt(s): {error}")]
    Failed {
        /// Attempts made.
        attempts: u32,
        /// Last error.
        error: String,
    },
    /// The supervisor is not running an engine.
    #[error("engine supervisor is not running")]
    NotRunning,
    /// Stopping the engine took longer than the grace period.
    #[error("engine stop timed out")]
    StopTimeout,
    /// The supervisor task panicked or was cancelled.
    #[error("engine supervisor task failed")]
    SupervisorTaskFailed,
    /// Engine supervision is not implemented for this platform (fail closed).
    #[error("engine supervision is unsupported on this platform")]
    Unsupported,
}

/// One child process that is currently supervised.
#[allow(dead_code)]
struct RunningChild {
    child: Child,
    job: Arc<JobHandle>,
    endpoint: LoopbackEndpoint,
    pid: u32,
}

/// Shared, cloneable supervisor state.
struct SharedState {
    status: watch::Sender<EngineStatus>,
    endpoint: Mutex<Option<LoopbackEndpoint>>,
    job: Mutex<Option<Arc<JobHandle>>>,
}

impl SharedState {
    fn new() -> Self {
        let (status, _receiver) = watch::channel(EngineStatus::Stopped);
        Self {
            status,
            endpoint: Mutex::new(None),
            job: Mutex::new(None),
        }
    }

    fn set_status(&self, status: EngineStatus) {
        self.status.send_replace(status);
    }

    fn status(&self) -> EngineStatus {
        self.status.borrow().clone()
    }

    fn set_endpoint(&self, endpoint: Option<LoopbackEndpoint>) {
        if let Ok(mut slot) = self.endpoint.lock() {
            *slot = endpoint;
        }
    }

    fn endpoint(&self) -> Option<LoopbackEndpoint> {
        self.endpoint.lock().ok().and_then(|slot| slot.clone())
    }

    fn set_job(&self, job: Option<Arc<JobHandle>>) {
        if let Ok(mut slot) = self.job.lock() {
            *slot = job;
        }
    }

    fn take_job(&self) -> Option<Arc<JobHandle>> {
        self.job.lock().ok().and_then(|mut slot| slot.take())
    }

    /// Kills the current process tree, if any (used by `stop` and `Drop`).
    fn terminate_tree(&self) {
        if let Some(job) = self.take_job() {
            let _ = job.terminate();
            // Dropping the last handle also triggers KILL_ON_JOB_CLOSE.
        }
    }
}

/// Engine supervisor contract used by the application shell.
#[async_trait]
pub trait EngineSupervisor: Send + Sync {
    /// Current state.
    fn status(&self) -> EngineStatus;

    /// Loopback endpoint of the running control API.
    fn endpoint(&self) -> Option<LoopbackEndpoint>;

    /// Starts the engine and waits until it is healthy.
    async fn start(&mut self) -> Result<LoopbackEndpoint, SupervisorError>;

    /// Stops the engine and its process tree.
    async fn stop(&mut self) -> Result<(), SupervisorError>;

    /// Waits until the engine becomes healthy or the supervisor gives up.
    async fn wait_until_settled(&self, timeout: Duration) -> Result<EngineStatus, SupervisorError>;

    /// Session-key authenticated control-API client.
    fn session_client(&self) -> Result<HttpClient, SupervisorError>;

    /// The immutable configuration.
    fn config(&self) -> &SupervisorConfig;
}

/// The platform engine supervisor (Windows Job Object + inherited pipe).
pub struct LocalEngineSupervisor {
    config: Arc<SupervisorConfig>,
    shared: Arc<SharedState>,
    stop_tx: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl LocalEngineSupervisor {
    /// Creates a supervisor; nothing is spawned until [`EngineSupervisor::start`].
    pub fn new(config: SupervisorConfig) -> Self {
        let (stop_tx, _receiver) = watch::channel(false);
        Self {
            config: Arc::new(config),
            shared: Arc::new(SharedState::new()),
            stop_tx,
            task: None,
        }
    }

    /// Ensures the process tree is dead (best effort, synchronous).
    fn force_terminate(&self) {
        self.shared.terminate_tree();
        self.shared.set_endpoint(None);
    }
}

#[async_trait]
impl EngineSupervisor for LocalEngineSupervisor {
    fn status(&self) -> EngineStatus {
        self.shared.status()
    }

    fn endpoint(&self) -> Option<LoopbackEndpoint> {
        self.shared.endpoint()
    }

    async fn start(&mut self) -> Result<LoopbackEndpoint, SupervisorError> {
        #[cfg(not(windows))]
        {
            Err(SupervisorError::Unsupported)
        }
        #[cfg(windows)]
        {
            if self.task.is_some() {
                // A watchdog is already running; reuse it.
                return self.settle().await.and_then(|status| match status {
                    EngineStatus::Running { .. } => {
                        self.endpoint().ok_or(SupervisorError::NotRunning)
                    }
                    EngineStatus::Failed { attempts, error } => {
                        Err(SupervisorError::Failed { attempts, error })
                    }
                    _ => Err(SupervisorError::StartupTimeout),
                });
            }

            let metadata = match tokio::fs::metadata(&self.config.binary_path).await {
                Ok(metadata) => metadata,
                Err(_) => {
                    self.config.log_sink.record(&format_engine_lifecycle_line(
                        "engine_start_rejected",
                        &[("class", "binary_missing".to_string())],
                    ));
                    return Err(SupervisorError::BinaryMissing(
                        self.config.binary_path.display().to_string(),
                    ));
                }
            };
            if !metadata.is_file() {
                self.config.log_sink.record(&format_engine_lifecycle_line(
                    "engine_start_rejected",
                    &[("class", "binary_missing".to_string())],
                ));
                return Err(SupervisorError::BinaryMissing(
                    self.config.binary_path.display().to_string(),
                ));
            }
            if let Some(dir) = &self.config.working_dir
                && tokio::fs::create_dir_all(dir).await.is_err()
            {
                self.config.log_sink.record(&format_engine_lifecycle_line(
                    "engine_start_rejected",
                    &[("class", "working_dir".to_string())],
                ));
                return Err(SupervisorError::Spawn(ErrorKind::NotFound));
            }

            self.stop_tx.send_replace(false);
            let stop_rx = self.stop_tx.subscribe();
            let config = Arc::clone(&self.config);
            let shared = Arc::clone(&self.shared);
            self.task = Some(tokio::spawn(run_supervisor(config, shared, stop_rx)));

            match self.settle().await? {
                EngineStatus::Running { .. } => self.endpoint().ok_or(SupervisorError::NotRunning),
                EngineStatus::Failed { attempts, error } => {
                    Err(SupervisorError::Failed { attempts, error })
                }
                other => Err(SupervisorError::Failed {
                    attempts: 0,
                    error: format!("unexpected supervisor state: {other:?}"),
                }),
            }
        }
    }

    async fn stop(&mut self) -> Result<(), SupervisorError> {
        self.config
            .log_sink
            .record(&format_engine_lifecycle_line("engine_stop_requested", &[]));
        self.stop_tx.send_replace(true);
        if let Some(task) = self.task.take() {
            match timeout(
                self.config.stop_grace * 2 + self.config.startup_timeout,
                task,
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    self.force_terminate();
                    return Err(SupervisorError::SupervisorTaskFailed);
                }
                Err(_) => {
                    self.force_terminate();
                    return Err(SupervisorError::StopTimeout);
                }
            }
        }
        // Safety net: even if the watchdog already cleaned up, make sure nothing is
        // left and the state is settled.
        self.force_terminate();
        self.shared.set_status(EngineStatus::Stopped);
        Ok(())
    }

    async fn wait_until_settled(&self, budget: Duration) -> Result<EngineStatus, SupervisorError> {
        let deadline = Instant::now() + budget;
        let mut receiver = self.shared.status.subscribe();
        loop {
            let status = receiver.borrow_and_update().clone();
            match status {
                EngineStatus::Running { .. } | EngineStatus::Failed { .. } => return Ok(status),
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(SupervisorError::StartupTimeout);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = timeout(remaining.min(Duration::from_millis(25)), receiver.changed()).await;
        }
    }

    fn session_client(&self) -> Result<HttpClient, SupervisorError> {
        let endpoint = self.endpoint().ok_or(SupervisorError::NotRunning)?;
        Ok(HttpClient::new_session(
            endpoint,
            Arc::clone(&self.config.session_key),
            self.config.http_timeouts,
        ))
    }

    fn config(&self) -> &SupervisorConfig {
        &self.config
    }
}

impl LocalEngineSupervisor {
    /// Waits until the supervisor settles, using the full start budget.
    async fn settle(&self) -> Result<EngineStatus, SupervisorError> {
        self.wait_until_settled(self.config.start_budget()).await
    }
}

impl Drop for LocalEngineSupervisor {
    fn drop(&mut self) {
        // Ask the watchdog to stop; it will observe the flag at its next await point.
        let _ = self.stop_tx.send(true);
        // Synchronously kill the tree: this is the guarantee that a dropped supervisor
        // (panic, early return, window close) cannot leave an orphan engine behind.
        self.force_terminate();
        self.shared.set_status(EngineStatus::Stopped);
        // The watchdog task is deliberately not awaited here (Drop cannot await); it
        // observes the stop flag, reaps the child and returns, or dies with the
        // runtime. The job object handle is already closed by `force_terminate`.
    }
}

/// Watchdog: spawn → health → wait → restart with bounded backoff.
async fn run_supervisor(
    config: Arc<SupervisorConfig>,
    shared: Arc<SharedState>,
    mut stop: watch::Receiver<bool>,
) {
    let mut attempt: u32 = 0;
    let mut delay = config.restart.base_delay;
    let log = Arc::clone(&config.log_sink);

    loop {
        if *stop.borrow() {
            break;
        }
        shared.set_status(EngineStatus::Starting { attempt });
        log.record(&format_engine_lifecycle_line(
            "engine_start",
            &[("attempt", attempt.to_string())],
        ));
        match spawn_once(&config).await {
            Ok(mut running) => {
                attempt = 0;
                delay = config.restart.base_delay;
                shared.set_endpoint(Some(running.endpoint.clone()));
                shared.set_job(Some(Arc::clone(&running.job)));
                shared.set_status(EngineStatus::Running {
                    pid: running.pid,
                    port: running.endpoint.port(),
                    attempt,
                });
                log.record(&format_engine_lifecycle_line(
                    "engine_running",
                    &[
                        ("attempt", attempt.to_string()),
                        ("pid", running.pid.to_string()),
                        ("port", running.endpoint.port().to_string()),
                    ],
                ));

                let exit = tokio::select! {
                    _ = stop.changed() => None,
                    result = running.child.wait() => Some(result),
                };
                let exit_code = match exit {
                    Some(Ok(status)) => status.code().unwrap_or(-1),
                    Some(Err(_)) => -1,
                    None => -1,
                };

                // Kill the whole tree: a crashed engine may have left grandchildren.
                let _ = running.job.terminate();
                let _ = timeout(config.stop_grace, running.child.wait()).await;
                shared.set_endpoint(None);
                shared.set_job(None);
                log.record(&format_engine_lifecycle_line(
                    "engine_exit",
                    &[
                        ("attempt", attempt.to_string()),
                        ("exit_code", exit_code.to_string()),
                        ("stop_requested", stop.borrow().to_string()),
                    ],
                ));

                if *stop.borrow() {
                    shared.set_status(EngineStatus::Stopped);
                    break;
                }

                attempt += 1;
                let reason = format!("engine exited unexpectedly (exit code {exit_code})");
                if attempt > config.restart.max_restarts {
                    log.record(&format_engine_lifecycle_line(
                        "engine_failed",
                        &[
                            ("attempts", attempt.to_string()),
                            ("class", "exited_unexpectedly".to_string()),
                            ("exit_code", exit_code.to_string()),
                        ],
                    ));
                    shared.set_status(EngineStatus::Failed {
                        attempts: attempt,
                        error: reason,
                    });
                    break;
                }
                log.record(&format_engine_lifecycle_line(
                    "engine_restart",
                    &[
                        ("attempt", attempt.to_string()),
                        (
                            "delay_ms",
                            u64::try_from(delay.as_millis())
                                .unwrap_or(u64::MAX)
                                .to_string(),
                        ),
                        ("reason", "exited_unexpectedly".to_string()),
                    ],
                ));
                shared.set_status(EngineStatus::Restarting {
                    attempt,
                    delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    reason,
                });
                if !sleep_or_stop(&mut stop, delay).await {
                    shared.set_status(EngineStatus::Stopped);
                    break;
                }
                delay = (delay * 2).min(config.restart.max_delay);
            }
            Err(error) => {
                attempt += 1;
                let class = supervisor_error_class(&error);
                log.record(&format_engine_lifecycle_line(
                    "engine_start_failed",
                    &[
                        ("attempt", attempt.to_string()),
                        ("class", class.to_string()),
                    ],
                ));
                let reason = error.to_string();
                if attempt > config.restart.max_restarts {
                    log.record(&format_engine_lifecycle_line(
                        "engine_failed",
                        &[
                            ("attempts", attempt.to_string()),
                            ("class", class.to_string()),
                        ],
                    ));
                    shared.set_status(EngineStatus::Failed {
                        attempts: attempt,
                        error: reason,
                    });
                    break;
                }
                log.record(&format_engine_lifecycle_line(
                    "engine_restart",
                    &[
                        ("attempt", attempt.to_string()),
                        (
                            "delay_ms",
                            u64::try_from(delay.as_millis())
                                .unwrap_or(u64::MAX)
                                .to_string(),
                        ),
                        ("reason", class.to_string()),
                    ],
                ));
                shared.set_status(EngineStatus::Restarting {
                    attempt,
                    delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    reason,
                });
                if !sleep_or_stop(&mut stop, delay).await {
                    shared.set_status(EngineStatus::Stopped);
                    break;
                }
                delay = (delay * 2).min(config.restart.max_delay);
            }
        }
    }
    shared.set_endpoint(None);
    shared.set_job(None);
    log.record(&format_engine_lifecycle_line("engine_stopped", &[]));
}

/// Sleeps for `delay`, returning `false` if a stop was requested instead.
async fn sleep_or_stop(stop: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    if delay.is_zero() {
        return !*stop.borrow();
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => !*stop.borrow(),
        _ = stop.changed() => false,
    }
}

/// Maximum bytes read from the engine's pipes per read (a line longer than this is
/// forwarded as several bounded records instead of being buffered without limit).
#[cfg(windows)]
const ENGINE_OUTPUT_CHUNK_BYTES: usize = 4 * 1024;

/// Forwards one engine stdio stream to the redacted sink with a shared line budget (C17).
///
/// The reader is deliberately not awaited: it ends when the pipe closes (child exit or
/// teardown), and it can never fail the supervisor. Memory per read is bounded by
/// `ENGINE_OUTPUT_CHUNK_BYTES`; the persisted line is bounded by the log module.
#[cfg(windows)]
fn spawn_engine_output_reader<R>(
    reader: R,
    stream_name: &'static str,
    sink: Arc<dyn EngineLogSink>,
    forwarded: Arc<AtomicUsize>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
        let mut reader = BufReader::new(reader);
        let mut chunk = Vec::with_capacity(1024);
        loop {
            chunk.clear();
            let mut limited = (&mut reader).take(ENGINE_OUTPUT_CHUNK_BYTES as u64);
            match limited.read_until(b'\n', &mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&chunk);
                    let trimmed = text.trim_end_matches(['\r', '\n']);
                    if trimmed.trim().is_empty() {
                        continue;
                    }
                    let index = forwarded.fetch_add(1, Ordering::Relaxed) + 1;
                    if index <= crate::log::ENGINE_OUTPUT_LINE_BUDGET {
                        sink.record(&format_engine_output_line(stream_name, trimmed));
                    } else if index == crate::log::ENGINE_OUTPUT_LINE_BUDGET + 1 {
                        // One marker, then silence: the sink's rotation cap still applies.
                        sink.record(&format_engine_output_truncated_line(
                            crate::log::ENGINE_OUTPUT_LINE_BUDGET,
                        ));
                    }
                }
            }
        }
    });
}

/// Spawns the engine, injects the handshake and verifies health once.
#[cfg(windows)]
async fn spawn_once(config: &SupervisorConfig) -> Result<RunningChild, SupervisorError> {
    use std::process::Stdio;

    // 1. Pick a free loopback port. The listener is dropped before the child binds it;
    //    if another process steals it in between, the health check fails and the
    //    restart uses a new port. The race is documented as a residual risk.
    let listener = tokio::net::TcpListener::bind((LOOPBACK_HOST, 0))
        .await
        .map_err(|error| SupervisorError::Spawn(error.kind()))?;
    let port = listener
        .local_addr()
        .map_err(|error| SupervisorError::Spawn(error.kind()))?
        .port();
    drop(listener);
    if port == 0 {
        return Err(SupervisorError::Spawn(ErrorKind::AddrNotAvailable));
    }
    let endpoint = LoopbackEndpoint::new(port)
        .map_err(|_| SupervisorError::Config(ConfigError::InvalidPort))?;

    // 2. Render and validate the in-memory engine config.
    let mut engine_config = EngineConfig::new(port)?.with_streams(config.streams.clone());
    if let Some(origin) = &config.app_origin {
        engine_config = engine_config.with_app_origin(origin.clone())?;
    }
    if let Some(account) = &config.xiaomi_account {
        // `Clone` shares the zeroizing Secret behind an `Arc`; no plaintext copy is made.
        engine_config = engine_config.with_xiaomi_account_value(account.clone());
    }
    if let Some(ffmpeg) = &config.ffmpeg_bin {
        engine_config = engine_config.with_ffmpeg_bin(ffmpeg.clone())?;
    }
    let yaml = engine_config.render_validated_yaml()?;

    // 3. Create the job object *before* the child so assignment happens while the
    //    child cannot run any code.
    let job = Arc::new(JobHandle::create()?);

    // 4. Spawn suspended, with stdin as an anonymous pipe and stdout/stderr captured by
    //    bounded, redacted readers (C17). Before C17 these were `Stdio::null()`, so a
    //    release build (no console) lost every engine-side diagnostic.
    let mut command = Command::new(&config.binary_path);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(CHILD_CREATION_FLAGS);
    if let Some(dir) = &config.working_dir {
        command.current_dir(dir);
    }
    let mut child = command
        .spawn()
        .map_err(|error| SupervisorError::Spawn(error.kind()))?;
    let pid = child.id().ok_or(SupervisorError::Spawn(ErrorKind::Other))?;

    // Capture the child's own output before anything can block on the pipes. One shared
    // line budget covers both streams: a chatty engine is cut off at
    // `ENGINE_OUTPUT_LINE_BUDGET` forwarded lines, and one truncation marker is recorded.
    let forwarded = Arc::new(AtomicUsize::new(0));
    if let Some(stdout) = child.stdout.take() {
        spawn_engine_output_reader(
            stdout,
            "stdout",
            Arc::clone(&config.log_sink),
            Arc::clone(&forwarded),
        );
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_engine_output_reader(stderr, "stderr", Arc::clone(&config.log_sink), forwarded);
    }

    // 5. Assign the suspended child to the job, then resume it. Fail closed: a child we
    //    cannot contain is never allowed to run.
    let Some(process_handle) = child.raw_handle() else {
        abort_child(&mut child, &job, config.stop_grace).await;
        return Err(SupervisorError::Spawn(ErrorKind::Other));
    };
    let assign_result = job.assign(process_handle as isize);
    if let Err(error) = assign_result {
        abort_child(&mut child, &job, config.stop_grace).await;
        return Err(SupervisorError::Job(error));
    }
    if let Err(error) = resume_primary_thread(pid) {
        abort_child(&mut child, &job, config.stop_grace).await;
        return Err(SupervisorError::Job(error));
    }

    // 6. Handshake: session key + YAML on stdin, then close the pipe (EOF).
    let Some(mut stdin) = child.stdin.take() else {
        abort_child(&mut child, &job, config.stop_grace).await;
        return Err(SupervisorError::Spawn(ErrorKind::BrokenPipe));
    };
    let frame = pipe::encode_handshake(&config.session_key, yaml.as_bytes())?;
    let write_result = timeout(config.startup_timeout, async {
        stdin
            .write_all(&frame)
            .await
            .map_err(|error| SupervisorError::Spawn(error.kind()))?;
        stdin
            .shutdown()
            .await
            .map_err(|error| SupervisorError::Spawn(error.kind()))?;
        Ok::<(), SupervisorError>(())
    })
    .await;
    drop(stdin);
    match write_result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            abort_child(&mut child, &job, config.stop_grace).await;
            return Err(error);
        }
        Err(_) => {
            abort_child(&mut child, &job, config.stop_grace).await;
            return Err(SupervisorError::StartupTimeout);
        }
    }

    // 7. Health check with the session key.
    //
    // The port was selected by binding and immediately dropping a loopback listener.
    // While the child is starting there is a short window in which nothing listens
    // yet (and Windows may drop the first SYN for a port that was just released), so
    // the health check is retried with fresh connections until the startup deadline
    // instead of relying on a single attempt. A server answer that is *not* 200 is
    // fatal immediately: that is a protocol/auth failure, not a startup race.
    let client = HttpClient::new_session(
        endpoint.clone(),
        Arc::clone(&config.session_key),
        config.http_timeouts,
    );
    let deadline = Instant::now() + config.startup_timeout;
    let mut last_error;
    loop {
        // A child that died during startup can never become healthy: surface the failure
        // immediately instead of burning the whole startup budget.
        if let Ok(Some(status)) = child.try_wait() {
            let exit_code = status.code().unwrap_or(-1);
            abort_child(&mut child, &job, config.stop_grace).await;
            return Err(SupervisorError::ExitedDuringStartup { exit_code });
        }
        match client.get(HEALTH_PATH).await {
            Ok(response) if response.status == 200 => break,
            Ok(response) => {
                abort_child(&mut child, &job, config.stop_grace).await;
                return Err(SupervisorError::Health(HttpClientError::Status(
                    response.status,
                )));
            }
            Err(error) => {
                if !is_retryable_startup_error(&error) {
                    abort_child(&mut child, &job, config.stop_grace).await;
                    return Err(SupervisorError::Health(error));
                }
                last_error = SupervisorError::Health(error);
            }
        }
        if Instant::now() >= deadline {
            abort_child(&mut child, &job, config.stop_grace).await;
            return Err(last_error);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    Ok(RunningChild {
        child,
        job,
        endpoint,
        pid,
    })
}

#[cfg(not(windows))]
async fn spawn_once(_config: &SupervisorConfig) -> Result<RunningChild, SupervisorError> {
    Err(SupervisorError::Unsupported)
}

/// Startup-time client errors that another attempt can fix while the child binds.
fn is_retryable_startup_error(error: &HttpClientError) -> bool {
    matches!(
        error,
        HttpClientError::Connect(_)
            | HttpClientError::Io(_)
            | HttpClientError::Timeout
            | HttpClientError::Protocol
    )
}

/// Kills a child and its tree after a failed startup step (fail closed).
async fn abort_child(child: &mut Child, job: &JobHandle, grace: Duration) {
    let _ = job.terminate();
    let _ = child.start_kill();
    let _ = timeout(grace, child.wait()).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use camdeck_security::SecretBytes;

    #[test]
    fn supervisor_config_debug_never_prints_the_pass_token() {
        // C16-R1-03: SupervisorConfig derives Debug; the account wrapper must redact.
        // C16b: the token can only arrive as a zeroizing `SecretBytes`, never a `String`.
        let secret_text = "V1:supervisor-config-secret";
        let secret = Arc::new(SecretBytes::from_utf8(secret_text).expect("secret"));
        let key = Arc::new(SessionKey::generate().expect("key"));
        let config = SupervisorConfig::new(
            PathBuf::from(if cfg!(windows) {
                r"C:\tmp\engine.exe"
            } else {
                "/tmp/engine"
            }),
            key,
        )
        .expect("config")
        .with_xiaomi_secret("12345", secret)
        .expect("account");
        let debug = format!("{config:?}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains(secret_text), "{debug}");
    }

    #[test]
    fn restart_backoff_is_bounded_and_monotonic() {
        let policy = RestartPolicy {
            max_restarts: 5,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(350),
        };
        assert_eq!(policy.delay_for(0), Duration::ZERO);
        assert_eq!(policy.delay_for(1), Duration::from_millis(100));
        assert_eq!(policy.delay_for(2), Duration::from_millis(200));
        assert_eq!(policy.delay_for(3), Duration::from_millis(350));
        assert_eq!(policy.delay_for(4), Duration::from_millis(350));
        assert_eq!(policy.delay_for(100), Duration::from_millis(350));
    }

    #[test]
    fn config_rejects_relative_paths_and_accepts_absolute_ones() {
        let key = Arc::new(SessionKey::generate().expect("csprng"));
        assert_eq!(
            SupervisorConfig::new("camdeck-engine.exe", Arc::clone(&key)).unwrap_err(),
            SupervisorError::RelativeBinaryPath
        );
        assert_eq!(
            SupervisorConfig::new("./bin/engine.exe", Arc::clone(&key)).unwrap_err(),
            SupervisorError::RelativeBinaryPath
        );
        #[cfg(windows)]
        {
            let absolute = PathBuf::from(r"C:\Program Files\CamDeck\engine.exe");
            assert!(SupervisorConfig::new(absolute, Arc::clone(&key)).is_ok());
            let with_parent = PathBuf::from(r"C:\Program Files\..\engine.exe");
            assert_eq!(
                SupervisorConfig::new(with_parent, Arc::clone(&key)).unwrap_err(),
                SupervisorError::InvalidBinaryPath
            );
        }
        let config = SupervisorConfig::new(
            PathBuf::from(if cfg!(windows) {
                r"C:\tmp\engine.exe"
            } else {
                "/tmp/engine"
            }),
            key,
        )
        .expect("valid config");
        assert_eq!(
            config.clone().with_working_dir("relative/dir").unwrap_err(),
            SupervisorError::RelativeWorkingDirectory
        );
    }

    #[test]
    fn start_budget_covers_attempts_and_backoff() {
        let key = Arc::new(SessionKey::generate().expect("csprng"));
        let config = SupervisorConfig::new(
            PathBuf::from(if cfg!(windows) {
                r"C:\tmp\engine.exe"
            } else {
                "/tmp/engine"
            }),
            key,
        )
        .expect("valid config")
        .with_restart_policy(RestartPolicy {
            max_restarts: 3,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(40),
        })
        .with_startup_timeout(Duration::from_millis(100));
        // 4 attempts * 100ms + backoff (10 + 20 + 40) + 2s slack.
        assert!(config.start_budget() >= Duration::from_millis(470));
        assert!(config.start_budget() <= Duration::from_secs(5));
    }

    #[test]
    fn status_helpers() {
        let running = EngineStatus::Running {
            pid: 42,
            port: 4711,
            attempt: 0,
        };
        assert!(running.is_running());
        assert!(running.error_message().is_none());
        let failed = EngineStatus::Failed {
            attempts: 4,
            error: "engine exited unexpectedly (exit code 70)".to_string(),
        };
        assert!(!failed.is_running());
        assert!(failed.error_message().is_some());
    }
}
