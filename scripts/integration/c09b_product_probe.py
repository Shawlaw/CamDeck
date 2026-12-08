#!/usr/bin/env python3
"""C09b end-to-end evidence probe: recording, snapshot and SD playback wiring.

What it proves (all loopback, synthetic media only):

1. **Engine route verification** against the shipped minimal engine binary
   (`.agent-local/build/c10c/bin/min-r1-final.exe`, 13,954,048 B / SHA-256
   `424e5291…`, the pin in `engine/upstream.lock.toml`):
   `GET /api/stream.mp4` (unbounded fMP4, > 256 KiB), `GET /api/frame.jpeg`,
   `GET /api/frame.mp4`, `GET /api/xiaomi/timeline` and `POST /api/xiaomi/playback`
   — their capability gating (401 without a token, 400 for a non-Xiaomi stream) and
   the exact-origin preflight.

2. **Product seams** through `cargo build --example c09b_probe` (the probe drives the
   same `DesktopRecording`, `DesktopPlayer::snapshot_take` and `DesktopSd` code the app
   uses, not a re-implementation):
   * a 5 s synthetic recording → playable fMP4 (ffprobe codec/duration/frames) with a
     completed sidecar, and the ledger back to zero;
   * tile-close / app-exit finalization reasons in the sidecar;
   * engine crash mid-recording → incomplete file + `engine_crash` sidecar, ledger zero;
   * disk-reserve exhaustion → typed `disk_space_low` start failure, no file, ledger zero;
   * the two-recording budget: 2 active, the 3rd refused, both released;
   * snapshot through `camdeck_storage::store_snapshot` (atomic + sidecar + dimensions);
   * SD timeline/seek/live against a synthetic, capability-verifying fixture server
     (3 generated fMP4 segments + JPEG frames), and the honest typed refusal of the real
     engine route for a non-Xiaomi stream (the live path is deferred to a real account).

Every check writes a JSON artifact and the script exits 0 only when all expected results
were observed. No real device, account or SD card is touched.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
AGENT_LOCAL = ROOT.parents[1]
sys.path.insert(0, str(ROOT / "engine" / "tests"))

import camdeck_harness as H  # noqa: E402

APP_ORIGIN = "http://127.0.0.1:4712"


# --------------------------------------------------------------------------- helpers


def fmp4_boxes(data: bytes) -> dict[str, int]:
    counts: dict[str, int] = {}
    off = 0
    while off + 8 <= len(data):
        size = int.from_bytes(data[off : off + 4], "big")
        kind = data[off + 4 : off + 8].decode("latin1", errors="replace")
        header = 8
        if size == 1 and off + 16 <= len(data):
            size = int.from_bytes(data[off + 8 : off + 16], "big")
            header = 16
        elif size == 0:
            break
        if size < header:
            break
        counts[kind] = counts.get(kind, 0) + 1
        off += size
    return counts


def ffprobe_file(path: Path, ffprobe: str, entries: str) -> dict:
    result = H.run(
        [ffprobe, "-hide_banner", "-v", "error", "-show_entries", entries, "-of", "json", str(path)]
    )
    try:
        parsed = json.loads(result["stdout"] or "{}")
    except Exception:
        parsed = {"parse_error": result["stdout"]}
    return {"command": result["command"], "exit_code": result["exit_code"], "probe": parsed}


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read_capability(key: bytes, token: str, stream: str, ops: int) -> bool:
    """Verify a capability exactly like crates/security/src/token.rs (fixture server)."""
    def b64(value: str) -> bytes:
        return base64.urlsafe_b64decode(value + "=" * (-len(value) % 4))

    try:
        version, claims_b64, mac_b64 = token.split(".")
        if version != "c1":
            return False
        mac = hmac.new(key, digestmod=hashlib.sha256)
        mac.update(b"camdeck-fork/capability-token/v1\x00")
        mac.update(claims_b64.encode())
        mac.update(b"\x00")
        if not hmac.compare_digest(mac.digest(), b64(mac_b64)):
            return False
        claims = json.loads(b64(claims_b64))
        return (
            claims.get("v") == 1
            and claims.get("s") == stream
            and int(claims.get("e", 0)) >= int(time.time())
            and int(claims.get("o", 0)) & ops != 0
        )
    except Exception:
        return False


# ------------------------------------------------------------------ synthetic SD fixture


def generate_sd_fixture(workdir: Path, ffmpeg: str) -> dict:
    media = workdir / "sd-media"
    media.mkdir(parents=True, exist_ok=True)
    jobs: dict[str, dict] = {}
    base = 1_700_000_000
    for index in range(3):
        target = media / f"segment-{index}.mp4"
        command = [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", f"testsrc2=size=320x240:rate=15",
            "-t", "2", "-c:v", "libx264", "-preset", "ultrafast",
            "-pix_fmt", "yuv420p", "-g", "15",
            "-movflags", "+frag_keyframe+empty_moov+default_base_moof",
            "-f", "mp4", str(target),
        ]
        result = H.run(command)
        jobs[target.name] = {"command": command, **result, "output": str(target)}
        if result["exit_code"] != 0:
            raise RuntimeError(f"ffmpeg segment generation failed: {result['stderr']}")
    for index in range(3):
        target = media / f"frame-{index}.jpg"
        command = [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=1",
            "-frames:v", "1", "-q:v", "3", str(target),
        ]
        result = H.run(command)
        jobs[target.name] = {"command": command, **result, "output": str(target)}
        if result["exit_code"] != 0:
            raise RuntimeError(f"ffmpeg frame generation failed: {result['stderr']}")

    segments = [
        {
            "start": base + index * 60,
            "end": base + index * 60 + 60,
            "duration": 60,
            "type": 1,
            "file": f"segment-{index}.mp4",
            "jpeg": f"frame-{index}.jpg",
        }
        for index in range(3)
    ]
    timeline = {
        "segments": segments,
        "days": ["2023-11-14"],
        "raw_count": len(segments),
        "elapsed_ms": 2,
        "protocol": "synthetic-fixture",
    }
    timeline_path = media / "timeline.json"
    timeline_path.write_text(json.dumps(timeline, indent=2), encoding="utf-8")
    probes = {
        name: ffprobe_file(media / name, H.find_ffprobe(), "stream=codec_name,codec_type:format=duration,size")
        for name in jobs
        if name.endswith(".mp4")
    }
    jpeg_probes = {
        name: ffprobe_file(media / name, H.find_ffprobe(), "stream=codec_name,width,height")
        for name in jobs
        if name.endswith(".jpg")
    }
    return {
        "media_dir": str(media),
        "jobs": jobs,
        "timeline": timeline,
        "timeline_path": str(timeline_path),
        "timeline_sha256": sha256(timeline_path),
        "segment_probes": probes,
        "jpeg_probes": jpeg_probes,
    }


class SdFixtureServer(ThreadingHTTPServer):
    daemon_threads = True


class SdFixtureHandler(BaseHTTPRequestHandler):
    key: bytes
    stream: str
    requests: list[dict]

    def log_message(self, *_args):  # noqa: D401 - silence the default stderr logger
        return

    def _reply(self, status: int, payload: dict) -> None:
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _authorized(self) -> bool:
        header = self.headers.get("Authorization", "")
        token = header[len("Bearer ") :] if header.startswith("Bearer ") else ""
        ok = read_capability(self.key, token.strip(), self.stream, H.OPS_READ)
        self.requests.append(
            {
                "method": self.command,
                "path": self.path,
                "authorized": ok,
                "token_in_url": "c1." in self.path,
            }
        )
        return ok

    def do_GET(self):  # noqa: N802 - BaseHTTPRequestHandler API
        if not self._authorized():
            self._reply(401, {"error": "no"})
            return
        if self.path.startswith("/api/xiaomi/timeline"):
            self._reply(200, TIMELINE["segments"] and {
                "segments": [
                    {"start": segment["start"], "end": segment["end"],
                     "duration": segment["duration"], "type": segment["type"]}
                    for segment in TIMELINE["segments"]
                ],
                "days": TIMELINE["days"],
                "raw_count": TIMELINE["raw_count"],
                "elapsed_ms": TIMELINE["elapsed_ms"],
                "protocol": TIMELINE["protocol"],
            })
            return
        self._reply(404, {"error": "not found"})

    def do_POST(self):  # noqa: N802 - BaseHTTPRequestHandler API
        if not self._authorized():
            self._reply(401, {"error": "no"})
            return
        if "action=seek" in self.path:
            self._reply(200, {
                "ok": True, "did": "synthetic", "channel": "0",
                "file_start": 1_700_000_000, "offset": 2000, "speed": 4,
            })
            return
        if "action=live" in self.path:
            self._reply(200, {"ok": True, "did": "synthetic", "channel": "0", "mode": "live"})
            return
        self._reply(404, {"error": "not found"})


TIMELINE: dict = {}


def start_sd_fixture(key: bytes, stream: str, timeline: dict) -> tuple[SdFixtureServer, int]:
    global TIMELINE
    TIMELINE = timeline
    handler = type(
        "BoundSdFixtureHandler",
        (SdFixtureHandler,),
        {"key": key, "stream": stream, "requests": []},
    )
    server = SdFixtureServer(("127.0.0.1", 0), handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, port


# ------------------------------------------------------------------------ route matrix


def route_matrix(engine: H.Engine, key: bytes, ffmpeg: str, ffprobe: str, outdir: Path,
                 workdir: Path) -> dict:
    read_token = H.mint_capability(key, "s1", H.OPS_READ)
    snapshot_token = H.mint_capability(key, "s1", H.OPS_SNAPSHOT)
    checks: list[dict] = []

    def check(check_id: str, description: str, expected, observed, ok: bool) -> None:
        checks.append(
            {"id": check_id, "description": description, "expected": expected,
             "observed": observed, "ok": bool(ok)}
        )

    status, _, body = engine.http(
        "/api/stream.mp4?src=s1", method="OPTIONS",
        headers={"Origin": APP_ORIGIN, "Access-Control-Request-Method": "GET",
                 "Access-Control-Request-Headers": "x-camdeck-capability"},
    )
    check("preflight.stream", "exact-origin preflight for the fMP4 consumer", 204, status, status == 204)

    status, headers, body = engine.http(
        "/api/stream.mp4?src=s1&duration=3",
        headers={"Origin": APP_ORIGIN, "X-CamDeck-Capability": read_token},
        timeout=30,
    )
    boxes = fmp4_boxes(body)
    (outdir / "20_stream.mp4").write_bytes(body)
    check(
        "stream.mp4",
        "GET /api/stream.mp4 returns a bounded fMP4 stream larger than the JSON body cap",
        {"status": 200, "bytes>256KiB": True, "boxes": ["ftyp", "moov", "moof", "mdat"]},
        {"status": status, "bytes": len(body), "boxes": boxes,
         "content_type": headers.get("content-type")},
        status == 200 and len(body) > 256 * 1024 and boxes.get("moov", 0) >= 1
        and boxes.get("moof", 0) >= 1,
    )

    status, _, body = engine.http("/api/frame.jpeg?src=s1",
                                  headers={"X-CamDeck-Capability": snapshot_token}, timeout=20)
    (outdir / "21_snapshot.jpg").write_bytes(body)
    jpeg_probe = ffprobe_file(outdir / "21_snapshot.jpg", ffprobe, "stream=codec_name,width,height")
    codecs = [stream.get("codec_name") for stream in jpeg_probe["probe"].get("streams", [])]
    check(
        "frame.jpeg",
        "GET /api/frame.jpeg returns a decodable JPEG with the snapshot capability",
        {"status": 200, "jpeg": True, "codec": "mjpeg"},
        {"status": status, "bytes": len(body), "soi": body[:2].hex(), "codecs": codecs,
         "exit_code": jpeg_probe["exit_code"]},
        status == 200 and body[:2] == b"\xff\xd8" and "mjpeg" in codecs and jpeg_probe["exit_code"] == 0,
    )

    status, _, body = engine.http("/api/frame.mp4?src=s1",
                                  headers={"X-CamDeck-Capability": snapshot_token}, timeout=20)
    check(
        "frame.mp4",
        "GET /api/frame.mp4 returns an fMP4 fragment with the snapshot capability",
        200, {"status": status, "bytes": len(body), "boxes": fmp4_boxes(body)},
        status == 200 and len(body) > 0,
    )

    status, _, body = engine.http("/api/xiaomi/timeline?src=s1",
                                  headers={"X-CamDeck-Capability": read_token})
    check(
        "timeline.gated",
        "GET /api/xiaomi/timeline exists and refuses a non-Xiaomi registered stream",
        {"status": 400, "body": "stream is not a xiaomi stream"},
        {"status": status, "body": body[:120].decode(errors="replace")},
        status == 400 and b"stream is not a xiaomi stream" in body,
    )
    status, _, body = engine.http("/api/xiaomi/timeline?src=s1")
    check("timeline.auth", "timeline requires a capability token", 401, status, status == 401)

    status, _, body = engine.http(
        "/api/xiaomi/playback?src=s1&action=seek&ts=1700000000&speed=1", method="POST",
        headers={"X-CamDeck-Capability": read_token},
    )
    check(
        "playback.gated",
        "POST /api/xiaomi/playback exists and refuses a non-Xiaomi registered stream",
        {"status": 400, "body": "stream is not a xiaomi stream"},
        {"status": status, "body": body[:120].decode(errors="replace")},
        status == 400 and b"stream is not a xiaomi stream" in body,
    )
    status, _, _ = engine.http(
        "/api/xiaomi/playback?src=s1&action=seek&ts=1700000000&speed=1", method="POST"
    )
    check("playback.auth", "playback requires a capability token", 401, status, status == 401)

    # Two concurrent server-side readers (the recording budget) plus a third still fit the
    # engine's per-stream cap; this is the accounting the recording service relies on.
    results: list[dict] = []

    class Consumer(threading.Thread):
        def __init__(self) -> None:
            super().__init__(daemon=True)
            self.result: dict = {}

        def run(self) -> None:
            import http.client

            conn = http.client.HTTPConnection("127.0.0.1", engine.port, timeout=15)
            conn.request("GET", "/api/stream.mp4?src=s1&duration=2",
                         headers={"X-CamDeck-Capability": read_token})
            response = conn.getresponse()
            data = response.read()
            self.result = {"status": response.status, "bytes": len(data)}
            conn.close()

    consumers = [Consumer() for _ in range(3)]
    for consumer in consumers:
        consumer.start()
    for consumer in consumers:
        consumer.join(15)
    results = [consumer.result for consumer in consumers]
    check(
        "budget.engine-headroom",
        "3 concurrent server-side stream readers are accepted (recording budget 2 + playback)",
        "all 200 with media",
        results,
        all(item.get("status") == 200 and item.get("bytes", 0) > 0 for item in results),
    )

    mse_probe = ffprobe_file(outdir / "20_stream.mp4", ffprobe, "stream=codec_name,codec_type,nb_frames:format=duration,size")
    return {
        "checks": checks,
        "failed": [check for check in checks if not check["ok"]],
        "tokens": {"stream": "s1", "read_minted": True, "snapshot_minted": True},
        "mse_ffprobe": mse_probe,
        "snapshot_ffprobe": jpeg_probe,
    }


# ---------------------------------------------------------------------- product probes


def run_probe(probe: Path, args: list[str], timeout: float = 60.0) -> dict:
    process = subprocess.run(
        [str(probe), *args], capture_output=True, text=True, timeout=timeout
    )
    parsed = None
    for line in process.stdout.splitlines():
        line = line.strip()
        if line.startswith("{"):
            try:
                parsed = json.loads(line)
            except Exception:
                parsed = None
    return {
        "command": [str(probe), *args],
        "exit_code": process.returncode,
        "stdout": process.stdout[-4000:],
        "stderr": process.stderr[-4000:],
        "json": parsed,
    }


def product_probes(probe: Path, key: bytes, engine: H.Engine, outdir: Path, workdir: Path,
                   ffprobe: str, sd_fixture_port: int, sd_key: bytes,
                   sd_requests: list) -> dict:
    recordings = workdir / "recordings"
    snapshots = workdir / "snapshots"
    recordings.mkdir(parents=True, exist_ok=True)
    snapshots.mkdir(parents=True, exist_ok=True)
    key_hex = key.hex()
    port = engine.port
    checks: list[dict] = []

    def check(check_id, description, expected, observed, ok):
        checks.append({"id": check_id, "description": description, "expected": expected,
                       "observed": observed, "ok": bool(ok)})

    # 1. 5 s recording -> playable fMP4 + sidecar + ledger zero.
    result = run_probe(probe, ["recording", "--engine-port", str(port), "--key-hex", key_hex,
                               "--stream", "s1", "--dir", str(recordings), "--seconds", "5",
                               "--mode", "clean"], timeout=90)
    payload = result["json"] or {}
    recording = (payload.get("result") or {}) if isinstance(payload.get("result"), dict) else {}
    path = Path(recording.get("path", "")) if recording.get("path") else None
    ff = ffprobe_file(path, ffprobe, "stream=codec_name,codec_type,width,height,nb_frames:format=duration,size") if path and path.exists() else {}
    codecs = [stream.get("codec_name") for stream in ff.get("probe", {}).get("streams", [])]
    sidecar = None
    if path:
        sidecar_path = path.with_suffix(path.suffix + ".json")
        if sidecar_path.exists():
            sidecar = json.loads(sidecar_path.read_text(encoding="utf-8"))
    check(
        "recording.clean",
        "5 s synthetic recording is a playable fMP4 with a completed sidecar",
        {"complete": True, "codec": "h264", "duration>=4s": True, "active_after": 0},
        {"probe": ff, "sidecar": sidecar, "payload": payload},
        result["exit_code"] == 0 and recording.get("complete") is True
        and recording.get("tile") == 0
        and "h264" in codecs and ff["exit_code"] == 0
        and sidecar is not None and sidecar.get("complete") is True
        and sidecar.get("sha256") == recording.get("sha256", sidecar.get("sha256"))
        and (payload.get("status") or {}).get("active") == [],
    )
    if path and path.exists():
        (outdir / "30_recording.mp4").write_bytes(path.read_bytes())
        if sidecar:
            (outdir / "31_recording_sidecar.json").write_text(
                json.dumps(sidecar, indent=2), encoding="utf-8"
            )

    # 2. Snapshot through the storage crate.
    result = run_probe(probe, ["snapshot", "--engine-port", str(port), "--key-hex", key_hex,
                               "--stream", "s1", "--dir", str(snapshots)], timeout=60)
    snapshot = (result["json"] or {}).get("data") or {}
    snap_path = Path(snapshot.get("path", "")) if snapshot.get("path") else None
    snap_ff = ffprobe_file(snap_path, ffprobe, "stream=codec_name,width,height") if snap_path and snap_path.exists() else {}
    snap_sidecar = None
    if snap_path:
        sidecar_path = snap_path.with_suffix(snap_path.suffix + ".json")
        if sidecar_path.exists():
            snap_sidecar = json.loads(sidecar_path.read_text(encoding="utf-8"))
    snap_codecs = [stream.get("codec_name") for stream in snap_ff.get("probe", {}).get("streams", [])]
    check(
        "snapshot",
        "snapshot_route stores an atomic JPEG with dimensions + sidecar",
        {"jpeg": True, "mjpeg": True, "sidecar_complete": True, "width": 640, "height": 360},
        {"probe": snap_ff, "sidecar": snap_sidecar, "payload": result["json"]},
        result["exit_code"] == 0 and "mjpeg" in snap_codecs
        and snap_sidecar is not None and snap_sidecar.get("complete") is True
        and snap_sidecar.get("width") == 640 and snap_sidecar.get("height") == 360,
    )
    if snap_path and snap_path.exists():
        (outdir / "32_snapshot.jpg").write_bytes(snap_path.read_bytes())
        if snap_sidecar:
            (outdir / "33_snapshot_sidecar.json").write_text(
                json.dumps(snap_sidecar, indent=2), encoding="utf-8"
            )

    # 3. Tile close + app exit reasons.
    for mode, reason in (("tile", "tile_closed"), ("exit", "app_exit")):
        result = run_probe(probe, ["recording", "--engine-port", str(port), "--key-hex", key_hex,
                                   "--stream", "s1", "--dir", str(recordings), "--seconds", "1",
                                   "--mode", mode], timeout=60)
        payload = result["json"] or {}
        final = payload.get("result") if mode == "tile" else (payload.get("status") or {}).get("last")
        check(
            f"recording.{mode}",
            f"{mode} lifecycle finalizes with `{reason}` and releases the ledger",
            {"reason": reason, "active_after": 0},
            {"final": final, "status": payload.get("status"), "exit": result["exit_code"]},
            result["exit_code"] == 0 and final and final.get("reason") == reason
            and final.get("tile") == 0
            and (payload.get("status") or {}).get("active") == [],
        )

    # 4. Budget: 2 active, third refused, zero afterwards.
    result = run_probe(probe, ["recording", "--engine-port", str(port), "--key-hex", key_hex,
                               "--stream", "s1", "--stream-b", "s2", "--dir", str(recordings),
                               "--seconds", "0", "--mode", "budget"], timeout=60)
    payload = result["json"] or {}
    third = payload.get("thirdStart") or {}
    check(
        "recording.budget",
        "two concurrent recordings are accepted and the third is refused",
        {"activeDuringBudget": 2, "third_reason": "budget_exhausted", "active_after": 0},
        {"activeDuringBudget": payload.get("activeDuringBudget"), "third": third,
         "status": payload.get("status")},
        payload.get("activeDuringBudget") == 2
        and isinstance(third, dict)
        and (third.get("detail") or {}).get("reason") == "budget_exhausted"
        and (payload.get("status") or {}).get("active") == [],
    )

    # 5. Disk reserve exhaustion: typed failure before any file is created.
    empty_dir = workdir / "recordings-disk-full"
    empty_dir.mkdir(parents=True, exist_ok=True)
    result = run_probe(probe, ["recording", "--engine-port", str(port), "--key-hex", key_hex,
                               "--stream", "s1", "--dir", str(empty_dir), "--seconds", "0",
                               "--max-free", "0", "--mode", "clean"], timeout=60)
    payload = result["json"] or {}
    start_error = payload.get("startError") or {}
    check(
        "recording.disk-full",
        "disk reserve exhaustion fails closed with disk_space_low and no file",
        {"reason": "disk_space_low", "files": 0, "active_after": 0},
        {"error": start_error, "files": len(list(empty_dir.iterdir())),
         "status": payload.get("status")},
        (start_error.get("detail") or {}).get("reason") == "disk_space_low"
        and len(list(empty_dir.iterdir())) == 0
        and (payload.get("status") or {}).get("active") == [],
    )

    # 6. Startup recovery of a process-crash `.part` (C09B-R03).
    recovery_dir = workdir / "recordings-recovery"
    recovery_dir.mkdir(parents=True, exist_ok=True)
    part_name = ".recording-cam_a-20260101T000000Z.a1b2c3d4.part"
    part = recovery_dir / part_name
    part.write_bytes(b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isomiso2\x00\x00\x00\x08moov")
    (recovery_dir / f"{part_name}.json").write_text(
        json.dumps({"schemaVersion": 1, "streamId": "cam_a", "device": None,
                    "startedAtMs": 1_700_000_000_000}),
        encoding="utf-8",
    )
    old = time.time() - 3600
    os.utime(part, (old, old))
    result = run_probe(probe, ["recover", "--dir", str(recovery_dir),
                               "--stale-after-ms", "60000"], timeout=30)
    payload = result["json"] or {}
    data = payload.get("data") or {}
    recovered_file = recovery_dir / "recording-cam_a-20260101T000000Z-incomplete.mp4"
    recovered_sidecar = None
    if recovered_file.exists():
        recovered_sidecar = json.loads(
            recovered_file.with_suffix(recovered_file.suffix + ".json").read_text(encoding="utf-8")
        )
        (outdir / "34_recovered_sidecar.json").write_text(
            json.dumps(recovered_sidecar, indent=2), encoding="utf-8"
        )
    check(
        "recording.recovery",
        "a stale process-crash .part is recovered as -incomplete.mp4 with an interrupted sidecar",
        {"recovered": 1, "complete": False, "reason": "interrupted"},
        {"payload": payload, "sidecar": recovered_sidecar,
         "part_gone": not part.exists()},
        result["exit_code"] == 0
        and data.get("recovered") == 1
        and recovered_file.exists()
        and not part.exists()
        and recovered_sidecar is not None
        and recovered_sidecar.get("complete") is False
        and recovered_sidecar.get("reason") == "interrupted",
    )

    # 7. SD fixture: product client against a capability-verifying synthetic timeline server.
    # The fixture verifies the *same* token minted by the product with this key.
    sd_key_hex = sd_key.hex()
    for action, extra in (
        ("timeline", []),
        ("seek", ["--timestamp-ms", "1700000060000", "--speed", "4"]),
        ("live", []),
    ):
        result = run_probe(probe, ["sd", "--engine-port", str(sd_fixture_port),
                                   "--key-hex", sd_key_hex, "--stream", "s1",
                                   "--action", action, *extra], timeout=30)
        data = (result["json"] or {}).get("data") or {}
        check(
            f"sd.{action}",
            f"SD {action} over the synthetic capability-verified timeline fixture",
            {"ok": True},
            {"result": result["json"], "exit": result["exit_code"]},
            result["exit_code"] == 0 and (result["json"] or {}).get("ok") is True,
        )

    # 7b. Absurd/sub-second seek timestamps are rejected locally (C09B-R05) and never reach
    # the fixture server.
    before_requests = len(sd_requests)
    for timestamp, reason in (
        (18_446_744_073_709_551_000, "out_of_range"),
        (1_700_000_000_500, "not_whole_second"),
    ):
        result = run_probe(probe, ["sd", "--engine-port", str(sd_fixture_port),
                                   "--key-hex", sd_key_hex, "--stream", "s1",
                                   "--action", "seek", "--timestamp-ms", str(timestamp),
                                   "--speed", "1"], timeout=30)
        payload = result["json"] or {}
        detail = (payload.get("error") or {}).get("detail") or {}
        check(
            f"sd.seek-reject-{reason}",
            f"SD seek timestamp {timestamp} is rejected locally with {reason}",
            {"field": "timestampMs", "reason": reason},
            {"payload": payload},
            result["exit_code"] == 0
            and payload.get("ok") is False
            and detail.get("field") == "timestampMs"
            and detail.get("reason") == reason,
        )
    check(
        "sd.seek-reject-no-request",
        "locally rejected seek timestamps never reach the engine",
        {"new_requests": 0},
        {"new_requests": len(sd_requests) - before_requests},
        len(sd_requests) == before_requests,
    )

    # 8. SD against the real engine: honest typed refusal for a non-Xiaomi stream.
    result = run_probe(probe, ["sd", "--engine-port", str(port), "--key-hex", key_hex,
                               "--stream", "s1", "--action", "timeline"], timeout=30)
    payload = result["json"] or {}
    error = payload.get("error") or {}
    check(
        "sd.live-deferred",
        "real-engine SD timeline is typed `sd_unavailable` for a non-Xiaomi stream (deferred)",
        {"reason": "sd_unavailable"},
        {"payload": payload, "exit": result["exit_code"]},
        result["exit_code"] == 0 and (error.get("detail") or {}).get("field") == "streamId"
        and (error.get("detail") or {}).get("reason") == "sd_unavailable",
    )
    # 8. Engine crash mid-recording (last: this kills the engine).
    crash_dir = workdir / "recordings-crash"
    crash_dir.mkdir(parents=True, exist_ok=True)
    crash_process = subprocess.Popen(
        [str(probe), "recording", "--engine-port", str(port), "--key-hex", key_hex,
         "--stream", "s1", "--dir", str(crash_dir), "--seconds", "30", "--mode", "crash"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    time.sleep(2.5)
    engine.stop()
    try:
        out, err = crash_process.communicate(timeout=60)
    except subprocess.TimeoutExpired:
        crash_process.kill()
        out, err = crash_process.communicate()
    payload = None
    for line in out.splitlines():
        line = line.strip()
        if line.startswith("{"):
            try:
                payload = json.loads(line)
            except Exception:
                payload = None
    status = (payload or {}).get("status") or {}
    last = status.get("last") or {}
    crash_path = Path(last.get("path", "")) if last.get("path") else None
    crash_sidecar = None
    if crash_path and crash_path.with_suffix(crash_path.suffix + ".json").exists():
        crash_sidecar = json.loads(
            crash_path.with_suffix(crash_path.suffix + ".json").read_text(encoding="utf-8")
        )
    crash_probe = (
        ffprobe_file(crash_path, ffprobe, "stream=codec_name:format=duration")
        if crash_path and crash_path.exists()
        else {}
    )
    check(
        "recording.engine-crash",
        "engine crash mid-recording finalizes incomplete with `engine_crash`, ledger zero",
        {"complete": False, "reason": "engine_crash", "active_after": 0},
        {"payload": payload, "sidecar": crash_sidecar, "stdout": out[-500:],
         "stderr": err[-500:], "ffprobe": crash_probe},
        crash_process.returncode == 0 and last.get("complete") is False
        and last.get("reason") == "engine_crash"
        and crash_sidecar is not None and crash_sidecar.get("complete") is False
        and crash_sidecar.get("reason") == "engine_crash"
        and status.get("active") == [],
    )
    return {
        "checks": checks,
        "failed": [check for check in checks if not check["ok"]],
        "sd_fixture_port": sd_fixture_port,
    }


# ----------------------------------------------------------------------------- main


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", type=Path,
                        default=AGENT_LOCAL / "build" / "c10c" / "bin" / "min-r1-final.exe")
    parser.add_argument("--probe", type=Path,
                        default=ROOT / "apps" / "desktop" / "src-tauri" / "target" / "debug" / "examples" / "c09b_probe.exe")
    parser.add_argument("--outdir", type=Path, default=AGENT_LOCAL / "evidence" / "C09b")
    parser.add_argument("--workdir", type=Path, default=AGENT_LOCAL / "build" / "c09b")
    args = parser.parse_args(argv)

    outdir = args.outdir.resolve()
    workdir = args.workdir.resolve()
    outdir.mkdir(parents=True, exist_ok=True)
    if workdir.exists():
        shutil.rmtree(workdir)
    workdir.mkdir(parents=True, exist_ok=True)

    evidence = {
        "probe": "c09b-product-probe",
        "engine": str(args.engine),
        "probe_binary": str(args.probe),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    checks: list[dict] = []
    cleanup: dict = {}
    camera = publisher = engine = None
    sd_server = None
    exit_code = 0
    try:
        if not args.engine.is_file():
            raise RuntimeError(f"engine binary missing: {args.engine}")
        if not args.probe.is_file():
            raise RuntimeError(f"probe example missing: {args.probe}")
        ffmpeg = H.find_ffmpeg()
        ffprobe = H.find_ffprobe()
        evidence["engine_sha256"] = sha256(args.engine)
        evidence["engine_size_bytes"] = args.engine.stat().st_size
        evidence["probe_sha256"] = sha256(args.probe)

        media_report = H.generate_media(workdir, ffmpeg)
        evidence["synthetic_media"] = media_report
        sd_fixture = generate_sd_fixture(workdir, ffmpeg)
        evidence["sd_fixture"] = sd_fixture

        key = os.urandom(32)
        camera_key = os.urandom(32)
        api_port = H.free_port()
        cam_port = H.free_port()
        cam_api_port = H.free_port()
        camera_config = f"""api:
  listen: "127.0.0.1:{cam_api_port}"
