//! Engine lifecycle: the real C05/C10 supervisor plus the typed status the UI polls.
//!
//! C07 only needed a status seam; C08 starts the real engine. [`SupervisorEngine`] owns a
//! [`camdeck_engine::LocalEngineSupervisor`] (Windows Job Object containment, inherited
//! `CAMDECK-PIPE/1` stdin handshake, bounded restarts) and renders the in-memory YAML
//! with:
//!
//! * `api.listen = 127.0.0.1:<ephemeral>` and **`api.origin` = the exact loopback app
//!   origin** (ADR-0004 §3.8.2 — without it the C10 engine installs no exact-origin CORS);
//! * `rtsp.listen = ""` and `webrtc.listen = ""` with `candidates: []` (no STUN/TURN);
//! * the stream ids the Rust core registered (loopback RTSP sources only);
//! * an absolute `ffmpeg.bin` when a snapshot path is available (C10 §9.3).
//!
//! A small monitor thread watches the supervisor and updates the shared *current engine
//! origin* used by the asset server's CSP, and notifies the player so it can emit
//! `engine-status` / per-tile `Close` directives. The engine port changes on restart, so
//! the CSP must be regenerated per response — see [`crate::server::SharedEngineOrigin`].
//!
//! [`UnintegratedEngine`] and [`MockEngine`] remain for the `mock-backend` UI build and
//! the C07 tests; neither pretends a real engine is running.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use camdeck_engine::{
    EngineStatus as SupervisorState, EngineSupervisor, LocalEngineSupervisor, RestartPolicy,
    StreamRegistration, SupervisorConfig,
};
use camdeck_security::SecretBytes;
use camdeck_security::SessionKey;

use crate::ipc::types::{
    Component, EngineReason, EngineState, EngineStatus, IpcError, IpcResult, UnavailableReason,
};

/// Account material the engine needs for its native `xiaomi:` source.
///
/// The pass token is shared as an [`Arc<SecretBytes>`] (redacted `Debug`, zeroized on drop)
/// and is only ever rendered into the in-memory engine YAML on the inherited pipe.
#[derive(Clone)]
pub struct EngineAccountConfig {
    /// Numeric Xiaomi account id.
    pub user_id: String,
    /// Account pass token.
    pub pass_token: Arc<SecretBytes>,
}

impl std::fmt::Debug for EngineAccountConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineAccountConfig")
            .field("user_id", &"<redacted>")
            .field("pass_token", &"<redacted>")
            .finish()
    }
}

/// Minimal engine lifecycle surface consumed by the desktop shell (status + shutdown).
pub trait EngineLifecycle: Send + Sync {
    /// Current engine status (never blocks on the engine itself).
    fn status(&self) -> EngineStatus;
    /// Release the engine and every child process. Idempotent; called on window close
    /// and on application exit.
    fn shutdown(&self) -> IpcResult<()>;
}

/// Extended lifecycle surface used by the C08 command inventory.
pub trait EngineControl: EngineLifecycle {
    /// Starts the engine (idempotent: an already-running engine is returned as-is).
    fn start(&self) -> IpcResult<EngineStatus>;
    /// Stops the engine and every child process.
    fn stop(&self) -> IpcResult<EngineStatus>;
    /// The exact loopback engine origin (`http://127.0.0.1:<port>`) when running.
    fn origin(&self) -> Option<String>;
    /// The session key used to mint per-stream capabilities. Never leaves this process.
    fn session_key(&self) -> Option<Arc<SessionKey>>;
    /// Registers the streams the core owns (must be called before start).
    fn set_streams(&self, streams: Vec<StreamRegistration>) -> IpcResult<()>;
    /// Installs the signed-in account (pass token + Xiaomi stream registrations) or clears
    /// it. Takes effect on the next engine start (the caller restarts the engine: the
    /// in-memory YAML is only delivered at spawn).
    fn configure_account(
        &self,
        account: Option<EngineAccountConfig>,
        streams: Vec<StreamRegistration>,
    ) -> IpcResult<()>;

    /// Whether this implementation is a real supervisor that can mint playback
    /// capabilities once started.
    ///
    /// This is a **structural** property of the concrete type, not a runtime observation:
    /// the answer must not depend on whether the engine happens to be running (its origin is
    /// `None` until [`EngineControl::start`]) and it must never be controlled by an
    /// environment variable. The player seam uses it to choose the real player before the
    /// engine is started; keying that choice off `origin()/session_key()` installed the
    /// unintegrated placeholder permanently in release builds (C16f).
    fn supports_playback(&self) -> bool;
}

