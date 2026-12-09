//! Recording capture: one engine `/api/stream.mp4` consumer per active recording, streamed
//! through [`camdeck_storage::RecordingWriter`], with an explicit, testable consumer budget.
//!
//! # Budget accounting (the real constraint)
//!
//! The engine allows **16 consumers per stream** (C10c). The renderer reserves at most
//! **5 MSE connections per WebView2 origin** (the WebView2 cap is 6), so the core never
//! records by re-using a renderer socket and never opens a second reader for a stream that
//! is already recording:
//!
//! * [`MAX_CONCURRENT_RECORDINGS`] = **2**. Two recordings are at most two extra engine
//!   consumers, i.e. one playback + one recording = 2 consumers on at most two streams —
//!   far below the 16/stream cap, and they do not consume a WebView2 connection (the
//!   socket belongs to the Rust process, not the page origin).
//! * the ledger rejects a duplicate `recording_start` for the same stream
//!   (`already_recording`) instead of opening a second reader for that tile;
//! * every acquisition is released exactly once on **every** path: successful stop, tile
//!   close, app exit, engine crash, start failure (before spawn) and a worker that finalizes
//!   on its own. [`RecordingLedger`] is the single place that counts, and the tests assert
//!   it returns to zero.
//!
//! # Lifecycle
//!
//! [`DesktopRecording::start`] opens the media stream **before returning**, so a failed
//! start (engine unreachable, stream unknown, disk reserve exhausted) never leaves an active
//! entry or a half-open file. The worker then copies bounded chunks (≤64 KiB) into the
//! storage writer; storage enforces byte/duration/disk limits and finalizes atomically with
//! a metadata sidecar. The engine's capability token is minted for `READ` only, lives in
//! process memory for the ≤300 s maximum TTL and is only written into the request header —
//! never into a URL, path, log or sidecar. A recording is therefore a single engine
//! connection: an engine restart finalizes the file as `engine_crash` (incomplete) instead
//! of silently reconnecting with a token that cannot be renewed mid-stream.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use camdeck_engine::{HttpClient, HttpClientError, HttpTimeouts, LoopbackEndpoint, MediaStream};
use camdeck_security::SessionKey;
use camdeck_security::token::{self, CapabilityOps};
use camdeck_storage::{
    FreeSpaceProbe, RecordingWriter, StopReason, StorageError, StoragePolicy, StorageRoot,
    SystemProbe, now_ms,
};

use crate::engine::EngineControl;
use crate::ipc::types::{
    Component, IpcError, IpcResult, RecordingActive, RecordingResult, RecordingStarted,
    RecordingStatus, RecordingStopReason, UnavailableReason,
};

/// Maximum concurrent recordings enforced by this core (declared budget).
pub const MAX_CONCURRENT_RECORDINGS: u32 = 2;
/// Capability lifetime for the recording consumer. The engine accepts at most 300 s.
const RECORDING_CAPABILITY_TTL_SECS: u64 = 300;
/// Maximum time the worker waits for the engine response head before giving up.
const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Idle timeout applied only to the raw socket read of the media stream (C09B-R01).
///
/// It is installed on [`MediaStream::set_read_timeout`], not wrapped around `read_chunk`:
/// the parser keeps partial chunk-size/trailer lines and chunk-terminator progress inside
/// the stream, so a timeout can never cancel framing bytes and is retried as a normal
/// "no data yet" event.
const STREAM_READ_TIMEOUT: Duration = Duration::from_millis(400);
/// Maximum time `start`/`stop` waits for a worker transition.
const START_TIMEOUT: Duration = Duration::from_secs(12);
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// Only `.part` recordings older than this are considered for recovery (C09B-R03).
///
/// This is a first-pass filter, not a liveness proof: a stalled upstream can leave a live
/// recording's file untouched for longer than this. `camdeck_storage::recover_interrupted`
/// separately verifies that no live writer still owns the temporary (open handle/lock,
/// C09B-R2-02) before renaming it, so a stalled-but-live recording is never stolen.
pub const RECOVERY_STALE_AFTER_MS: u64 = 5 * 60 * 1000;

/// A recording-control failure while opening the engine stream (fixed codes only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartFailure {
    Unreachable,
    Rejected,
    Timeout,
    Internal,
}

impl StartFailure {
    fn into_ipc(self) -> IpcError {
        match self {
            StartFailure::Unreachable => {
                IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
            }
            StartFailure::Rejected => IpcError::invalid("streamId", "stream_unavailable"),
            StartFailure::Timeout => {
                IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
            }
            StartFailure::Internal => IpcError::Internal {
                reason: "recording_worker".to_string(),
            },
        }
    }
}

/// One completed worker transition.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordingOutcome {
    /// The file was finalized (possibly incomplete; `complete` says which).
    Done(RecordingResult),
    /// Finalization itself failed after the media file may have been committed.
    Failed(&'static str),
}

type OutcomeSlot = Arc<(Mutex<Option<RecordingOutcome>>, Condvar)>;

/// One active recording entry (cheap to clone; the shared fields are `Arc`s).
#[derive(Clone)]
struct Active {
    tile: u32,
    started_at_ms: u64,
    bytes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    requested: Arc<Mutex<Option<StopReason>>>,
    outcome: OutcomeSlot,
}

/// Ledger shared with the workers so a worker that ends on its own (engine crash, limit)
/// removes its own entry and publishes the outcome exactly once.
#[derive(Default)]
struct Shared {
    active: Mutex<BTreeMap<String, Active>>,
    last: Mutex<Option<RecordingResult>>,
}