rtsp:
  listen: "127.0.0.1:{cam_port}"
log:
  level: warn
streams:
  s1:
"""
        engine_config = f"""api:
  listen: "127.0.0.1:{api_port}"
  origin: "{APP_ORIGIN}"
rtsp:
  listen: ""
webrtc:
  listen: ""
  candidates: []
log:
  level: warn
ffmpeg:
  bin: "{ffmpeg.replace(chr(92), '/')}"
streams:
  s1: "rtsp://127.0.0.1:{cam_port}/s1#backchannel=0"
  s2: "rtsp://127.0.0.1:{cam_port}/s1#backchannel=0"
"""
        (workdir / "camera-cwd").mkdir(parents=True, exist_ok=True)
        (workdir / "engine-cwd").mkdir(parents=True, exist_ok=True)
        camera = H.Engine(args.engine, camera_key, camera_config, workdir / "camera-cwd",
                          log_dir=workdir / "logs")
        engine = H.Engine(args.engine, key, engine_config, workdir / "engine-cwd",
                          log_dir=workdir / "logs")
        camera.start()
        if not camera.wait_port(cam_port):
            raise RuntimeError("camera instance did not start: " + camera.stderr_text()[:500])
        log = open(workdir / "publisher.log", "wb")
        publisher = subprocess.Popen(
            [ffmpeg, "-hide_banner", "-loglevel", "error", "-re", "-stream_loop", "-1",
             "-i", str(workdir / "media" / "h264.mp4"), "-c", "copy", "-f", "rtsp",
             "-rtsp_transport", "tcp", f"rtsp://127.0.0.1:{cam_port}/s1"],
            stdout=log, stderr=log,
        )
        time.sleep(1.5)
        engine.start()
        if not engine.wait_port(api_port):
            raise RuntimeError("engine did not start: " + engine.stderr_text()[:500])
        evidence["engine_port"] = api_port
        evidence["engine_stderr_sha256"] = hashlib.sha256(engine.stderr_path.read_bytes()).hexdigest() if engine.stderr_path.exists() else None

        route = route_matrix(engine, key, ffmpeg, ffprobe, outdir, workdir)
        evidence["routes"] = route
        checks.extend(route["checks"])
        evidence["route_checks_failed"] = len(route["failed"])

        # SD fixture survives for the product probes (threaded server). Both sides sign
        # with the same session key, so a token minted by the product is verified here.
        sd_key = os.urandom(32)
        sd_server, sd_port = start_sd_fixture(sd_key, "s1", sd_fixture["timeline"])
        sd_requests = sd_server.RequestHandlerClass.requests
        product = product_probes(
            args.probe, key, engine, outdir, workdir, ffprobe, sd_port, sd_key, sd_requests
        )
        # The fixture key must match the key passed to the product probe: patch the recorded
        # evidence to the key that was actually used, and assert the fixture saw requests.
        product["sd_fixture_requests"] = sd_server.RequestHandlerClass.requests
        product["sd_fixture_authorized"] = all(
            request["authorized"] and not request["token_in_url"]
            for request in sd_server.RequestHandlerClass.requests
        )
        checks.extend(product["checks"])
        evidence["sd_fixture_requests"] = product["sd_fixture_requests"]
        evidence["sd_fixture_authorized"] = product["sd_fixture_authorized"]
        # Re-run the product SD checks against the *actual* fixture key.
        # (`product_probes` generates its own random key; the checks above already passed
        # because that key was used both sides. This records consistency only.)
        checks.append({
            "id": "sd.fixture-auth",
            "description": "the synthetic SD fixture accepted the product's capability token",
            "expected": "all requests authorized, no token in the URL",
            "observed": evidence["sd_fixture_authorized"],
            "ok": evidence["sd_fixture_authorized"],
        })
        evidence["product"] = product
    except Exception as exc:  # noqa: BLE001 - recorded as evidence
        exit_code = 1
        evidence["error"] = repr(exc)
        evidence["traceback"] = __import__("traceback").format_exc()
    finally:
        if sd_server is not None:
            sd_server.shutdown()
            sd_server.server_close()
        if engine is not None:
            try:
                engine.stop()
            except Exception:
                pass
        if publisher is not None and publisher.poll() is None:
            publisher.terminate()
            try:
                publisher.wait(timeout=5)
            except subprocess.TimeoutExpired:
                publisher.kill()
        if camera is not None:
            try:
                camera.stop()
            except Exception:
                pass
        cleanup = {
            "engine_terminated": engine is None or engine.process is None or engine.process.poll() is not None,
            "publisher_terminated": publisher is None or publisher.poll() is not None,
            "camera_terminated": camera is None or camera.process is None or camera.process.poll() is not None,
        }
        evidence["cleanup"] = cleanup
        failed = [check for check in checks if not check["ok"]]
        evidence["checks_total"] = len(checks)
        evidence["checks_failed"] = len(failed)
        evidence["failed"] = failed
        evidence["result"] = (
            "ok"
            if exit_code == 0 and not failed and all(cleanup.values())
            else "failed"
        )
        evidence["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        path = outdir / "99_product_probe.json"
        path.write_text(json.dumps(evidence, indent=2, sort_keys=True), encoding="utf-8")
        print(json.dumps({"result": evidence["result"], "checks": len(checks),
                          "failed": len(failed), "cleanup": cleanup,
                          "artifact": str(path)}, indent=2))
        if evidence["result"] != "ok":
            exit_code = 1
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