/// Release-build placeholder: no engine is started by this implementation.
#[derive(Debug, Default)]
pub struct UnintegratedEngine {
    stopped: Mutex<bool>,
}

impl UnintegratedEngine {
    /// Creates the placeholder.
    pub fn new() -> Self {
        Self::default()
    }
}

impl EngineLifecycle for UnintegratedEngine {
    fn status(&self) -> EngineStatus {
        let stopped = *self.stopped.lock().expect("engine state lock");
        if stopped {
            EngineStatus {
                state: EngineState::Stopped,
                reason: Some(EngineReason::NotStarted),
                port: None,
            }
        } else {
            EngineStatus {
                state: EngineState::Unavailable,
                reason: Some(EngineReason::SupervisorNotIntegrated),
                port: None,
            }
        }
    }

    fn shutdown(&self) -> IpcResult<()> {
        *self.stopped.lock().expect("engine state lock") = true;
        Ok(())
    }
}

impl EngineControl for UnintegratedEngine {
    fn start(&self) -> IpcResult<EngineStatus> {
        Err(supervisor_unavailable())
    }

    fn stop(&self) -> IpcResult<EngineStatus> {
        self.shutdown()?;
        Ok(self.status())
    }

    fn origin(&self) -> Option<String> {
        None
    }

    fn session_key(&self) -> Option<Arc<SessionKey>> {
        None
    }

    fn set_streams(&self, _streams: Vec<StreamRegistration>) -> IpcResult<()> {
        Err(supervisor_unavailable())
    }

    fn configure_account(
        &self,
        _account: Option<EngineAccountConfig>,
        _streams: Vec<StreamRegistration>,
    ) -> IpcResult<()> {
        Err(supervisor_unavailable())
    }

    fn supports_playback(&self) -> bool {
        false
    }
}

/// Mock engine used by the `mock-backend` build so the UI can render both the neutral
/// and the failure banner. The port is synthetic and is never dialed by the UI.
pub struct MockEngine {
    scenario: MockEngineScenario,
    stopped: Mutex<bool>,
    configured: Mutex<Option<EngineAccountConfig>>,
    streams: Mutex<Vec<String>>,
}

/// Scenario for the mock engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockEngineScenario {
    /// Ready, synthetic port.
    Ready,
    /// Unreachable (failure banner + retry path).
    Down,
}

impl MockEngine {
    /// Creates the mock engine for one scenario.
    pub fn new(scenario: MockEngineScenario) -> Self {
        Self {
            scenario,
            stopped: Mutex::new(false),
            configured: Mutex::new(None),
            streams: Mutex::new(Vec::new()),
        }
    }

    /// Number of streams configured for the next start (tests).
    pub fn configured_stream_count(&self) -> usize {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Whether an account is configured for the next start (tests).
    pub fn has_configured_account(&self) -> bool {
        self.configured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }
}

/// Synthetic port reported by the mock engine. Documented as synthetic; never dialed.
pub const MOCK_ENGINE_PORT: u16 = 39201;

impl EngineLifecycle for MockEngine {
    fn status(&self) -> EngineStatus {
        if *self.stopped.lock().expect("engine state lock") {
            return EngineStatus {
                state: EngineState::Stopped,
                reason: Some(EngineReason::NotStarted),
                port: None,
            };
        }
        match self.scenario {
            MockEngineScenario::Ready => EngineStatus {
                state: EngineState::Ready,
                reason: None,
                port: Some(MOCK_ENGINE_PORT),
            },
            MockEngineScenario::Down => EngineStatus {
                state: EngineState::Error,
                reason: Some(EngineReason::Unreachable),
                port: None,
            },
        }
    }

    fn shutdown(&self) -> IpcResult<()> {
        *self.stopped.lock().expect("engine state lock") = true;
        Ok(())
    }
}

impl EngineControl for MockEngine {
    fn start(&self) -> IpcResult<EngineStatus> {
        Ok(self.status())
    }

    fn stop(&self) -> IpcResult<EngineStatus> {
        self.shutdown()?;
        Ok(self.status())
    }

    fn origin(&self) -> Option<String> {
        match self.status().state {
            EngineState::Ready => Some(format!("http://127.0.0.1:{MOCK_ENGINE_PORT}")),
            _ => None,
        }
    }