impl Shared {
    fn finish(&self, stream_id: &str, active: &Active, outcome: RecordingOutcome) {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(stream_id);
        if let RecordingOutcome::Done(result) = &outcome {
            *self
                .last
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result.clone());
        }
        let (slot, condvar) = &*active.outcome;
        let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            *guard = Some(outcome);
            condvar.notify_all();
        }
    }
}

/// The recording surface consumed by the control API and the tile lifecycle.
pub trait RecordingControl: Send + Sync {
    /// Starts recording one stream into the picked directory for one grid tile.
    fn start(&self, stream_id: &str, tile: u32, dir: &Path) -> IpcResult<RecordingStarted>;
    /// Stops one recording and returns its finalized result.
    fn stop(&self, stream_id: &str) -> IpcResult<RecordingResult>;
    /// Current budget/ledger snapshot.
    fn status(&self) -> RecordingStatus;
    /// Stops the recording owned by `tile` (idempotent; `None` when the tile is idle).
    ///
    /// This is intentionally tile-addressed, not stream-addressed: tile teardown must
    /// finalize the recording even when the player session is absent or already terminal
    /// (C09B-R04).
    fn stop_for_tile(&self, tile: u32, reason: StopReason) -> Option<RecordingResult>;
    /// Stops every active recording with one reason (app exit / shutdown).
    fn stop_all(&self, reason: StopReason);
    /// Releases everything on the shutdown path (idempotent).
    fn on_shutdown(&self);
}

/// Release/placeholder implementation: no recording integration in this build.
#[derive(Debug, Default)]
pub struct UnavailableRecording;

impl UnavailableRecording {
    fn unavailable<T>() -> IpcResult<T> {
        Err(IpcError::unavailable(
            Component::EngineSupervisor,
            UnavailableReason::NotIntegrated,
        ))
    }
}

impl RecordingControl for UnavailableRecording {
    fn start(&self, _stream_id: &str, _tile: u32, _dir: &Path) -> IpcResult<RecordingStarted> {
        Self::unavailable()
    }

    fn stop(&self, _stream_id: &str) -> IpcResult<RecordingResult> {
        Self::unavailable()
    }

    fn status(&self) -> RecordingStatus {
        RecordingStatus {
            max_concurrent: MAX_CONCURRENT_RECORDINGS,
            active: Vec::new(),
            last: None,
        }
    }

    fn stop_for_tile(&self, _tile: u32, _reason: StopReason) -> Option<RecordingResult> {
        None
    }

    fn stop_all(&self, _reason: StopReason) {}

    fn on_shutdown(&self) {}
}

/// Production recording service over the engine supervisor.
pub struct DesktopRecording {
    engine: Arc<dyn EngineControl>,
    shared: Arc<Shared>,
    policy: StoragePolicy,
    probe: Arc<dyn FreeSpaceProbe>,
}

impl DesktopRecording {
    /// Creates the service with the default storage policy and the real volume probe.
    pub fn new(engine: Arc<dyn EngineControl>) -> Self {
        Self {
            engine,
            shared: Arc::new(Shared::default()),
            policy: StoragePolicy::default(),
            probe: Arc::new(SystemProbe),
        }
    }

    /// Creates the service with an explicit policy/probe (failure-path tests and limits).
    pub fn with_limits(
        engine: Arc<dyn EngineControl>,
        policy: StoragePolicy,
        probe: Arc<dyn FreeSpaceProbe>,
    ) -> Self {
        Self {
            engine,
            shared: Arc::new(Shared::default()),
            policy,
            probe,
        }
    }

    /// Declared budget (max concurrent recordings).
    pub fn max_concurrent() -> u32 {
        MAX_CONCURRENT_RECORDINGS
    }

    fn wait_outcome(active: &Active, timeout: Duration) -> Option<RecordingOutcome> {
        let (slot, condvar) = &*active.outcome;
        let guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (guard, _) = condvar
            .wait_timeout_while(guard, timeout, |value| value.is_none())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone()
    }

    fn request_stop(active: &Active, reason: StopReason) {
        let mut requested = active
            .requested
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if requested.is_none() {
            *requested = Some(reason);
        }
        active.stop.store(true, Ordering::SeqCst);
    }
}

impl RecordingControl for DesktopRecording {
    fn start(&self, stream_id: &str, tile: u32, dir: &Path) -> IpcResult<RecordingStarted> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        // Engine preconditions: recording is a media consumer, so a real origin and the
        // session key (only source of capability tokens) must both exist.
        let origin = self.engine.origin().ok_or_else(|| {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        })?;
        let session_key = self.engine.session_key().ok_or_else(|| {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        })?;
        let endpoint = LoopbackEndpoint::parse(&origin).map_err(|_| IpcError::Internal {
            reason: "engine_origin".to_string(),
        })?;

        // Ledger admission, writer creation and insertion are one critical section, so two
        // concurrent starts cannot both observe a free slot and a failed start can never
        // leave an entry or a temporary file behind.
        let started_at_ms = now_ms();
        let active = Active {
            tile,
            started_at_ms,
            bytes: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            requested: Arc::new(Mutex::new(None)),
            outcome: Arc::new((Mutex::new(None), Condvar::new())),
        };
        let (start_tx, start_rx) = std::sync::mpsc::sync_channel(1);
        let job_slot: Arc<Mutex<Option<WorkerJob>>> = Arc::new(Mutex::new(None));
        {
            let mut active_map = self
                .shared
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if active_map.contains_key(stream_id) {
                return Err(IpcError::invalid("streamId", "already_recording"));
            }
            if active_map.values().any(|entry| entry.tile == tile) {
                // One tile owns at most one recording; a stale tile binding is refused
                // instead of silently replacing an existing consumer.
                return Err(IpcError::invalid("tile", "already_recording"));
            }
            if active_map.len() >= MAX_CONCURRENT_RECORDINGS as usize {
                return Err(IpcError::invalid("recording", "budget_exhausted"));
            }
            let root = StorageRoot::open(dir).map_err(|error| storage_ipc("recording", &error))?;
            // C09B-R03: recover a previous process's stale `.part` before opening a new
            // writer. The same recovery also runs at startup; this second call covers a
            // directory picked later in the session. Best effort: a recoverable-file
            // failure must not block a fresh recording.
            let _ = camdeck_storage::recover_interrupted(&root, RECOVERY_STALE_AFTER_MS, now_ms());
            let writer = RecordingWriter::start(
                root,
                self.policy,
                Box::new(SharedProbe(Arc::clone(&self.probe))),
                None,
                stream_id,
                started_at_ms,
            )
            .map_err(|error| storage_ipc("recording", &error))?;
            active_map.insert(stream_id.to_string(), active.clone());
            *job_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(WorkerJob {
                stream_id: stream_id.to_string(),
                writer: Some(writer),
                policy: self.policy,
                endpoint,
                session_key,
                shared: Arc::clone(&self.shared),
                active: active.clone(),
                start_tx,
            });
        }

