//! C09b evidence probe: drives the **shipping product seams** (recording service, snapshot
//! routing, SD client) against a real engine or a capability-verifying fixture.
//!
//! This example is an evidence tool, not a product surface: it is built by
//! `cargo build --example c09b_probe` and driven by
//! `scripts/integration/c09b_product_probe.py`. It never ships (examples are not part of
//! `tauri build`), reads only arguments given by the harness, and prints JSON only (no
//! tokens, no engine text).
//!
//! Usage:
//! ```text
//! c09b_probe recording --engine-port P --key-hex K --stream S --dir D --seconds 5 [--mode clean|tile|exit|budget|crash] [--max-free 0]
//! c09b_probe snapshot  --engine-port P --key-hex K --stream S --dir D
//! c09b_probe sd        --engine-port P --key-hex K --stream S --action timeline|seek|live [--timestamp-ms T] [--speed N]
//! c09b_probe recover   --dir D [--stale-after-ms N]
//! ```

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use camdeck_desktop::engine::{EngineControl, EngineLifecycle};
use camdeck_desktop::ipc::types::{EngineState, EngineStatus, IpcResult};
use camdeck_desktop::player::{DesktopPlayer, PlayerLifecycle};
use camdeck_desktop::recording::{DesktopRecording, RecordingControl, RECOVERY_STALE_AFTER_MS};
use camdeck_desktop::sd::{DesktopSd, SdControl};
use camdeck_engine::StreamRegistration;
use camdeck_security::SessionKey;
use camdeck_storage::{FixedProbe, StopReason, StoragePolicy};
use serde_json::{Value, json};

/// Minimal `EngineControl` for an engine the Python harness already started.
struct ProbeEngine {
    origin: String,
    key: Arc<SessionKey>,
}

impl EngineLifecycle for ProbeEngine {
    fn status(&self) -> EngineStatus {
        EngineStatus {
            state: EngineState::Ready,
            reason: None,
            port: self
                .origin
                .rsplit(':')
                .next()
                .and_then(|port| port.parse().ok()),
        }
    }

    fn shutdown(&self) -> IpcResult<()> {
        Ok(())
    }
}

impl EngineControl for ProbeEngine {
    fn start(&self) -> IpcResult<EngineStatus> {
        Ok(self.status())
    }

    fn stop(&self) -> IpcResult<EngineStatus> {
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
        _account: Option<camdeck_desktop::engine::EngineAccountConfig>,
        _streams: Vec<StreamRegistration>,
    ) -> IpcResult<()> {
        Ok(())
    }

    fn supports_playback(&self) -> bool {
        true
    }
}