    fn session_key(&self) -> Option<Arc<SessionKey>> {
        None
    }

    fn set_streams(&self, _streams: Vec<StreamRegistration>) -> IpcResult<()> {
        Ok(())
    }

    fn configure_account(
        &self,
        account: Option<EngineAccountConfig>,
        streams: Vec<StreamRegistration>,
    ) -> IpcResult<()> {
        *self
            .configured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = account;
        *self
            .streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            streams.iter().map(|s| s.stream_id().to_string()).collect();
        Ok(())
    }

    fn supports_playback(&self) -> bool {
        // The mock engine has no session key: capability minting is the mock player's job.
        false
    }
}

/// Placeholder used when a command asks the engine supervisor something it does not own.
pub fn not_integrated() -> IpcError {
    IpcError::unavailable(
        Component::EngineSupervisor,
        UnavailableReason::NotIntegrated,
    )
}

fn supervisor_unavailable() -> IpcError {
    IpcError::unavailable(
        Component::EngineSupervisor,
        UnavailableReason::NotIntegrated,
    )
}

fn map_status(state: &SupervisorState) -> EngineStatus {
    match state {
        SupervisorState::Running { port, .. } => EngineStatus {
            state: EngineState::Ready,
            reason: None,
            port: Some(*port),
        },
        SupervisorState::Starting { .. } | SupervisorState::Restarting { .. } => EngineStatus {
            state: EngineState::Starting,
            reason: None,
            port: None,
        },
        SupervisorState::Failed { .. } => EngineStatus {
            state: EngineState::Error,
            reason: Some(EngineReason::Unreachable),
            port: None,
        },
        SupervisorState::Stopped => EngineStatus {
            state: EngineState::Stopped,
            reason: Some(EngineReason::NotStarted),
            port: None,
        },
    }
}

/// Launch configuration for the real supervisor.
#[derive(Debug, Clone)]
pub struct EngineLaunchConfig {
    /// Absolute engine binary path (never resolved through PATH).
    pub binary_path: std::path::PathBuf,
    /// Exact loopback app origin pinned as the engine CORS origin.
    pub app_origin: String,
    /// Streams the core registers with the engine.
    pub streams: Vec<StreamRegistration>,
    /// Absolute ffmpeg binary for the snapshot helper (optional; snapshots fail closed
    /// without it).
    pub ffmpeg_bin: Option<std::path::PathBuf>,
    /// Working directory for the child process (optional, absolute).
    pub work_dir: Option<std::path::PathBuf>,
}

/// Real engine supervisor behind the shell seams.
pub struct SupervisorEngine {
    config: Mutex<EngineLaunchConfig>,
    account: Mutex<Option<EngineAccountConfig>>,
    runtime: tokio::runtime::Runtime,
    supervisor: Mutex<Option<LocalEngineSupervisor>>,
    session_key: Mutex<Option<Arc<SessionKey>>>,
    origin: Mutex<Option<String>>,
    /// C17: redacted sink for this engine's lifecycle lines and captured stdout/stderr.
    log_sink: Mutex<Option<Arc<dyn camdeck_engine::EngineLogSink>>>,
}

impl SupervisorEngine {
    /// Creates the service; nothing is spawned until [`EngineControl::start`].
    pub fn new(config: EngineLaunchConfig) -> Result<Self, IpcError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|_| IpcError::Internal {
                reason: "engine_runtime".to_string(),
            })?;
        Ok(Self {
            config: Mutex::new(config),
            account: Mutex::new(None),
            runtime,
            supervisor: Mutex::new(None),
            session_key: Mutex::new(None),
            origin: Mutex::new(None),
            log_sink: Mutex::new(None),
        })
    }

    /// Installs the redacted engine log sink (C17).
    ///
    /// Without it the supervisor discards the engine's lifecycle lines and the child's
    /// stdout/stderr (a release build has no console, so those were lost entirely). The
    /// shell installs the rotated `player-diagnostics.log` sink here.
    pub fn with_log_sink(self, sink: Arc<dyn camdeck_engine::EngineLogSink>) -> Self {
        *self.log_sink.lock().expect("engine log sink lock") = Some(sink);
        self
    }

    /// The current engine origin, updated on every status observation.
    pub fn refresh_origin(&self) -> Option<String> {
        let status = self.status();
        let origin = status.port.map(|port| format!("http://127.0.0.1:{port}"));
        *self.origin.lock().expect("engine origin lock") = origin.clone();
        origin
    }

    fn build_supervisor(&self) -> Result<LocalEngineSupervisor, IpcError> {
        let config = self.config.lock().expect("engine config lock").clone();
        let account = self
            .account
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let key = Arc::new(SessionKey::generate().map_err(|_| IpcError::Internal {
            reason: "engine_session_key".to_string(),
        })?);
        let mut supervisor_config =
            SupervisorConfig::new(config.binary_path.clone(), Arc::clone(&key)).map_err(|_| {
                IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
            })?;
        supervisor_config = supervisor_config
            .with_app_origin(config.app_origin.clone())
            .map_err(|_| {
                IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
            })?
            .with_streams(config.streams.clone())
            .with_restart_policy(RestartPolicy {
                max_restarts: 3,
                base_delay: Duration::from_millis(300),
                max_delay: Duration::from_secs(2),
            });
        if let Some(account) = &account {
            // Pass the zeroizing Secret itself: the supervisor stores it in a redacted
            // wrapper and only borrows it for the in-memory YAML on the inherited pipe.
            supervisor_config = supervisor_config
                .with_xiaomi_secret(
                    account.user_id.clone(),
                    std::sync::Arc::clone(&account.pass_token),
                )
                .map_err(|_| IpcError::Internal {
                    reason: "engine_account_config".to_string(),
                })?;
        }
        if let Some(ffmpeg) = &config.ffmpeg_bin {
            supervisor_config =
                supervisor_config
                    .with_ffmpeg_bin(ffmpeg.clone())
                    .map_err(|_| IpcError::Internal {
                        reason: "engine_ffmpeg".to_string(),
                    })?;
        }
        if let Some(dir) = &config.work_dir {
            supervisor_config = supervisor_config
                .with_working_dir(dir.clone())
                .map_err(|_| IpcError::Internal {
                    reason: "engine_workdir".to_string(),
                })?;
        }
        // C17: engine lifecycle lines and the child's captured stdout/stderr go through the
        // redacted file sink (a release build has no console to show them on).
        if let Some(sink) = self.log_sink.lock().expect("engine log sink lock").clone() {
            supervisor_config = supervisor_config.with_log_sink(sink);
        }
        *self.session_key.lock().expect("engine key lock") = Some(Arc::clone(&key));
        Ok(LocalEngineSupervisor::new(supervisor_config))
    }
}