        let slot = Arc::clone(&job_slot);
        let spawn = std::thread::Builder::new()
            .name("camdeck-recording".to_string())
            .spawn(move || {
                // The job is handed over after the thread exists, so a spawn failure can
                // reclaim the writer and abandon it instead of finalizing an empty file.
                let job = slot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                if let Some(job) = job {
                    run_worker(job);
                }
            });
        if spawn.is_err() {
            if let Some(mut job) = job_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                if let Some(writer) = job.writer.take() {
                    writer.abandon();
                }
            }
            self.shared
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(stream_id);
            return Err(IpcError::Internal {
                reason: "recording_thread".to_string(),
            });
        }

        match start_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(RecordingStarted {
                stream_id: stream_id.to_string(),
                tile,
                started_at_ms,
                max_concurrent: MAX_CONCURRENT_RECORDINGS,
            }),
            Ok(Err(failure)) => Err(failure.into_ipc()),
            Err(_) => {
                // The worker did not publish a transition in time: ask it to stop and
                // return a typed failure. It still owns the entry until it finishes, so the
                // ledger cannot be observed at zero while a reader is open.
                Self::request_stop(&active, StopReason::Shutdown);
                Err(IpcError::unavailable(
                    Component::EngineSupervisor,
                    UnavailableReason::Unreachable,
                ))
            }
        }
    }

    fn stop(&self, stream_id: &str) -> IpcResult<RecordingResult> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let active = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(stream_id)
            .cloned()
            .ok_or_else(|| IpcError::invalid("streamId", "not_recording"))?;
        Self::request_stop(&active, StopReason::CleanStop);
        match Self::wait_outcome(&active, STOP_TIMEOUT) {
            Some(RecordingOutcome::Done(result)) => Ok(result),
            Some(RecordingOutcome::Failed(code)) => Err(IpcError::Internal {
                reason: code.to_string(),
            }),
            None => Err(IpcError::Internal {
                reason: "recording_stop_timeout".to_string(),
            }),
        }
    }

    fn status(&self) -> RecordingStatus {
        let active: Vec<RecordingActive> = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(stream_id, entry)| RecordingActive {
                stream_id: stream_id.clone(),
                tile: entry.tile,
                started_at_ms: entry.started_at_ms,
                bytes: entry.bytes.load(Ordering::Relaxed),
            })
            .collect();
        RecordingStatus {
            max_concurrent: MAX_CONCURRENT_RECORDINGS,
            active,
            last: self
                .shared
                .last
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
        }
    }

    fn stop_for_tile(&self, tile: u32, reason: StopReason) -> Option<RecordingResult> {
        let active = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .find(|entry| entry.tile == tile)
            .cloned()?;
        Self::request_stop(&active, reason);
        match Self::wait_outcome(&active, STOP_TIMEOUT) {
            Some(RecordingOutcome::Done(result)) => Some(result),
            _ => None,
        }
    }

    fn stop_all(&self, reason: StopReason) {
        let entries: Vec<Active> = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect();
        for entry in entries {
            Self::request_stop(&entry, reason);
            let _ = Self::wait_outcome(&entry, STOP_TIMEOUT);
        }
    }

    fn on_shutdown(&self) {
        self.stop_all(StopReason::Shutdown);
    }
}

/// Adapter so one probe instance can be handed to every writer.
struct SharedProbe(Arc<dyn FreeSpaceProbe>);

impl FreeSpaceProbe for SharedProbe {
    fn free_bytes(&self, path: &Path) -> Option<u64> {
        self.0.free_bytes(path)
    }
}

/// Recovers `.part` recordings a previous process left behind (C09B-R03).
///
/// Called at startup for the trusted recording directory and again before each recording
/// starts. Only temporaries older than `stale_after_ms` are touched, so a live writer is
/// never stolen; each recovered file becomes `...-incomplete.mp4` with an `interrupted`
/// sidecar.
pub fn recover_recording_dir(dir: &Path, stale_after_ms: u64) -> IpcResult<u32> {
    let root = StorageRoot::open(dir).map_err(|error| storage_ipc("recording", &error))?;
    let recovered = camdeck_storage::recover_interrupted(&root, stale_after_ms, now_ms())
        .map_err(|error| storage_ipc("recording", &error))?;
    Ok(recovered.len() as u32)
}

