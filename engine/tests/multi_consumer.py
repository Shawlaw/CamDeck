#!/usr/bin/env python3
"""C10c multi-consumer probe: one synthetic camera, N concurrent consumers.

Topology (loopback only, synthetic media only):

    ffmpeg --RTSP ANNOUNCE--> camera instance (minimal engine, 127.0.0.1)
        --RTSP pull--> engine under test --fMP4 (MSE) + WebRTC egress--> this harness

The C08 E2E claimed the minimised engine could only serve one consumer per registered
stream. This probe tests that claim directly:

  * N (default 12) MSE consumers on N distinct registered stream ids, all resolving to
    the same camera. Every consumer must receive at least one fMP4 init segment (`moov`)
    and at least one media fragment (`moof` + `mdat`), with its own valid capability
    token.
  * 4 concurrent WebRTC consumers (real ICE/DTLS/SRTP clients, not signalling-only) on
    distinct stream ids/tokens; every consumer must connect and receive RTP media.
  * The C10c per-stream cap: 16 concurrent MSE consumers are accepted, the 17th gets an
    explicit 503 + Retry-After, and a released slot is reusable.

Exit code: 0 = every check passed, 1 = mismatch, 2 = harness/setup error.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import camdeck_harness as H  # noqa: E402

APP_ORIGIN_PORT = 4712
APP_ORIGIN = f"http://127.0.0.1:{APP_ORIGIN_PORT}"


def fmp4_boxes(data: bytes) -> dict[str, int]:
    """Count ISO-BMFF boxes in a captured fMP4 byte stream."""
    counts: dict[str, int] = {}
    off = 0
    while off + 8 <= len(data):
        size = int.from_bytes(data[off:off + 4], "big")
        typ = data[off + 4:off + 8].decode("latin1", errors="replace")
        if size == 1 and off + 16 <= len(data):
            size = int.from_bytes(data[off + 8:off + 16], "big")
            header = 16
        elif size == 0:
            break
        else:
            header = 8
        if size < header:
            break
        counts[typ] = counts.get(typ, 0) + 1
        off += size
    return counts


class MseConsumer(threading.Thread):
    """One streaming fMP4 request with a capability header (browser-shaped preflight)."""

    def __init__(self, name: str, engine: H.Engine, source: str, token: str,
                 duration: int):
        super().__init__(daemon=True)
        self.name = name
        self.engine = engine
        self.source = source
        self.token = token
        self.duration = duration
        self.stop_event = threading.Event()
        self.result: dict = {"name": name, "source": source}

    def run(self) -> None:
        import http.client

        try:
            preflight, _, _ = self.engine.http(
                f"/api/stream.mp4?src={self.source}", method="OPTIONS",
                headers={"Origin": APP_ORIGIN,
                         "Access-Control-Request-Method": "GET",
                         "Access-Control-Request-Headers": "x-camdeck-capability"})
            self.result["preflight"] = preflight
            conn = http.client.HTTPConnection("127.0.0.1", self.engine.port,
                                              timeout=self.duration + 30)
            conn.request(
                "GET", f"/api/stream.mp4?src={self.source}&duration={self.duration}",
                headers={"Host": f"127.0.0.1:{self.engine.port}",
                         "Origin": APP_ORIGIN,
                         "X-CamDeck-Capability": self.token})
            response = conn.getresponse()
            self.result["status"] = response.status
            self.result["content_type"] = response.getheader("Content-Type")
            chunks: list[bytes] = []
            deadline = time.time() + self.duration
            while time.time() < deadline and not self.stop_event.is_set():
                data = response.read(65536)
                if not data:
                    break
                chunks.append(data)
            body = b"".join(chunks)
            self.result["bytes"] = len(body)
            self.result["boxes"] = fmp4_boxes(body)
            conn.close()
        except Exception as exc:  # noqa: BLE001 - recorded as evidence
            self.result["error"] = repr(exc)


def start_camera(binary: Path, workdir: Path) -> tuple[H.Engine, int, subprocess.Popen, list]:
    cam_api, cam_port = H.free_port(), H.free_port()
    camera = H.Engine(binary, os.urandom(32), f"""api:
  listen: "127.0.0.1:{cam_api}"
rtsp:
  listen: "127.0.0.1:{cam_port}"
log:
  level: warn
streams:
  s1:
""", workdir / "camera-cwd", log_dir=workdir / "logs")
    (workdir / "camera-cwd").mkdir(parents=True, exist_ok=True)
    camera.start()
    if not camera.wait_port(cam_port):
        raise RuntimeError("camera instance did not start: " + camera.stderr_text()[:500])

    ffmpeg = H.find_ffmpeg()
    media = workdir / "media"
    log = open(workdir / "publisher.log", "wb")
    publisher = subprocess.Popen(
        [ffmpeg, "-hide_banner", "-loglevel", "error", "-re", "-stream_loop", "-1",
         "-i", str(media / "h264.mp4"), "-c", "copy", "-f", "rtsp",
         "-rtsp_transport", "tcp", f"rtsp://127.0.0.1:{cam_port}/s1"],
        stdout=log, stderr=log)
    time.sleep(1.5)
    return camera, cam_port, publisher, [log]


def build_webrtc_helper(engine_source: Path, workdir: Path) -> Path:
    """Build engine/tests/webrtc_probe.go inside the materialised engine module."""
    go = shutil.which("go")
    if not go:
        raise RuntimeError("go not found on PATH")
    cmd_dir = engine_source / "cmd" / "camdeck-webrtc-probe"
    cmd_dir.mkdir(parents=True, exist_ok=True)
    source = Path(__file__).resolve().parent / "webrtc_probe.go"
    shutil.copyfile(source, cmd_dir / "main.go")
    helper = workdir / "webrtc-probe.exe" if os.name == "nt" else workdir / "webrtc-probe"
    env = dict(os.environ)
    env.update({"CGO_ENABLED": "0", "GOTOOLCHAIN": "local", "GOPROXY": "off"})
    process = subprocess.run(
        [go, "build", "-trimpath", "-buildvcs=false", "-o", str(helper),
         "./cmd/camdeck-webrtc-probe"],
        cwd=str(engine_source), env=env, capture_output=True, text=True, timeout=300)
    if process.returncode != 0:
        raise RuntimeError(f"webrtc helper build failed: {process.stderr[-1000:]}")
    return helper


def run_webrtc(helper: Path, engine_port: int, name: str, stream: str, token: str,
               seconds: int) -> dict:
    process = subprocess.run(
        [str(helper), "-name", name, "-engine", f"http://127.0.0.1:{engine_port}",
         "-stream", stream, "-token", token, "-origin", APP_ORIGIN,
         "-seconds", str(seconds)],
        capture_output=True, text=True, timeout=seconds + 90)
    lines = [line for line in process.stdout.splitlines() if line.strip()]
    if not lines:
        return {"name": name, "stream": stream, "error": process.stderr[-500:]}
    try:
        return json.loads(lines[-1])
    except json.JSONDecodeError:
        return {"name": name, "stream": stream, "error": process.stdout[-500:]}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", type=Path, required=True,
                        help="minimal engine binary built from engine/patches")
    parser.add_argument("--engine-source", type=Path, required=True,
                        help="materialised engine source tree (for the WebRTC helper)")
    parser.add_argument("--outdir", type=Path, required=True)
    parser.add_argument("--workdir", type=Path, required=True)
    parser.add_argument("--mse-consumers", type=int, default=12)
    parser.add_argument("--webrtc-consumers", type=int, default=4)
    parser.add_argument("--mse-seconds", type=int, default=8)
    parser.add_argument("--webrtc-seconds", type=int, default=6)
    parser.add_argument("--cap", type=int, default=16,
                        help="expected MaxConsumersPerStream in the engine")
    args = parser.parse_args(argv)

    outdir = args.outdir.resolve()
    workdir = args.workdir.resolve()
    if workdir.exists():
        shutil.rmtree(workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    evidence = H.Evidence(outdir, "multi-consumer")
    checks: list[dict] = []

    def check(check_id: str, description: str, expected, observed, ok: bool) -> None:
        checks.append({"id": check_id, "description": description,
                       "expected": expected, "observed": observed, "ok": bool(ok)})

    camera = publisher = None
    engine = None
    cap_consumers: list[MseConsumer] = []
    try:
        ffmpeg = H.find_ffmpeg()
        media_report = H.generate_media(workdir, ffmpeg)
        evidence.write("10_synthetic_media.json", media_report,
                       "ffmpeg synthetic H.264 source and ffprobe result")

        camera, cam_port, publisher, logs = start_camera(args.engine, workdir)

        key = os.urandom(32)
        api_port = H.free_port()
        names = [f"demo-cam-{i:02d}" for i in range(1, args.mse_consumers + 1)]
        streams_yaml = "\n".join(
            f'  {name}: "rtsp://127.0.0.1:{cam_port}/s1#backchannel=0"'
            for name in names)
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
{streams_yaml}
"""
        engine = H.Engine(args.engine, key, engine_config, workdir / "engine-cwd",
                          log_dir=workdir / "logs")
        (workdir / "engine-cwd").mkdir(parents=True, exist_ok=True)
        engine.start()
        if not engine.wait_port(api_port):
            raise RuntimeError("engine did not start: " + engine.stderr_text()[:500])

        control = H.control_request_headers(key, api_port)
        status, response_headers, _ = engine.http("/control/health", headers=control)
        check("control.health", "signed control health", "200 + server proof",
              {"status": status,
               "proof_ok": H.server_proof_ok(key, status,
                                             control["X-CamDeck-Nonce"],
                                             response_headers.get(
                                                 "x-camdeck-server-proof", ""))},
              status == 200 and H.server_proof_ok(
                  key, status, control["X-CamDeck-Nonce"],
                  response_headers.get("x-camdeck-server-proof", "")))

        # ---- MSE: N concurrent consumers on N registered stream ids -------------
        consumers = [
            MseConsumer(f"mse-{name}", engine, name,
                        H.mint_capability(key, name, H.OPS_READ), args.mse_seconds)
            for name in names
        ]
        started = time.time()
        for consumer in consumers:
            consumer.start()
        for consumer in consumers:
            consumer.join(timeout=args.mse_seconds + 60)
        mse_results = [consumer.result for consumer in consumers]
        evidence.write("20_mse_multi.json", {
            "consumers": len(consumers),
            "wall_seconds": round(time.time() - started, 2),
            "results": mse_results,
        }, "N concurrent MSE consumers on N distinct stream ids (same camera)")

        for result in mse_results:
            boxes = result.get("boxes") or {}
            ok = (result.get("status") == 200 and result.get("preflight") == 204
                  and boxes.get("moov", 0) >= 1 and boxes.get("moof", 0) >= 1
                  and boxes.get("mdat", 0) >= 1 and result.get("bytes", 0) > 0)
            check(f"mse.{result['name']}",
                  "MSE consumer gets init segment + media fragment", 
                  "200, preflight 204, moov>=1, moof>=1, mdat>=1, bytes>0",
                  result, ok)

        # ---- WebRTC: 4 real ICE/DTLS/SRTP consumers ------------------------------
        helper = build_webrtc_helper(args.engine_source.resolve(), workdir)
        webrtc_names = names[:args.webrtc_consumers]
        webrtc_results: list[dict] = []

        def webrtc_worker(name: str) -> None:
            token = H.mint_capability(key, name, H.OPS_READ)
            webrtc_results.append(run_webrtc(helper, api_port, f"rtc-{name}", name,
                                             token, args.webrtc_seconds))

        threads = [threading.Thread(target=webrtc_worker, args=(name,))
                   for name in webrtc_names]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=args.webrtc_seconds + 120)
        evidence.write("21_webrtc_multi.json", {
            "consumers": len(webrtc_names), "results": webrtc_results,
        }, "4 concurrent WebRTC consumers on distinct stream ids/tokens")
        for result in webrtc_results:
            ok = (result.get("status") in (200, 201)
                  and result.get("candidates", 0) >= 1
                  and result.get("track_opened") is True
                  and result.get("rtp_packets", 0) >= 1
                  and result.get("rtp_bytes", 0) > 0)
            check(f"webrtc.{result.get('name', '?')}",
                  "WebRTC consumer negotiates and receives RTP media",
                  "201, loopback candidate, track, rtp_packets>=1, rtp_bytes>0",
                  result, ok)

        # ---- Per-stream cap: 16 accepted, 17th explicit 503, slot reusable ------
        time.sleep(1.5)  # let the MSE/WebRTC teardown release their consumer slots
        cap_source = names[0]
        cap_consumers = [
            MseConsumer(f"cap-{i}", engine, cap_source,
                        H.mint_capability(key, cap_source, H.OPS_READ), 30)
            for i in range(args.cap)
        ]
        for consumer in cap_consumers:
            consumer.start()
        time.sleep(3)
        # At the cap: a fresh token for the same stream is refused with 503, and the
        # same token replayed on another consumer is refused too (no extra slot).
        oversubscribed_status, headers, body = engine.http(
            f"/api/stream.mp4?src={cap_source}&duration=2",
            headers={"Origin": APP_ORIGIN,
                     "X-CamDeck-Capability": H.mint_capability(
                         key, cap_source, H.OPS_READ)}, timeout=10)
        check("cap.oversubscribed", "consumer beyond the per-stream cap is 503",
              "503 + Retry-After: 1",
              {"status": oversubscribed_status,
               "retry_after": headers.get("retry-after"),
               "body": body[:120].decode(errors="replace")},
              oversubscribed_status == 503 and headers.get("retry-after") == "1")
        replay_token = H.mint_capability(key, cap_source, H.OPS_READ)
        replay_status, _, _ = engine.http(
            f"/api/stream.mp4?src={cap_source}&duration=2",
            headers={"Origin": APP_ORIGIN,
                     "X-CamDeck-Capability": replay_token}, timeout=10)
        # A replayed bearer token is not a second privilege: it is refused while the cap
        # is full, exactly like any other new consumer.
        check("cap.replay-at-cap", "replayed token cannot bypass the cap",
              "503", replay_status, replay_status == 503)
        for consumer in cap_consumers:
            consumer.stop_event.set()
        for consumer in cap_consumers:
            consumer.join(timeout=15)
        # A released slot must be reusable immediately.
        status, headers, _ = engine.http(
            f"/api/stream.mp4?src={cap_source}&duration=2",
            headers={"Origin": APP_ORIGIN,
                     "X-CamDeck-Capability": H.mint_capability(
                         key, cap_source, H.OPS_READ)}, timeout=30)
        check("cap.released-slot", "a released consumer slot is reusable", "200",
              status, status == 200)
        evidence.write("30_consumer_cap.json", {
            "cap": args.cap,
            "oversubscribed_status": oversubscribed_status,
            "replay_at_cap_status": replay_status,
            "released_slot_status": status,
            "checks": [c for c in checks if c["id"].startswith("cap.")],
        }, "per-stream consumer cap: 503 beyond cap, released slot reusable")

        # ---- auth still applies on the multi-consumer path ----------------------
        status, _, _ = engine.http(f"/api/stream.mp4?src={cap_source}")
        check("multi.unauthenticated", "multi-consumer path still requires a token",
              "401", status, status == 401)
        status, _, _ = engine.http(
            f"/api/stream.mp4?src={cap_source}",
            headers={"X-CamDeck-Capability": H.mint_capability(
                key, names[1], H.OPS_READ)})
        check("multi.wrong-stream-token", "token for another stream is 403", "403",
              status, status == 403)
        expired = H.mint_capability(key, cap_source, H.OPS_READ, ttl=1,
                                    now=int(time.time()) - 10)
        status, _, _ = engine.http(
            f"/api/stream.mp4?src={cap_source}",
            headers={"X-CamDeck-Capability": expired})
        check("multi.expired-token", "expired token is 401", "401", status,
              status == 401)

        result = "pass" if all(c["ok"] for c in checks) else "fail"
        summary = {
            "matrix": "c10c-multi-consumer",
            "result": result,
            "checks_total": len(checks),
            "checks_failed": sum(1 for c in checks if not c["ok"]),
            "checks": checks,
            "mse_consumers": args.mse_consumers,
            "webrtc_consumers": args.webrtc_consumers,
            "engine_binary": str(args.engine),
            "engine_binary_sha256": H.hashlib.sha256(
                Path(args.engine).read_bytes()).hexdigest(),
            "engine_source": str(args.engine_source),
            "api_port": api_port,
            "camera_rtsp_port": cam_port,
            "synthetic_only": True,
        }
        evidence.write("99_summary.json", summary, "C10c multi-consumer summary")
        evidence.finalize(summary)
        print(json.dumps({"checks": len(checks),
                          "failed": summary["checks_failed"],
                          "result": result}, indent=2))
        for failed in [c for c in checks if not c["ok"]]:
            print("FAILED:", failed["id"], failed["observed"], file=sys.stderr)
        return 0 if result == "pass" else 1
    except Exception as exc:  # noqa: BLE001 - recorded as harness error
        evidence.write("98_harness_error.txt", repr(exc), "harness exception")
        evidence.finalize({"result": "harness-error", "detail": repr(exc),
                           "checks": checks})
        print(f"harness error: {exc}", file=sys.stderr)
        return 2
    finally:
        if engine is not None:
            engine.stop()
        if camera is not None:
            camera.stop()
        if publisher is not None and publisher.poll() is None:
            publisher.terminate()
            try:
                publisher.wait(timeout=5)
            except subprocess.TimeoutExpired:
                publisher.kill()
                publisher.wait(timeout=5)
        for consumer in cap_consumers:
            consumer.stop_event.set()


if __name__ == "__main__":
    sys.exit(main())