impl EngineLifecycle for SupervisorEngine {
    fn status(&self) -> EngineStatus {
        let guard = self.supervisor.lock().expect("engine supervisor lock");
        match guard.as_ref() {
            Some(supervisor) => map_status(&supervisor.status()),
            None => EngineStatus {
                state: EngineState::Stopped,
                reason: Some(EngineReason::NotStarted),
                port: None,
            },
        }
    }

    fn shutdown(&self) -> IpcResult<()> {
        self.stop().map(|_| ())
    }
}

impl EngineControl for SupervisorEngine {
    fn start(&self) -> IpcResult<EngineStatus> {
        let mut guard = self.supervisor.lock().expect("engine supervisor lock");
        if let Some(supervisor) = guard.as_mut() {
            match supervisor.status() {
                SupervisorState::Running { .. }
                | SupervisorState::Starting { .. }
                | SupervisorState::Restarting { .. } => {
                    let status = map_status(&supervisor.status());
                    drop(guard);
                    self.refresh_origin();
                    return Ok(status);
                }
                _ => {}
            }
        }
        let mut supervisor = self.build_supervisor()?;
        let result = self.runtime.block_on(supervisor.start());
        match result {
            Ok(endpoint) => {
                *guard = Some(supervisor);
                *self.origin.lock().expect("engine origin lock") =
                    Some(format!("http://127.0.0.1:{}", endpoint.port()));
                Ok(EngineStatus {
                    state: EngineState::Ready,
                    reason: None,
                    port: Some(endpoint.port()),
                })
            }
            Err(error) => {
                // Fail closed: the supervisor is dropped (job object kills the tree). Keep
                // the source text out of the typed error; it is metadata only.
                let _ = error;
                *guard = None;
                *self.origin.lock().expect("engine origin lock") = None;
                Err(IpcError::unavailable(
                    Component::EngineSupervisor,
                    UnavailableReason::Unreachable,
                ))
            }
        }
    }