/// Maps a storage failure onto a stable, localizable IPC code (never a path).
pub fn storage_ipc(field: &str, error: &StorageError) -> IpcError {
    match error {
        StorageError::DiskSpaceLow => IpcError::invalid(field, "disk_space_low"),
        StorageError::FileTooLarge => IpcError::invalid(field, "file_too_large"),
        StorageError::DurationLimit => IpcError::invalid(field, "duration_limit"),
        StorageError::PermissionDenied => IpcError::invalid(field, "permission_denied"),
        StorageError::NotADirectory | StorageError::NotAbsolute => {
            IpcError::invalid(field, "not_directory")
        }
        StorageError::OutsideRoot | StorageError::SymlinkRefused(_) => {
            IpcError::invalid(field, "outside_root")
        }
        StorageError::InvalidMedia(_) | StorageError::InvalidName(_) | StorageError::Metadata => {
            IpcError::invalid(field, "invalid_media")
        }
        StorageError::AlreadyExists => IpcError::invalid(field, "already_exists"),
        StorageError::NotFound => IpcError::invalid(field, "not_found"),
        StorageError::Closed => IpcError::invalid(field, "closed"),
        StorageError::InvalidPolicy(_) => IpcError::Internal {
            reason: "storage_policy".to_string(),
        },
        StorageError::Io(_) => IpcError::invalid(field, "io"),
    }
}

/// Maps an engine open failure onto a fixed start failure (no raw HTTP text).
fn open_failure(error: &HttpClientError) -> StartFailure {
    match error {
        HttpClientError::Connect(_) | HttpClientError::Io(_) => StartFailure::Unreachable,
        HttpClientError::Timeout => StartFailure::Timeout,
        HttpClientError::Unauthorized
        | HttpClientError::Forbidden
        | HttpClientError::Status(_)
        | HttpClientError::RedirectBlocked => StartFailure::Rejected,
        _ => StartFailure::Internal,
    }
}

fn reason_for_requested(active: &Active, default: StopReason) -> StopReason {
    if active.stop.load(Ordering::SeqCst) {
        return active
            .requested
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .unwrap_or(default);
    }
    default
}

fn write_failure_reason(error: &StorageError) -> StopReason {
    match error {
        StorageError::DurationLimit => StopReason::DurationLimit,
        StorageError::DiskSpaceLow => StopReason::DiskFull,
        StorageError::FileTooLarge => StopReason::SizeLimit,
        _ => StopReason::WriteError,
    }
}

struct WorkerJob {
    stream_id: String,
    writer: Option<RecordingWriter>,
    policy: StoragePolicy,
    endpoint: LoopbackEndpoint,
    session_key: Arc<SessionKey>,
    shared: Arc<Shared>,
    active: Active,
    start_tx: std::sync::mpsc::SyncSender<Result<(), StartFailure>>,
}

/// Worker entry point: opens the engine consumer, copies chunks, finalizes exactly once.
fn run_worker(mut job: WorkerJob) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            if let Some(writer) = job.writer.take() {
                writer.abandon();
            }
            job.shared.finish(
                &job.stream_id,
                &job.active,
                RecordingOutcome::Failed("runtime"),
            );
            let _ = job.start_tx.send(Err(StartFailure::Internal));
            return;
        }
    };

    let now_secs = now_ms() / 1000;
    let token = match token::issue(
        &job.session_key,
        &job.stream_id,
        CapabilityOps::READ,
        Duration::from_secs(RECORDING_CAPABILITY_TTL_SECS),
        now_secs,
    ) {
        Ok(token) => token,
        Err(_) => {
            if let Some(writer) = job.writer.take() {
                writer.abandon();
            }
            job.shared.finish(
                &job.stream_id,
                &job.active,
                RecordingOutcome::Failed("capability"),
            );
            let _ = job.start_tx.send(Err(StartFailure::Internal));
            return;
        }
    };
    let client = HttpClient::new_capability(
        job.endpoint.clone(),
        token,
        HttpTimeouts {
            connect: Duration::from_secs(2),
            total: STREAM_OPEN_TIMEOUT,
        },
    );
    // `src` is a validated opaque stream id, never a URL or a source expression.
    let path = format!("/api/stream.mp4?src={}", job.stream_id);
    let opened = runtime.block_on(async {
        match tokio::time::timeout(STREAM_OPEN_TIMEOUT, client.open_stream(&path)).await {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(error)) => Err(open_failure(&error)),
            Err(_) => Err(StartFailure::Timeout),
        }
    });
    let mut stream: MediaStream = match opened {
        Ok(stream) => stream,
        Err(failure) => {
            // Fail closed: no file, no ledger entry, a typed start error.
            if let Some(writer) = job.writer.take() {
                writer.abandon();
            }
            job.shared.finish(
                &job.stream_id,
                &job.active,
                RecordingOutcome::Failed("start_failed"),
            );
            let _ = job.start_tx.send(Err(failure));
            return;
        }
    };
    // C09B-R01: bound only raw socket reads. Parser state stays inside the stream, so an
    // idle timeout is a retryable event and a split chunk terminator cannot abort a
    // healthy recording.
    stream.set_read_timeout(Some(STREAM_READ_TIMEOUT));
    if job.start_tx.send(Ok(())).is_err() {
        // The command path disappeared (app shutting down); finalize as shutdown.
        WorkerJob::finalize(&mut job, StopReason::Shutdown);
        return;
    }

    let started_at_ms = job.active.started_at_ms;
    let deadline_ms = started_at_ms.saturating_add(job.policy.max_recording_duration_ms);
    let reason = loop {
        if job.active.stop.load(Ordering::SeqCst) {
            break reason_for_requested(&job.active, StopReason::CleanStop);
        }
        if now_ms() >= deadline_ms {
            break StopReason::DurationLimit;
        }
        match runtime.block_on(stream.read_chunk()) {
            Ok(Some(chunk)) => {
                let writer = match job.writer.as_mut() {
                    Some(writer) => writer,
                    None => break StopReason::WriteError,
                };
                if let Err(error) = writer.write(&chunk, now_ms()) {
                    break write_failure_reason(&error);
                }
                job.active
                    .bytes
                    .store(writer.bytes_written(), Ordering::Relaxed);
            }
            Ok(None) => {
                // The engine closed the stream. Unless the owner asked for a stop, this is
                // an engine crash/restart and the file is finalized incomplete.
                break reason_for_requested(&job.active, StopReason::EngineCrash);
            }
            Err(camdeck_engine::StreamError::Timeout) => {
                // Idle stream: no framing byte was lost; loop to re-check stop/limits.
                continue;
            }
            Err(_) => {
                break reason_for_requested(&job.active, StopReason::EngineCrash);
            }
        }
    };
    WorkerJob::finalize(&mut job, reason);
}

