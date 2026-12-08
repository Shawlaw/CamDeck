#!/usr/bin/env python3
"""C09 storage verification: recording + snapshot artifacts checked with ffprobe.

Synthetic media only (ffmpeg `testsrc` / `testsrc2`): no real camera, device or account.
Every step records its command line and exit code; the summary is written as JSON next to
the raw logs so a reviewer can replay the exact commands.

Usage:
    python scripts/integration/c09_storage_verify.py \
        --evidence .agent-local/evidence/C09/storage \
        [--work .agent-local/build/c09/storage]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CHECKS: list[dict] = []


def record(name: str, command: list[str], exit_code: int, stdout: str, stderr: str) -> None:
    CHECKS.append(
        {
            "name": name,
            "command": command,
            "exitCode": exit_code,
            "stdout": stdout[-8000:],
            "stderr": stderr[-8000:],
        }
    )


def run(name: str, command: list[str], cwd: Path | None = None, timeout: int = 180) -> subprocess.CompletedProcess:
    started = time.time()
    result = subprocess.run(
        command,
        cwd=str(cwd or REPO),
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    record(name, command, result.returncode, result.stdout, result.stderr)
    print(f"[{name}] exit={result.returncode} ({time.time() - started:.1f}s)")
    return result


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def fail(message: str) -> None:
    print(f"FAIL: {message}", file=sys.stderr)
    CHECKS.append({"name": "assertion", "message": message, "exitCode": 1})
    finalize(1)
    raise SystemExit(1)


def finalize(exit_code: int) -> None:
    summary = {
        "script": "scripts/integration/c09_storage_verify.py",
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "exitCode": exit_code,
        "checks": CHECKS,
    }
    evidence = ARGS.evidence
    evidence.mkdir(parents=True, exist_ok=True)
    (evidence / "99_summary.json").write_text(json.dumps(summary, indent=1), encoding="utf-8")
    print(f"summary: {evidence / '99_summary.json'}")


def parse_json_lines(stdout: str) -> dict[str, dict]:
    artifacts = {}
    for line in stdout.splitlines():
        line = line.strip()
        if line.startswith("{"):
            document = json.loads(line)
            artifacts[document["kind"]] = document
    return artifacts


def ffprobe(path: Path, extra: list[str] | None = None) -> dict:
    command = [
        ARGS.ffprobe,
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]
    command.extend(extra or [])
    command.append(str(path))
    result = run(f"ffprobe:{path.name}", command)
    if result.returncode != 0:
        fail(f"ffprobe failed for {path}: {result.stderr}")
    return json.loads(result.stdout)


def main() -> int:
    global ARGS
    ARGS.evidence.mkdir(parents=True, exist_ok=True)
    work = ARGS.work
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)
    storage_dir = work / "library"
    storage_dir.mkdir()

    # 1. Build the probe example.
    build = run(
        "cargo-build-example",
        ["cargo", "build", "-p", "camdeck-storage", "--example", "media_roundtrip"],
    )
    if build.returncode != 0:
        fail("storage example did not build")
    example = REPO / "target" / "debug" / "examples" / "media_roundtrip.exe"
    if not example.exists():
        example = REPO / "target" / "debug" / "examples" / "media_roundtrip"
    if not example.exists():
        fail(f"example binary missing at {example}")

    # 2. Synthetic fragmented MP4 (4 s, 320x240, H.264) and one JPEG (640x480).
    fmp4 = work / "synthetic-fragmented.mp4"
    jpeg = work / "synthetic-frame.jpg"
    generated = run(
        "ffmpeg-generate-fmp4",
        [
            ARGS.ffmpeg,
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=15",
            "-t",
            "4",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "frag_keyframe+empty_moov",
            "-f",
            "mp4",
            "-y",
            str(fmp4),
        ],
    )
    if generated.returncode != 0 or not fmp4.exists():
        fail("ffmpeg could not generate the synthetic fMP4")
    generated_jpeg = run(
        "ffmpeg-generate-jpeg",
        [
            ARGS.ffmpeg,
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=640x480:rate=1",
            "-frames:v",
            "1",
            "-q:v",
            "2",
            "-y",
            str(jpeg),
        ],
    )
    if generated_jpeg.returncode != 0 or not jpeg.exists():
        fail("ffmpeg could not generate the synthetic JPEG")

    # 3. Round-trip through the storage crate (recording + snapshot).
    roundtrip = run(
        "storage-roundtrip",
        [
            str(example),
            "--dir",
            str(storage_dir),
            "--fmp4",
            str(fmp4),
            "--jpeg",
            str(jpeg),
            "--duration-ms",
            "4000",
        ],
    )
    if roundtrip.returncode != 0:
        fail(f"storage round-trip failed: {roundtrip.stderr}")
    artifacts = parse_json_lines(roundtrip.stdout)
    if "recording" not in artifacts or "snapshot" not in artifacts:
        fail(f"round-trip did not report both artifacts: {artifacts}")
    recording = artifacts["recording"]
    snapshot = artifacts["snapshot"]

    # 4. ffprobe the recorded MP4: real decode metadata, not our own claim.
    recorded_path = Path(recording["path"])
    if not recorded_path.exists():
        fail(f"recorded file missing: {recorded_path}")
    probe = ffprobe(recorded_path)
    streams = probe.get("streams", [])
    video = next((stream for stream in streams if stream.get("codec_type") == "video"), None)
    if not video:
        fail("recorded MP4 has no video stream")
    if video.get("codec_name") != "h264":
        fail(f"recorded codec is {video.get('codec_name')}, expected h264")
    if video.get("width") != 320 or video.get("height") != 240:
        fail(f"recorded dimensions {video.get('width')}x{video.get('height')} != 320x240")
    duration = float(probe.get("format", {}).get("duration", "0"))
    if not 3.0 <= duration <= 5.0:
        fail(f"recorded duration {duration}s outside the 3-5 s window for a 4 s source")
    if recording["sha256"] != sha256(recorded_path):
        fail("recording sidecar hash does not match the media file")
    if not recording["complete"]:
        fail("recording was finalized incomplete")
    (ARGS.evidence / "10_ffprobe_recording.json").write_text(
        json.dumps(probe, indent=1), encoding="utf-8"
    )

    # 5. ffprobe the JPEG and compare dimensions with the sidecar/storage result.
    jpeg_probe = ffprobe(Path(snapshot["path"]))
    jpeg_video = next(
        (stream for stream in jpeg_probe.get("streams", []) if stream.get("codec_type") == "video"),
        None,
    )
    if not jpeg_video:
        fail("snapshot JPEG has no video stream")
    if (jpeg_video.get("width"), jpeg_video.get("height")) != (640, 480):
        fail(f"JPEG dimensions {jpeg_video.get('width')}x{jpeg_video.get('height')} != 640x480")
    if (snapshot["width"], snapshot["height"]) != (640, 480):
        fail("snapshot metadata dimensions are wrong")
    if snapshot["sha256"] != sha256(Path(snapshot["path"])):
        fail("snapshot sidecar hash does not match the JPEG")
    (ARGS.evidence / "11_ffprobe_snapshot.json").write_text(
        json.dumps(jpeg_probe, indent=1), encoding="utf-8"
    )

    # 6. Sidecars must not contain secret-shaped fields.
    for artifact in (recording, snapshot):
        sidecar = Path(artifact["metadataPath"])
        text = sidecar.read_text(encoding="utf-8").lower()
        if not sidecar.exists():
            fail(f"sidecar missing: {sidecar}")
        for forbidden in ("token", "capability", "passtoken", "servicetoken", "ssecurity", "cookie"):
            if forbidden in text:
                fail(f"sidecar {sidecar.name} contains forbidden field text {forbidden}")
        json.loads(text)

    # 7. Failure path: disk reserve exhausted must fail closed before writing.
    low_disk = run(
        "failure-disk-full",
        [
            str(example),
            "--dir",
            str(storage_dir),
            "--fmp4",
            str(fmp4),
            "--free-bytes",
            "0",
        ],
    )
    if low_disk.returncode != 5 or "disk_space_low" not in low_disk.stderr:
        fail(f"disk-full path did not fail closed as expected: {low_disk.returncode} {low_disk.stderr}")

    # 8. Failure path: a picked path that is not a directory must be refused.
    not_a_dir = run(
        "failure-not-a-directory",
        [str(example), "--dir", str(fmp4), "--jpeg", str(jpeg), "--read-only-dir-check"],
    )
    if not_a_dir.returncode != 3 or "not_directory" not in not_a_dir.stderr:
        fail(f"non-directory root did not fail closed: {not_a_dir.returncode} {not_a_dir.stderr}")

    # 9. Evidence: hashes of the generated artifacts (not committed).
    manifest = {
        "recording": {
            "bytes": recorded_path.stat().st_size,
            "sha256": sha256(recorded_path),
        },
        "snapshot": {
            "bytes": Path(snapshot["path"]).stat().st_size,
            "sha256": sha256(Path(snapshot["path"])),
        },
        "syntheticSource": {"bytes": fmp4.stat().st_size, "sha256": sha256(fmp4)},
    }
    (ARGS.evidence / "20_artifact_hashes.json").write_text(
        json.dumps(manifest, indent=1), encoding="utf-8"
    )
    finalize(0)
    print("PASS: storage recording/snapshot verification")
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--evidence", required=True, type=Path)
    parser.add_argument(
        "--work",
        type=Path,
        default=REPO / ".agent-local" / "build" / "c09" / "storage-verify",
    )
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    ARGS = parser.parse_args()
    sys.exit(main())