fn usage() -> ! {
    eprintln!("c09b_probe: missing/invalid arguments");
    std::process::exit(2)
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|value| value == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn required(args: &[String], name: &str) -> String {
    arg(args, name).unwrap_or_else(|| usage())
}

fn number(args: &[String], name: &str, default: u64) -> u64 {
    arg(args, name)
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn decode_hex(raw: &str) -> Result<Vec<u8>, String> {
    if raw.len() != 64 {
        return Err("key-hex must be 64 hex characters".to_string());
    }
    let mut out = Vec::with_capacity(32);
    for pair in raw.as_bytes().chunks(2) {
        let text = std::str::from_utf8(pair).map_err(|_| "bad hex".to_string())?;
        out.push(u8::from_str_radix(text, 16).map_err(|_| "bad hex".to_string())?);
    }
    Ok(out)
}

fn engine_from(args: &[String]) -> Arc<dyn EngineControl> {
    let port = number(args, "--engine-port", 0);
    if port == 0 || port > u16::MAX as u64 {
        usage();
    }
    let raw_key = required(args, "--key-hex");
    let bytes = decode_hex(&raw_key).unwrap_or_else(|_| usage());
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Arc::new(ProbeEngine {
        origin: format!("http://127.0.0.1:{port}"),
        key: Arc::new(SessionKey::from_bytes(key)),
    })
}

fn emit(value: Value) {
    println!("{value}");
}

fn recording(args: &[String]) -> i32 {
    let stream = required(args, "--stream");
    let dir = required(args, "--dir");
    let seconds = number(args, "--seconds", 5);
    let mode = arg(args, "--mode").unwrap_or_else(|| "clean".to_string());
    let engine = engine_from(args);
    let recording = match arg(args, "--max-free") {
        Some(free) => {
            let free = free.parse::<u64>().unwrap_or(0);
            DesktopRecording::with_limits(
                engine,
                StoragePolicy::default(),
                Arc::new(FixedProbe { free: Some(free) }),
            )
        }
        None => DesktopRecording::new(engine),
    };

    let tile = number(args, "--tile", 0) as u32;
    let started = recording.start(&stream, tile, std::path::Path::new(&dir));
    let mut payload = json!({
        "command": "recording",
        "mode": mode,
        "stream": stream,
        "tile": tile,
        "started": match &started {
            Ok(started) => json!(started),
            Err(_error) => Value::Null,
        },
        "startError": match &started {
            Err(error) => json!(error),
            Ok(_) => Value::Null,
        },
    });
    if started.is_err() {
        payload["status"] = json!(recording.status());
        emit(payload);
        return 0;
    }

    match mode.as_str() {
        "budget" => {
            // Two distinct registered streams are allowed at once; a third consumer must be
            // refused before any engine reader is opened.
            let stream_b = required(args, "--stream-b");
            let tile_b = number(args, "--tile-b", 1) as u32;
            let second = recording.start(&stream_b, tile_b, std::path::Path::new(&dir));
            let third = recording.start("probe-budget-third", 2, std::path::Path::new(&dir));
            payload["secondStart"] = match &second {
                Ok(value) => json!(value),
                Err(error) => json!(error),
            };
            payload["thirdStart"] = match &third {
                Ok(value) => json!(value),
                Err(error) => json!(error),
            };
            payload["activeDuringBudget"] = json!(recording.status().active.len());
            std::thread::sleep(Duration::from_millis(400));
            recording.stop_all(StopReason::AppExit);
        }
        "crash" => {
            // The harness kills the engine; wait for the worker to notice the socket EOF.
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !recording.status().active.is_empty() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        "tile" => {
            std::thread::sleep(Duration::from_secs(seconds));
            payload["result"] = match recording.stop_for_tile(tile, StopReason::TileClosed) {
                Some(result) => json!(result),
                None => Value::Null,
            };
        }
        "exit" => {
            std::thread::sleep(Duration::from_secs(seconds));
            recording.stop_all(StopReason::AppExit);
        }
        _ => {
            std::thread::sleep(Duration::from_secs(seconds));
            payload["result"] = match recording.stop(&stream) {
                Ok(result) => json!(result),
                Err(error) => json!(error),
            };
        }
    }
    payload["status"] = json!(recording.status());
    emit(payload);
    0
}

fn recover(args: &[String]) -> i32 {
    let dir = required(args, "--dir");
    let stale_after_ms = number(args, "--stale-after-ms", RECOVERY_STALE_AFTER_MS);
    match camdeck_desktop::recording::recover_recording_dir(Path::new(&dir), stale_after_ms) {
        Ok(recovered) => emit(json!({ "ok": true, "data": { "recovered": recovered } })),
        Err(error) => emit(json!({ "ok": false, "error": error })),
    }
    0
}

fn snapshot(args: &[String]) -> i32 {
    let stream = required(args, "--stream");
    let dir = required(args, "--dir");
    let engine = engine_from(args);
    let player = match DesktopPlayer::new(engine) {
        Ok(player) => player,
        Err(error) => {
            emit(json!({ "ok": false, "error": error }));
            return 0;
        }
    };
    if let Err(error) = player.set_streams(vec![stream.clone()]) {
        emit(json!({ "ok": false, "error": error }));
        return 0;
    }
    let result = player.snapshot_take(&stream, std::path::Path::new(&dir));
    emit(match result {
        Ok(taken) => json!({ "ok": true, "data": taken }),
        Err(error) => json!({ "ok": false, "error": error }),
    });
    0
}

fn sd(args: &[String]) -> i32 {
    let stream = required(args, "--stream");
    let action = arg(args, "--action").unwrap_or_else(|| "timeline".to_string());
    let engine = engine_from(args);
    let service = match DesktopSd::new(engine) {
        Ok(service) => service,
        Err(error) => {
            emit(json!({ "ok": false, "error": error }));
            return 0;
        }
    };
    let outcome: IpcResult<Value> = match action.as_str() {
        "seek" => {
            let timestamp_ms = number(args, "--timestamp-ms", 1_700_000_000_000);
            let speed = number(args, "--speed", 1) as u8;
            service
                .seek(&stream, timestamp_ms, speed)
                .map(|playback| json!(playback))
        }
        "live" => service.live(&stream).map(|live| json!(live)),
        _ => service.timeline(&stream).map(|timeline| json!(timeline)),
    };
    match outcome {
        Ok(value) => emit(json!({ "ok": true, "action": action, "data": value })),
        Err(error) => emit(json!({ "ok": false, "action": action, "error": error })),
    }
    0
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let command = args.remove(0);
    let code = match command.as_str() {
        "recording" => recording(&args),
        "recover" => recover(&args),
        "snapshot" => snapshot(&args),
        "sd" => sd(&args),
        _ => usage(),
    };
    std::process::exit(code);
}