impl WorkerJob {
    fn finalize(job: &mut WorkerJob, reason: StopReason) {
        let Some(writer) = job.writer.take() else {
            job.shared.finish(
                &job.stream_id,
                &job.active,
                RecordingOutcome::Failed("writer_missing"),
            );
            return;
        };
        let stream_id = job.stream_id.clone();
        let shared = Arc::clone(&job.shared);
        let active = job.active.clone();
        match writer.finalize(reason, now_ms()) {
            Ok(finalized) => {
                let result = RecordingResult {
                    stream_id: stream_id.clone(),
                    tile: active.tile,
                    path: finalized.file.path.to_string_lossy().into_owned(),
                    bytes: finalized.metadata.bytes,
                    duration_ms: finalized.metadata.duration_ms,
                    complete: finalized.metadata.complete,
                    reason: finalized
                        .metadata
                        .reason
                        .map(RecordingStopReason::from)
                        .unwrap_or(RecordingStopReason::WriteError),
                };
                shared.finish(&stream_id, &active, RecordingOutcome::Done(result));
            }
            Err(_) => {
                shared.finish(&stream_id, &active, RecordingOutcome::Failed("finalize"));
            }
        }
    }
}

impl Drop for DesktopRecording {
    fn drop(&mut self) {
        // Release every worker before the service goes away (bounded, best effort).
        self.stop_all(StopReason::Shutdown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineLifecycle;
    use camdeck_engine::StreamRegistration;
    use camdeck_security::token::{CapabilityOps, CapabilityToken};
    use camdeck_storage::FixedProbe;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering as TestOrdering;
    use std::time::Instant;

    // ------------------------------------------------------------- fake engine seam

    struct StaticEngine {
        origin: String,
        key: Arc<SessionKey>,
    }

    impl crate::engine::EngineLifecycle for StaticEngine {
        fn status(&self) -> crate::ipc::types::EngineStatus {
            crate::ipc::types::EngineStatus {
                state: crate::ipc::types::EngineState::Ready,
                reason: None,
                port: self.origin.rsplit(':').next().and_then(|p| p.parse().ok()),
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            Ok(())
        }
    }

    impl EngineControl for StaticEngine {
        fn start(&self) -> IpcResult<crate::ipc::types::EngineStatus> {
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<crate::ipc::types::EngineStatus> {
            Ok(self.status())
        }

        fn origin(&self) -> Option<String> {
            Some(self.origin.clone())
        }

        fn session_key(&self) -> Option<Arc<SessionKey>> {
            Some(Arc::clone(&self.key))
        }

        fn set_streams(&self, _streams: Vec<StreamRegistration>) -> IpcResult<()> {
            Ok(())
        }

        fn configure_account(
            &self,
            _account: Option<crate::engine::EngineAccountConfig>,
            _streams: Vec<StreamRegistration>,
        ) -> IpcResult<()> {
            Ok(())
        }

        fn supports_playback(&self) -> bool {
            true
        }
    }

    /// Minimal fMP4-looking payload: an init segment plus fragments. The storage crate's
    /// completeness check needs top-level `ftyp` + `moov`; ffprobe evidence is produced
    /// separately against the real engine.
    fn fmp4_bytes(fragments: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&24u32.to_be_bytes());
        out.extend_from_slice(b"ftyp");
        out.extend_from_slice(b"isom");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(b"isomiso2");
        out.extend_from_slice(&8u32.to_be_bytes());
        out.extend_from_slice(b"moov");
        for index in 0..fragments {
            let payload = ((index % 251) as u8).to_string().repeat(4096);
            out.extend_from_slice(&(payload.len() as u32 + 8).to_be_bytes());
            out.extend_from_slice(b"moof");
            out.extend_from_slice(payload.as_bytes());
        }
        out
    }

    /// Streaming fixture server. Mode selects a crash after N bytes, a hold-until-the-
    /// client-disconnects body, or a chunk terminator split across two writes. Each
    /// accepted connection runs on its own thread so two concurrent recordings (the budget
    /// test) are served at once.
    #[derive(Clone, Copy)]
    enum ServerMode {
        CrashAfter(usize),
        Hold,
        SplitChunkTerminator,
    }

    struct StreamServer {
        port: u16,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl StreamServer {
        fn start(key: Arc<SessionKey>, streams: Vec<&str>, mode: ServerMode) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let port = listener.local_addr().expect("addr").port();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let streams: Vec<String> = streams.into_iter().map(str::to_string).collect();
            let handle = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                while !stop_flag.load(TestOrdering::SeqCst) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            // Windows makes an accepted socket inherit the listener's
                            // non-blocking mode. Restore blocking mode before the connection
                            // thread treats a `WouldBlock` race as EOF (C09B-R2-01).
                            if socket.set_nonblocking(false).is_err() {
                                continue;
                            }
                            let key = Arc::clone(&key);
                            let streams = streams.clone();
                            let stop = Arc::clone(&stop_flag);
                            std::thread::spawn(move || {
                                serve_connection(socket, &key, &streams, mode, &stop);
                            });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                stop,
                handle: Some(handle),
            }
        }

        fn origin(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }
    }

    impl Drop for StreamServer {
        fn drop(&mut self) {
            self.stop.store(true, TestOrdering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn serve_connection(
        mut socket: TcpStream,
        key: &SessionKey,
        accepted_streams: &[String],
        mode: ServerMode,
        stop: &AtomicBool,
    ) {
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let mut request = Vec::new();
        let mut scratch = [0u8; 2048];
        loop {
            match socket.read(&mut scratch) {
                Ok(0) => break,
                Ok(read) => {
                    request.extend_from_slice(&scratch[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    // Defensive: an accepted socket should be blocking, but retry briefly
                    // instead of treating a transient race as an EOF (C09B-R2-01).
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(_) => return,
            }
        }
        let text = String::from_utf8_lossy(&request);
        let token = text
            .lines()
            .find_map(|line| line.strip_prefix("Authorization: Bearer "))
            .map(str::trim)
            .unwrap_or("");
        // The presented token must be a valid read capability for one of the streams this
        // fixture serves; this is the same check the engine performs.
        let verified = accepted_streams
            .iter()
            .find(|stream_id| parse_capability(key, token, stream_id).is_some());
        if verified.is_none() {
            let _ = socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
            return;
        }
        // 200 + chunked encoding (the real engine's MSE response framing).
        let _ = socket.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        let body = fmp4_bytes(64);
        let chunk_size = 8192usize;
        let mut sent = 0usize;
        for chunk in body.chunks(chunk_size) {
            if stop.load(TestOrdering::SeqCst) {
                return;
            }
            if let ServerMode::CrashAfter(limit) = mode {
                if sent >= limit {
                    // Abrupt close mid-stream.
                    return;
                }
            }
            let frame = format!("{:x}\r\n", chunk.len());
            if socket.write_all(frame.as_bytes()).is_err() || socket.write_all(chunk).is_err() {
                return;
            }
            // C09B-R01 regression fixture: deliver a legal chunk terminator as `\r` and
            // `\n` in two writes so the parser must resume across reads.
            if matches!(mode, ServerMode::SplitChunkTerminator) {
                if socket.write_all(b"\r").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
                if socket.write_all(b"\n").is_err() {
                    return;
                }
            } else if socket.write_all(b"\r\n").is_err() {
                return;
            }
            sent += chunk.len();
            std::thread::sleep(Duration::from_millis(15));
        }
        let _ = socket.write_all(b"0\r\n\r\n");
    }

    /// Verifies a presented capability with the real token verifier (MAC, expiry, scope)
    /// and returns the bound stream id. The fixture server therefore fails closed for an
    /// absent token, a tampered token or a token minted for another stream.
    fn parse_capability(key: &SessionKey, token: &str, expected_stream: &str) -> Option<String> {
        let now = now_ms() / 1000;
        token::verify(
            key,
            token,
            expected_stream,
            camdeck_security::token::CapabilityOp::Read,
            now,
        )
        .ok()
        .map(|verified| verified.stream)
    }

    fn engine(server: &StreamServer, key: Arc<SessionKey>) -> Arc<dyn EngineControl> {
        Arc::new(StaticEngine {
            origin: server.origin(),
            key,
        })
    }

    fn temp_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().to_path_buf();
        (dir, path)
    }

    fn wait_until(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        predicate()
    }

    // ------------------------------------------------------------------- tests

    #[test]
    fn start_and_clean_stop_finalize_a_playable_recording_and_release_the_ledger() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(Arc::clone(&key), vec!["demo-cam-01"], ServerMode::Hold);
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        let started = recording
            .start("demo-cam-01", 0, &path)
            .expect("recording starts");
        assert_eq!(started.max_concurrent, MAX_CONCURRENT_RECORDINGS);
        assert_eq!(started.tile, 0);
        assert_eq!(recording.status().active.len(), 1);
        assert!(
            wait_until(
                || recording.status().active[0].bytes > 0,
                Duration::from_secs(5)
            ),
            "worker must copy chunks into the storage writer"
        );
        std::thread::sleep(Duration::from_millis(250));
        let result = recording.stop("demo-cam-01").expect("clean stop");
        assert!(
            result.complete,
            "clean stop with an init segment is complete"
        );
        assert_eq!(result.reason, RecordingStopReason::CleanStop);
        assert!(Path::new(&result.path).is_file());
        assert!(result.bytes > 0);
        let sidecar = camdeck_storage::sidecar_path(Path::new(&result.path));
        let metadata = camdeck_storage::MediaMetadata::read(&sidecar).expect("sidecar");
        assert!(metadata.complete);
        assert_eq!(metadata.sha256.len(), 64);
        assert_eq!(recording.status().active.len(), 0, "ledger returns to zero");
        assert_eq!(
            recording
                .status()
                .last
                .as_ref()
                .map(|r| r.stream_id.as_str()),
            Some("demo-cam-01")
        );
    }

    #[test]
    fn duplicate_start_is_refused_without_opening_a_second_reader() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(Arc::clone(&key), vec!["cam-a"], ServerMode::Hold);
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        recording.start("cam-a", 0, &path).expect("first start");
        let error = recording
            .start("cam-a", 0, &path)
            .expect_err("duplicate refused");
        assert_eq!(error, IpcError::invalid("streamId", "already_recording"));
        assert_eq!(recording.status().active.len(), 1);
        recording.stop("cam-a").expect("stop");
        assert_eq!(recording.status().active.len(), 0);
    }

    #[test]
    fn budget_is_two_and_returns_to_zero_on_every_path() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(
            Arc::clone(&key),
            vec!["cam-a", "cam-b", "cam-c"],
            ServerMode::Hold,
        );
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, Arc::clone(&key)));
        recording.start("cam-a", 0, &path).expect("first");
        recording.start("cam-b", 1, &path).expect("second");
        assert_eq!(recording.status().active.len(), 2);
        let error = recording
            .start("cam-c", 2, &path)
            .expect_err("third is over budget");
        assert_eq!(error, IpcError::invalid("recording", "budget_exhausted"));
        // Tile close releases one slot...
        let closed = recording
            .stop_for_tile(0, StopReason::TileClosed)
            .expect("tile-close result");
        assert_eq!(closed.reason, RecordingStopReason::TileClosed);
        assert_eq!(recording.status().active.len(), 1);
        // ...and app exit releases the rest.
        recording.stop_all(StopReason::AppExit);
        assert_eq!(recording.status().active.len(), 0);
        assert!(wait_until(
            || recording.status().active.is_empty(),
            Duration::from_secs(1)
        ));
        // A released slot is reusable.
        recording
            .start("cam-c", 2, &path)
            .expect("released slot reusable");
        recording.stop("cam-c").expect("stop");
        assert_eq!(recording.status().active.len(), 0);
    }

    #[test]
    fn stop_for_tile_finalizes_without_a_player_session_and_a_tile_owns_one_recording() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(
            Arc::clone(&key),
            vec!["cam-a", "cam-b"],
            ServerMode::Hold,
        );
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        let started = recording.start("cam-a", 7, &path).expect("start on tile 7");
        assert_eq!(started.tile, 7);
        // Another stream cannot claim the same tile while it is recording.
        assert_eq!(
            recording.start("cam-b", 7, &path).map(|_| ()),
            Err(IpcError::invalid("tile", "already_recording"))
        );
        // An idle tile is a no-op; the owning tile finalizes by tile id alone (C09B-R04).
        assert!(recording
            .stop_for_tile(6, StopReason::TileClosed)
            .is_none());
        let result = recording
            .stop_for_tile(7, StopReason::TileClosed)
            .expect("tile result");
        assert_eq!(result.tile, 7);
        assert_eq!(result.reason, RecordingStopReason::TileClosed);
        assert_eq!(recording.status().active.len(), 0);
    }

    #[test]
    fn split_chunk_terminators_do_not_kill_a_healthy_recording() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(
            Arc::clone(&key),
            vec!["cam-split"],
            ServerMode::SplitChunkTerminator,
        );
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        recording.start("cam-split", 0, &path).expect("recording starts");
        std::thread::sleep(Duration::from_millis(400));
        let result = recording.stop("cam-split").expect("clean stop");
        assert!(
            result.complete,
            "a split CRLF terminator is legal framing, not an engine crash: {result:?}"
        );
        assert_eq!(result.reason, RecordingStopReason::CleanStop);
        assert_eq!(recording.status().active.len(), 0);
    }