    fn stop(&self) -> IpcResult<EngineStatus> {
        let mut guard = self.supervisor.lock().expect("engine supervisor lock");
        if let Some(mut supervisor) = guard.take() {
            let _ = self.runtime.block_on(supervisor.stop());
        }
        *self.origin.lock().expect("engine origin lock") = None;
        Ok(EngineStatus {
            state: EngineState::Stopped,
            reason: Some(EngineReason::NotStarted),
            port: None,
        })
    }

    fn origin(&self) -> Option<String> {
        // The watchdog restarts the engine internally (new ephemeral port), so the origin
        // must be derived from the current supervisor state, not cached at start().
        let status = self.status();
        let origin = status.port.map(|port| format!("http://127.0.0.1:{port}"));
        *self.origin.lock().expect("engine origin lock") = origin.clone();
        origin
    }

    fn session_key(&self) -> Option<Arc<SessionKey>> {
        self.session_key.lock().expect("engine key lock").clone()
    }

    fn set_streams(&self, streams: Vec<StreamRegistration>) -> IpcResult<()> {
        self.config.lock().expect("engine config lock").streams = streams;
        Ok(())
    }

    fn configure_account(
        &self,
        account: Option<EngineAccountConfig>,
        streams: Vec<StreamRegistration>,
    ) -> IpcResult<()> {
        *self
            .account
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = account;
        self.config.lock().expect("engine config lock").streams = streams;
        Ok(())
    }

    fn supports_playback(&self) -> bool {
        // A real supervisor mints the session key at start; that is structural, not a
        // function of whether the engine is currently running.
        true
    }
}

impl Drop for SupervisorEngine {
    fn drop(&mut self) {
        // `LocalEngineSupervisor::drop` kills the whole job; taking it here makes the
        // teardown order explicit on app exit.
        if let Ok(mut guard) = self.supervisor.lock() {
            guard.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_account_config_debug_never_prints_the_pass_token() {
        // C16-R1-03: the desktop-side account config also holds a Secret; Debug must redact.
        let secret = "V1:desktop-account-secret";
        let config = EngineAccountConfig {
            user_id: "12345".to_string(),
            pass_token: std::sync::Arc::new(
                camdeck_security::SecretBytes::from_utf8(secret).expect("secret"),
            ),
        };
        let debug = format!("{config:?}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains(secret), "{debug}");
        assert!(!debug.contains("12345"), "{debug}");
    }

    #[test]
    fn unintegrated_engine_is_honest_and_shuts_down() {
        let engine = UnintegratedEngine::new();
        assert_eq!(engine.status().state, EngineState::Unavailable);
        assert_eq!(
            engine.status().reason,
            Some(EngineReason::SupervisorNotIntegrated)
        );
        assert!(engine.start().is_err());
        engine.shutdown().expect("shutdown");
        assert_eq!(engine.status().state, EngineState::Stopped);
        // Idempotent second call.
        engine.shutdown().expect("shutdown twice");
    }

    #[test]
    fn mock_engine_reports_ready_or_down() {
        let ready = MockEngine::new(MockEngineScenario::Ready);
        assert_eq!(ready.status().state, EngineState::Ready);
        assert_eq!(ready.status().port, Some(MOCK_ENGINE_PORT));
        assert_eq!(ready.origin().as_deref(), Some("http://127.0.0.1:39201"));
        let down = MockEngine::new(MockEngineScenario::Down);
        assert_eq!(down.status().state, EngineState::Error);
        assert_eq!(down.status().reason, Some(EngineReason::Unreachable));
        down.shutdown().expect("shutdown");
        assert_eq!(down.status().state, EngineState::Stopped);
    }

    #[test]
    fn supervisor_engine_reports_stopped_before_start() {
        let engine = SupervisorEngine::new(EngineLaunchConfig {
            binary_path: std::path::PathBuf::from(if cfg!(windows) {
                r"C:\missing\engine.exe"
            } else {
                "/missing/engine"
            }),
            app_origin: "http://127.0.0.1:53000".to_string(),
            streams: Vec::new(),
            ffmpeg_bin: None,
            work_dir: None,
        })
        .expect("runtime");
        assert_eq!(engine.status().state, EngineState::Stopped);
        // A missing binary fails closed with a typed error and no process.
        assert!(engine.start().is_err());
        assert_eq!(engine.status().state, EngineState::Stopped);
    }
}
