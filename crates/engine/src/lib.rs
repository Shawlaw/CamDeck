//! Engine sidecar supervision for CamDeck Fork.
//!
//! The engine is a separate process (go2rtc plus the CamDeck patch). This crate owns
//! the *supervisor* side of the boundary that task C05 freezes:
//!
//! - [`config`] renders the loopback-only engine configuration **in memory** and
//!   re-validates it before use;
//! - [`client`] is the strict, loopback-only, session-authenticated control-API client;
//! - [`job`] implements Windows Job Object containment (kill-on-close) with a race-free
//!   `CREATE_SUSPENDED` hand-off, and liveness diagnostics;
//! - [`supervisor`] spawns the child, injects the handshake over the inherited stdin
//!   pipe, health-checks it, restarts it with bounded exponential backoff and tears the
//!   whole process tree down on stop, crash, restart and `Drop`.
//!
//! Secrets are *not* defined here: the session key, the capability tokens and the
//! pipe protocol live in `camdeck-security`, which this crate consumes. The engine side
//! of the pipe contract will be implemented in Go by C10; until then
//! `camdeck-mock-sidecar` (a binary in this crate, never shipped) is the executable
//! reference implementation and the lifecycle tests run against it.
//!
//! # Platform support
//!
//! Full supervision is implemented for Windows (`cfg(windows)`) and exercised by real
//! process tests. On other platforms [`LocalEngineSupervisor::start`] fails closed with
//! [`SupervisorError::Unsupported`] instead of running an uncontained child; macOS
//! process-tree cleanup and runtime evidence are explicitly BLOCKED (see
//! `docs/security/credentials.md`).
//!
//! # Invariants proven by the test suite
//!
//! | Invariant | Test |
//! |---|---|
//! | session key + config arrive only over stdin; argv/env/tempdir never contain them | `lifecycle::no_secret_in_argv_env_or_workdir` |
//! | control API authenticates; wrong/absent key is rejected | `lifecycle::wrong_and_absent_session_key_are_rejected` |
//! | crash is detected, restart stays within budget, old tree is killed | `lifecycle::crash_is_detected_and_restarted_without_orphans` |
//! | dropping the supervisor kills the child **and** grandchild | `lifecycle::drop_kills_child_tree` |
//! | non-loopback endpoints/config are rejected | `lifecycle::non_loopback_is_rejected` |
//! | capability tokens: valid / expired / wrong scope / tampered | `lifecycle::capability_tokens_are_scoped_and_expire` |
//! | normal lifecycle: start → health → authenticated request → stop | `lifecycle::start_health_authenticated_request_stop` |

#![deny(missing_docs)]
#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod client;
pub mod codec;
pub mod config;
pub mod job;
pub mod log;
pub mod stream;
pub mod supervisor;

pub use client::{
    HttpClient, HttpClientError, HttpResponse, HttpTimeouts, LoopbackEndpoint, LoopbackHost,
    MAX_RESPONSE_BODY_BYTES, MAX_RESPONSE_HEAD_BYTES, ResponseHead, parse_response_head,
    validate_request_path,
};
pub use codec::{
    CodecFamily, CodecProbeError, DEFAULT_MSE_MIME, MAX_CODECS_BYTES, MAX_CONTENT_TYPE_BYTES,
    PROBE_TIMEOUT, StreamCodec, parse_mp4_content_type, probe_stream_codec,
};
pub use config::{
    ConfigError, EngineConfig, LOOPBACK_HOST, StreamRegistration, validate_app_origin,
    validate_yaml,
};
#[cfg(windows)]
pub use job::process_alive;
pub use job::{CHILD_CREATION_FLAGS, JobError};
pub use log::{
    ENGINE_OUTPUT_LINE_BUDGET, EngineLogSink, MAX_ENGINE_LOG_LINE_CHARS, NoEngineLog,
    format_engine_lifecycle_line, format_engine_output_line, redact_and_bound,
    supervisor_error_class,
};
pub use stream::{MAX_STREAM_CHUNK_BYTES, MediaStream, STREAM_READ_BUFFER_BYTES, StreamError};
pub use supervisor::{
    DEFAULT_STARTUP_TIMEOUT, DEFAULT_STOP_GRACE, EngineStatus, EngineSupervisor, HEALTH_PATH,
    LocalEngineSupervisor, RestartPolicy, SupervisorConfig, SupervisorError,
};