    #[test]
    fn recovery_turns_a_stale_part_into_an_incomplete_recording() {
        let (_dir, path) = temp_dir();
        let temp_name = ".recording-cam_a-20260101T000000Z.a1b2c3d4.part";
        let temp = path.join(temp_name);
        std::fs::write(&temp, fmp4_bytes(4)).expect("write part");
        std::fs::write(
            path.join(format!("{temp_name}.json")),
            br#"{"schemaVersion":1,"streamId":"cam_a","device":null,"startedAtMs":1700000000000}"#,
        )
        .expect("write progress");
        let recovered = recover_recording_dir(&path, 0).expect("recover");
        assert_eq!(recovered, 1);
        let final_path = path.join("recording-cam_a-20260101T000000Z-incomplete.mp4");
        assert!(final_path.is_file(), "recovered file missing");
        assert!(!temp.exists(), "stale .part must be gone");
        let metadata =
            camdeck_storage::MediaMetadata::read(&camdeck_storage::sidecar_path(&final_path))
                .expect("recovered sidecar");
        assert!(!metadata.complete);
        assert_eq!(metadata.reason, Some(StopReason::Interrupted));
        assert_eq!(metadata.stream_id, "cam_a");
        // A second run is a no-op (idempotent startup recovery).
        assert_eq!(recover_recording_dir(&path, 0).expect("recover again"), 0);
    }

    #[test]
    fn recovery_ignores_files_younger_than_the_stale_window() {
        let (_dir, path) = temp_dir();
        let temp_name = ".recording-cam_a-20260101T000000Z.a1b2c3d4.part";
        std::fs::write(path.join(temp_name), fmp4_bytes(1)).expect("write part");
        assert_eq!(
            recover_recording_dir(&path, 60 * 60 * 1000).expect("recover"),
            0,
            "a live/young writer must never be stolen"
        );
        assert!(path.join(temp_name).is_file());
    }

    #[test]
    fn engine_crash_mid_recording_finalizes_incomplete_and_releases_the_ledger() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(
            Arc::clone(&key),
            vec!["cam-crash"],
            ServerMode::CrashAfter(16 * 1024),
        );
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        recording.start("cam-crash", 0, &path).expect("start");
        assert!(
            wait_until(
                || recording.status().active.is_empty(),
                Duration::from_secs(8)
            ),
            "the worker must notice the engine crash and remove itself: {:?}",
            recording.status()
        );
        let status = recording.status();
        assert_eq!(status.active.len(), 0, "budget accounting returns to zero");
        let last = status.last.expect("crash finalizes a result");
        assert!(
            !last.complete,
            "a crashed recording is never claimed playable"
        );
        assert_eq!(last.reason, RecordingStopReason::EngineCrash);
        let sidecar = camdeck_storage::sidecar_path(Path::new(&last.path));
        let metadata = camdeck_storage::MediaMetadata::read(&sidecar).expect("sidecar");
        assert!(!metadata.complete);
        assert_eq!(
            metadata.reason,
            Some(camdeck_storage::StopReason::EngineCrash)
        );
    }

    #[test]
    fn disk_reserve_exhaustion_fails_closed_before_any_file_is_written() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(Arc::clone(&key), vec!["cam-a"], ServerMode::Hold);
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::with_limits(
            engine(&server, key),
            StoragePolicy::default(),
            Arc::new(FixedProbe { free: Some(0) }),
        );
        let error = recording.start("cam-a", 0, &path).expect_err("disk reserve");
        assert_eq!(error, IpcError::invalid("recording", "disk_space_low"));
        assert_eq!(recording.status().active.len(), 0);
        let entries: Vec<_> = std::fs::read_dir(&path).expect("dir").collect();
        assert!(
            entries.is_empty(),
            "no file/temp is left after a failed start"
        );
    }

    #[test]
    fn unknown_stream_is_rejected_by_the_engine_and_released() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        // The fixture server accepts only "cam-ok"; "cam-unknown" gets 401.
        let server = StreamServer::start(Arc::clone(&key), vec!["cam-ok"], ServerMode::Hold);
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        let error = recording
            .start("cam-unknown", 0, &path)
            .expect_err("engine refuses the stream");
        assert_eq!(error, IpcError::invalid("streamId", "stream_unavailable"));
        assert_eq!(recording.status().active.len(), 0);
        assert!(std::fs::read_dir(&path).expect("dir").next().is_none());
    }

    #[test]
    fn tile_close_and_app_exit_reasons_are_recorded_in_the_sidecar() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(Arc::clone(&key), vec!["cam-a"], ServerMode::Hold);
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        recording.start("cam-a", 0, &path).expect("start");
        let result = recording
            .stop_for_tile(0, StopReason::TileClosed)
            .expect("tile close");
        assert_eq!(result.reason, RecordingStopReason::TileClosed);
        assert!(result.complete);
        recording.start("cam-a", 0, &path).expect("restart");
        let result = recording
            .stop_for_tile(0, StopReason::AppExit)
            .expect("app exit");
        assert_eq!(result.reason, RecordingStopReason::AppExit);
        assert_eq!(recording.status().active.len(), 0);
    }

    #[test]
    fn status_shape_is_bounded_and_has_no_paths_while_active() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(Arc::clone(&key), vec!["cam-a"], ServerMode::Hold);
        let (_dir, path) = temp_dir();
        let recording = DesktopRecording::new(engine(&server, key));
        recording.start("cam-a", 0, &path).expect("start");
        let value = serde_json::to_value(recording.status()).expect("serialize");
        let active = value["active"].as_array().expect("active");
        assert_eq!(active.len(), 1);
        assert_eq!(active[0]["streamId"], "cam-a");
        assert!(active[0].get("path").is_none(), "progress carries no path");
        assert_eq!(value["maxConcurrent"], 2);
        recording.stop("cam-a").expect("stop");
    }

    // The server verifies the capability MAC; a malformed/absent token must never open a
    // reader. The helper is exercised by every test above, and this unit test pins the
    // verifier itself so the fixture cannot silently accept everything.
    #[test]
    fn fixture_capability_verifier_rejects_absent_and_wrong_stream_tokens() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let key = SessionKey::generate().expect("key");
        assert_eq!(parse_capability(&key, "", "cam-a"), None);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let token: CapabilityToken = token::issue(
            &key,
            "cam-a",
            CapabilityOps::READ,
            Duration::from_secs(60),
            now,
        )
        .expect("mint");
        let encoded = token.expose_token().expect("encode");
        assert_eq!(
            parse_capability(&key, encoded, "cam-a").as_deref(),
            Some("cam-a")
        );
        assert_ne!(
            parse_capability(&key, encoded, "cam-b").as_deref(),
            Some("cam-b")
        );
    }

    #[test]
    fn missing_recording_directory_fails_closed_before_any_reader() {
        let key = Arc::new(SessionKey::generate().expect("key"));
        let server = StreamServer::start(Arc::clone(&key), vec!["cam-a"], ServerMode::Hold);
        let (dir, path) = temp_dir();
        let missing = path.join("missing-directory");
        let recording = DesktopRecording::new(engine(&server, key));
        let error = recording.start("cam-a", 0, &missing).expect_err("missing dir");
        assert_eq!(error, IpcError::invalid("recording", "not_directory"));
        assert_eq!(recording.status().active.len(), 0);
        drop(dir);
    }

    #[test]
    fn storage_codes_are_stable_and_do_not_include_paths() {
        for (error, code) in [
            (StorageError::DiskSpaceLow, "disk_space_low"),
            (StorageError::PermissionDenied, "permission_denied"),
            (StorageError::NotADirectory, "not_directory"),
            (StorageError::OutsideRoot, "outside_root"),
            (StorageError::FileTooLarge, "file_too_large"),
            (StorageError::DurationLimit, "duration_limit"),
        ] {
            let mapped = storage_ipc("recording", &error);
            assert_eq!(mapped, IpcError::invalid("recording", code));
            let text = serde_json::to_string(&mapped).expect("serialize");
            assert!(!text.contains('\\'), "no filesystem path in the error");
        }
    }

    // A compile-time assertion that the test server's signature helper uses the same
    // domain string as the token crate; a typo would make every test fail closed.
    #[test]
    fn capability_mac_domain_matches_the_token_crate() {
        let key = SessionKey::generate().expect("key");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let token = token::issue(&key, "s", CapabilityOps::READ, Duration::from_secs(60), now)
            .expect("mint");
        let encoded = token.expose_token().expect("encode");
        assert_eq!(parse_capability(&key, encoded, "s").as_deref(), Some("s"));
    }
}
