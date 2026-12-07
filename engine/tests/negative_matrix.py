#!/usr/bin/env python3
"""C10 negative matrix: every removed surface fails, every kept one is auth-gated.

Runs the minimised engine (engine/patches/01..05 applied) as the supervisor starts it:
loopback listener, CAMDECK-PIPE/1 handshake on stdin, capability tokens on media and
signed HMAC on the control API. Synthetic data only; the session key is generated for
this run and never written anywhere.

Exit code: 0 = every check passed, 1 = at least one failed, 2 = harness/setup error.
Evidence: <outdir>/20_negative_matrix.json (plus the fresh-cwd snapshot).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import camdeck_harness as H  # noqa: E402

APP_ORIGIN_PORT = 4712


class Matrix:
    def __init__(self, outdir: Path):
        self.evidence = H.Evidence(outdir, "negative")
        self.checks: list[dict] = []

    def check(self, check_id: str, description: str, expected: str, observed,
              ok: bool) -> None:
        self.checks.append({
            "id": check_id,
            "description": description,
            "expected": expected,
            "observed": observed,
            "ok": bool(ok),
        })

    @property
    def failed(self) -> list[dict]:
        return [check for check in self.checks if not check["ok"]]

    def summary(self, extra: dict) -> dict:
        failed = self.failed
        return {
            "matrix": "c10-negative",
            "checks_total": len(self.checks),
            "checks_passed": len(self.checks) - len(failed),
            "checks_failed": len(failed),
            "failed": failed,
            "checks": self.checks,
            **extra,
        }


def spawn_engine_expect_refusal(matrix: Matrix, binary: Path, workdir: Path,
                                case: str, frame: bytes | None, port: int,
                                key: bytes, config: bytes) -> None:
    case_dir = workdir / f"pipe-{case}"
    case_dir.mkdir(parents=True, exist_ok=True)
    process = subprocess.Popen(
        [str(binary)], cwd=str(case_dir), stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        if frame is not None:
            try:
                process.stdin.write(frame)
                process.stdin.flush()
            except BrokenPipeError:
                pass
        process.stdin.close()
        try:
            _, stderr = process.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            _, stderr = process.communicate(timeout=5)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)

    stderr_text = (stderr or b"").decode(errors="replace")
    listening = False
    try:
        import socket as _socket
        with _socket.create_connection(("127.0.0.1", port), 0.2):
            listening = True
    except OSError:
        listening = False

    key_b64 = H.base64.urlsafe_b64encode(key).rstrip(b"=").decode()
    leaks_secret = key_b64 in stderr_text
    cwd_files = [path.name for path in case_dir.iterdir()]
    ok = (process.returncode == 2 and not listening and not leaks_secret
          and cwd_files == [])
    matrix.check(
        f"pipe-refused.{case}",
        "CAMDECK-PIPE/1/bootstrap refusal is fail-closed",
        "exit==2, no listener, no key in stderr, no file written",
        {"exit_code": process.returncode, "listening": listening,
         "stderr": stderr_text.strip()[:300], "cwd_files": cwd_files,
         "key_in_stderr": leaks_secret},
        ok)


def spawn_engine_expect_transport_refusal(matrix: Matrix, binary: Path, workdir: Path,
                                          case: str, frame: bytes, port: int,
                                          key: bytes, listener) -> None:
    """An RTSP `#transport=` that selects the WebSocket/insecure-TLS client must be
    refused at config validation: exit 2, no API listener, and no TCP dial to the
    transport target (the listener must never accept)."""
    case_dir = workdir / f"transport-{case}"
    case_dir.mkdir(parents=True, exist_ok=True)
    process = subprocess.Popen(
        [str(binary)], cwd=str(case_dir), stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        try:
            process.stdin.write(frame)
            process.stdin.flush()
        except BrokenPipeError:
            pass
        process.stdin.close()
        try:
            _, stderr = process.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            _, stderr = process.communicate(timeout=5)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)

    stderr_text = (stderr or b"").decode(errors="replace")
    client_dial = False
    try:
        listener.settimeout(0.3)
        conn, _ = listener.accept()
        client_dial = True
        conn.close()
    except OSError:
        client_dial = False
    listening = False
    try:
        with socket.create_connection(("127.0.0.1", port), 0.2):
            listening = True
    except OSError:
        listening = False

    key_b64 = H.base64.urlsafe_b64encode(key).rstrip(b"=").decode()
    leaks_secret = key_b64 in stderr_text
    cwd_files = [path.name for path in case_dir.iterdir()]
    ok = (process.returncode == 2 and not listening and not client_dial
          and not leaks_secret and cwd_files == [])
    matrix.check(
        f"transport-refused.{case}",
        "RTSP #transport= cannot reach the WebSocket/insecure-TLS client",
        "exit==2, no listener, no dial to the transport target, no key in stderr",
        {"exit_code": process.returncode, "listening": listening,
         "client_dial": client_dial, "stderr": stderr_text.strip()[:300],
         "cwd_files": cwd_files, "key_in_stderr": leaks_secret},
        ok)


class HoldConsumer(threading.Thread):
    """One long-lived MSE consumer used to fill the per-stream consumer cap.

    It is test equipment only: it reads the fMP4 stream (so the engine keeps the
    consumer attached) until stop_event is set or the bounded duration expires.
    """

    def __init__(self, engine: H.Engine, source: str, token: str, duration: int,
                 origin: str):
        super().__init__(daemon=True)
        self.engine = engine
        self.source = source
        self.token = token
        self.duration = duration
        self.origin = origin
        self.stop_event = threading.Event()
        self.status: int | None = None
        self.error: str | None = None

    def run(self) -> None:
        import http.client

        try:
            conn = http.client.HTTPConnection("127.0.0.1", self.engine.port,
                                              timeout=self.duration + 30)
            conn.request(
                "GET", f"/api/stream.mp4?src={self.source}&duration={self.duration}",
                headers={"Host": f"127.0.0.1:{self.engine.port}",
                         "Origin": self.origin,
                         "X-CamDeck-Capability": self.token})
            response = conn.getresponse()
            self.status = response.status
            deadline = time.time() + self.duration
            while time.time() < deadline and not self.stop_event.is_set():
                data = response.read(65536)
                if not data:
                    break
            conn.close()
        except Exception as exc:  # noqa: BLE001 - recorded as evidence
            self.error = repr(exc)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", type=Path, required=True,
                        help="minimal engine binary built from engine/patches")
    parser.add_argument("--outdir", type=Path, required=True)
    parser.add_argument("--workdir", type=Path, required=True)
    args = parser.parse_args(argv)

    outdir = args.outdir.resolve()
    workdir = args.workdir.resolve()
    if workdir.exists():
        shutil.rmtree(workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    matrix = Matrix(outdir)

    key = os.urandom(32)
    api_port = H.free_port()
    cam_port = H.free_port()
    app_origin = f"http://127.0.0.1:{APP_ORIGIN_PORT}"
    config = f"""api:
  listen: "127.0.0.1:{api_port}"
  origin: "{app_origin}"
rtsp:
  listen: ""
webrtc:
  listen: ""
  candidates: []
log:
  level: warn
streams:
  front_door: "rtsp://127.0.0.1:1/offline#backchannel=0"
  tcp_pull: "rtsp://127.0.0.1:1/offline#transport=tcp"
  sd_card: "xiaomi://12345:cn@192.168.1.50?did=999&model=chuangmi.camera.1"
  live: "rtsp://127.0.0.1:{cam_port}/s1#backchannel=0"
xiaomi:
  "12345": "synthetic-placeholder-token"
"""
    engine_dir = workdir / "engine-cwd"
    engine_dir.mkdir(parents=True, exist_ok=True)
    before_files = H.tree_hash(engine_dir)

    # ---- 1. bootstrap / pipe refusals -----------------------------------------
    frames = {
        "empty-stdin": None,
        "wrong-version": H.encode_handshake(key, config.encode(), version="CAMDECK-PIPE/2"),
        "bad-digest": H.encode_handshake(key, config.encode(), digest="0" * 64),
        "trailing-data": H.encode_handshake(key, config.encode()) + b"x",
        "bad-key": (b"CAMDECK-PIPE/1 not-a-valid-key 5 " +
                    H.hashlib.sha256(config.encode()).hexdigest().encode() +
                    b"\n" + config.encode()),
        "missing-api": H.encode_handshake(key, b"log:\n  level: warn\n"),
        "wildcard-api": H.encode_handshake(
            key, b"api:\n  listen: \"0.0.0.0:4711\"\n"),
        "wildcard-origin": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\n  origin: \"*\"\n"),
        "external-stun": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nwebrtc:\n  ice_servers:\n"
                 b"    - urls: [\"stun:stun.l.google.com:19302\"]\n"),
        "exec-source": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nstreams:\n"
                 b"  pwn: \"exec:cmd.exe /c calc\"\n"),
        "http-source": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nstreams:\n"
                 b"  pwn: \"http://example.com/stream\"\n"),
        "tcp-source": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nstreams:\n"
                 b"  pwn: \"tcp://127.0.0.1:1234/stream\"\n"),
        # TLS-wrapping RTSP schemes are refused: upstream tcp.Dial disabled certificate
        # verification for rtspx (and rtsps with an IP-literal host), which violates the
        # CamDeck "TLS verification is never disabled" invariant (C10b).
        "rtsps-source": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nstreams:\n"
                 b"  pwn: \"rtsps://192.168.1.10:322/stream\"\n"),
        "rtspx-source": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nstreams:\n"
                 b"  pwn: \"rtspx://192.168.1.10:322/stream\"\n"),
        # The handshake line announces the full length but the body is truncated.
        "truncated-body": H.encode_handshake(key, config.encode())[:-5],
        "verbose-log": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nlog:\n  level: trace\n"),
        "relative-ffmpeg": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\nffmpeg:\n  bin: \"ffmpeg\"\n"),
        "oversize-config": H.encode_handshake(
            key, b"api:\n  listen: \"127.0.0.1:4711\"\n# " + b"x" * (256 * 1024 + 10)),
    }
    refusal_port = H.free_port()
    for case, frame in frames.items():
        spawn_engine_expect_refusal(matrix, args.engine, workdir, case, frame,
                                    refusal_port, key, config.encode())
    matrix.evidence.write("10_pipe_refusals.json",
                          [check for check in matrix.checks
                           if check["id"].startswith("pipe-refused.")],
                          "CAMDECK-PIPE/1 and config bootstrap refusals")

    # ---- 1b. RTSP #transport= must not reach the WebSocket/insecure-TLS client -----
    # A stream source is supervisor-trusted text, but it is still validated fail-closed:
    # `#transport=wss://...`/`#transport=httpx://...` used to be passed to the upstream
    # websocket client and its generic HTTP client, which could disable TLS verification
    # (C10b repair). The engine must refuse the config before any dial.
    dial_port = H.free_port()
    transport_listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    transport_listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    transport_listener.bind(("127.0.0.1", dial_port))
    transport_listener.listen(4)
    try:
        for case, target in [
            ("wss", f"wss://127.0.0.1:{dial_port}/ws"),
            ("httpx", f"httpx://127.0.0.1:{dial_port}"),
        ]:
            transport_config = (
                "api:\n  listen: \"127.0.0.1:4711\"\nstreams:\n"
                f"  pwn: \"rtsp://127.0.0.1:1/x#transport={target}\"\n"
            ).encode()
            spawn_engine_expect_transport_refusal(
                matrix, args.engine, workdir, case,
                H.encode_handshake(key, transport_config), refusal_port, key,
                transport_listener)
        matrix.evidence.write(
            "13_transport_refusals.json",
            [check for check in matrix.checks
             if check["id"].startswith("transport-refused.")],
            "RTSP #transport= WebSocket/httpx refusals (no dial)")
    finally:
        transport_listener.close()

    # ---- 2. start the engine (plus a synthetic camera for the live/cap checks) --
    camera = None
    publisher = None
    try:
        ffmpeg = H.find_ffmpeg()
        H.generate_media(workdir, ffmpeg)
        cam_api = H.free_port()
        camera = H.Engine(args.engine, os.urandom(32), f"""api:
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
            raise RuntimeError("camera instance did not start")
        pub_log = open(workdir / "publisher.log", "wb")
        publisher = subprocess.Popen(
            [ffmpeg, "-hide_banner", "-loglevel", "error", "-re", "-stream_loop", "-1",
             "-i", str(workdir / "media" / "h264.mp4"), "-c", "copy", "-f", "rtsp",
             "-rtsp_transport", "tcp", f"rtsp://127.0.0.1:{cam_port}/s1"],
            stdout=pub_log, stderr=pub_log)
        time.sleep(1.5)

        engine = H.Engine(args.engine, key, config, engine_dir)
        engine.start()
        started = engine.wait_port(api_port)
        if not started:
            matrix.evidence.finalize(matrix.summary({
                "result": "harness-error",
                "detail": "engine did not start with a valid handshake",
                "stderr": engine.stderr_text()[:1000],
            }))
            engine.stop()
            return 2
    except Exception as exc:  # noqa: BLE001 - setup failure
        if camera is not None:
            camera.stop()
        if publisher is not None and publisher.poll() is None:
            publisher.terminate()
        matrix.evidence.finalize(matrix.summary({
            "result": "harness-error", "detail": repr(exc),
        }))
        print(f"harness error: {exc}", file=sys.stderr)
        return 2

    try:
        read_token = H.mint_capability(key, "front_door", H.OPS_READ)
        snapshot_token = H.mint_capability(key, "front_door", H.OPS_SNAPSHOT)
        ptz_token = H.mint_capability(key, "front_door", H.OPS_PTZ)
        expired = H.mint_capability(key, "front_door", H.OPS_READ, ttl=1,
                                    now=int(time.time()) - 10)
        foreign = H.mint_capability(os.urandom(32), "front_door", H.OPS_READ)

        # ---- 3. removed endpoints must be 404 --------------------------------
        removed = [
            ("GET", "/api"), ("GET", "/api/config"), ("POST", "/api/config"),
            ("PATCH", "/api/config"), ("GET", "/api/log"), ("DELETE", "/api/log"),
            ("POST", "/api/restart"), ("POST", "/api/exit"),
            ("GET", "/api/streams"), ("PUT", "/api/streams"), ("PATCH", "/api/streams"),
            ("DELETE", "/api/streams"), ("GET", "/api/streams.dot"),
            ("GET", "/api/preload"), ("PUT", "/api/preload"),
            ("GET", "/api/schemes"), ("GET", "/api/stack"), ("GET", "/api/ffmpeg"),
            ("POST", "/api/stream"), ("GET", "/api/stream.m3u8"),
            ("GET", "/api/stream.mjpeg"), ("GET", "/api/stream.ascii"),
            ("GET", "/api/stream.y4m"), ("GET", "/api/stream.ts"),
            ("GET", "/api/stream.aac"), ("GET", "/api/stream.flv"),
            ("GET", "/api/ws"), ("GET", "/api/xiaomi"), ("POST", "/api/xiaomi"),
            ("GET", "/api/xiaomi/events"), ("GET", "/api/xiaomi/events/img"),
            ("GET", "/api/xiaomi/events/clip"), ("GET", "/api/xiaomi/events/m3u8"),
            ("GET", "/api/xiaomi/events/seg"), ("GET", "/onvif/device_service"),
            ("GET", "/api/dvrip"), ("GET", "/api/hass"), ("GET", "/api/homekit"),
            ("GET", "/api/alsa"), ("GET", "/api/v4l2"), ("GET", "/api/ngrok"),
            ("GET", "/api/pinggy"), ("GET", "/api/tuya"), ("GET", "/api/wyze"),
        ]
        for method, path in removed:
            status, headers, _ = engine.http(path, method=method,
                                             headers={"Origin": app_origin})
            matrix.check(f"removed.{method}.{path}", "removed endpoint answers 404",
                         "404", status, status == 404)

        # ---- 4. capability-token enforcement ---------------------------------
        media = [
            ("GET", "/api/stream.mp4?src=front_door"),
            ("GET", "/api/frame.mp4?src=front_door"),
            ("GET", "/api/frame.jpeg?src=front_door"),
            ("POST", "/api/webrtc?src=front_door"),
            ("GET", "/api/xiaomi/timeline?src=front_door"),
            ("GET", "/api/xiaomi/playback?src=front_door&did=999"),
            ("POST", "/api/xiaomi/ptz?src=front_door&did=999&dir=left"),
        ]
        for method, path in media:
            status, _, _ = engine.http(path, method=method)
            matrix.check(f"unauth.{method}.{path.split('?')[0]}",
                         "media/signalling request without a token is 401",
                         "401", status, status == 401)

        negative_tokens = {
            "tampered": read_token[:-2] + ("AA" if not read_token.endswith("AA") else "BB"),
            "expired": expired,
            "foreign-key": foreign,
            "malformed": "c1.not-a-token",
        }
        for name, token in negative_tokens.items():
            status, _, _ = engine.http(
                "/api/stream.mp4?src=front_door",
                headers={"X-CamDeck-Capability": token})
            matrix.check(f"token.{name}", "invalid token is 401", "401", status,
                         status == 401)

        scope_cases = [
            ("wrong-stream", "/api/stream.mp4?src=sd_card", read_token, 403),
            ("read-token-for-snapshot", "/api/frame.jpeg?src=front_door",
             read_token, 403),
            ("snapshot-token-for-read", "/api/stream.mp4?src=front_door",
             snapshot_token, 403),
            ("ptz-token-for-read", "/api/stream.mp4?src=front_door", ptz_token, 403),
            ("read-token-for-ptz", "/api/xiaomi/ptz?src=front_door&did=999&dir=left",
             read_token, 403),
        ]
        for name, path, token, expected in scope_cases:
            status, _, _ = engine.http(path, headers={"X-CamDeck-Capability": token})
            matrix.check(f"scope.{name}", "valid token used out of scope is 403",
                         str(expected), status, status == expected)

        # Kept endpoints with a valid token must pass the gate (not 401/403). The
        # synthetic stream is offline and ffmpeg.bin is not pinned, so the handler
        # itself fails (500); that is the positive control for the gate.
        for name, path, token, op_status in [
            ("stream.mp4", "/api/stream.mp4?src=front_door", read_token, 500),
            ("frame.mp4", "/api/frame.mp4?src=front_door", snapshot_token, 500),
            ("frame.jpeg", "/api/frame.jpeg?src=front_door", snapshot_token, 500),
            ("timeline", "/api/xiaomi/timeline?src=front_door", read_token, 502),
        ]:
            status, _, body = engine.http(path, headers={"X-CamDeck-Capability": token})
            matrix.check(f"kept-gate.{name}", "valid token reaches the kept handler",
                         f"not 401/403 (handler outcome {op_status})", status,
                         status not in (401, 403, 404))
            if status in (401, 403, 404):
                continue
            matrix.evidence.write(f"11_kept_{name.replace('.', '_')}.txt",
                                  f"status={status}\nbody={body[:400]!r}\n",
                                  f"kept endpoint {name} after capability gate")

        # Dynamic stream registration is the C01 D2/D3 surface: a token bound to an
        # arbitrary URL-shaped id must NOT create a producer.
        arbitrary = "rtsp://127.0.0.1:1/injected"
        arbitrary_read = H.mint_capability(key, arbitrary, H.OPS_READ)
        arbitrary_snapshot = H.mint_capability(key, arbitrary, H.OPS_SNAPSHOT)
        for name, path, token in [
            ("mp4", "/api/stream.mp4?src=" + arbitrary, arbitrary_read),
            ("frame", "/api/frame.jpeg?src=" + arbitrary, arbitrary_snapshot),
            ("webrtc", "/api/webrtc?src=" + arbitrary, arbitrary_read),
        ]:
            status, _, _ = engine.http(path, method="GET" if name != "webrtc" else "POST",
                                       headers={"X-CamDeck-Capability": token})
            matrix.check(f"dynamic.{name}", "unregistered URL-shaped stream id is 404",
                         "404", status, status == 404)

        # Method gating on kept media endpoints.
        status, headers, _ = engine.http("/api/stream.mp4?src=front_door",
                                         method="POST",
                                         headers={"X-CamDeck-Capability": read_token})
        matrix.check("method.stream.mp4", "non-GET media method is 405", "405", status,
                     status == 405 and headers.get("allow") == "GET, HEAD")
        status, _, _ = engine.http("/api/webrtc?src=front_door", method="DELETE",
                                   headers={"X-CamDeck-Capability": read_token})
        matrix.check("method.webrtc", "non-POST signalling method is 405", "405", status,
                     status == 405)

        # ---- 4b. multi-consumer fan-out: auth + per-stream cap -----------------
        # The C10c fan-out path is a new consumer path on the live stream: it must keep
        # the same 401/403 token semantics and must refuse the consumer beyond the cap
        # explicitly (503 + Retry-After) instead of silently serving an init-only stream.
        live_read = H.mint_capability(key, "live", H.OPS_READ)
        live_expired = H.mint_capability(key, "live", H.OPS_READ, ttl=1,
                                         now=int(time.time()) - 10)
        status, _, _ = engine.http("/api/stream.mp4?src=live")
        matrix.check("multi.unauthenticated",
                     "multi-consumer path still requires a capability token",
                     "401", status, status == 401)
        status, _, _ = engine.http(
            "/api/stream.mp4?src=live",
            headers={"X-CamDeck-Capability": read_token})
        matrix.check("multi.wrong-stream-token",
                     "token for another stream is 403 on the live path",
                     "403", status, status == 403)
        status, _, _ = engine.http(
            "/api/stream.mp4?src=live",
            headers={"X-CamDeck-Capability": live_expired})
        matrix.check("multi.expired-token",
                     "expired token is 401 on the live path", "401", status,
                     status == 401)

        max_consumers = 16  # MaxConsumersPerStream in internal/streams (C10c)
        holders = [
            HoldConsumer(engine, "live",
                         H.mint_capability(key, "live", H.OPS_READ), 20, app_origin)
            for _ in range(max_consumers)
        ]
        for holder in holders:
            holder.start()
        deadline = time.time() + 20
        while time.time() < deadline and sum(
                1 for holder in holders if holder.status == 200) < max_consumers:
            time.sleep(0.2)
        time.sleep(0.5)
        status, headers, body = engine.http(
            "/api/stream.mp4?src=live&duration=2",
            headers={"Origin": app_origin,
                     "X-CamDeck-Capability": H.mint_capability(
                         key, "live", H.OPS_READ)}, timeout=10)
        matrix.check("consumer-cap.oversubscribed",
                     "consumer beyond the per-stream cap is refused explicitly",
                     "503 + Retry-After: 1",
                     {"status": status, "retry_after": headers.get("retry-after"),
                      "body": body[:120].decode(errors="replace")},
                     status == 503 and headers.get("retry-after") == "1")
        replay_status, _, _ = engine.http(
            "/api/stream.mp4?src=live&duration=2",
            headers={"Origin": app_origin,
                     "X-CamDeck-Capability": live_read}, timeout=10)
        matrix.check("consumer-cap.replay-at-cap",
                     "a replayed bearer token cannot bypass the consumer cap",
                     "503", replay_status, replay_status == 503)
        for holder in holders:
            holder.stop_event.set()
        for holder in holders:
            holder.join(timeout=15)
        time.sleep(0.5)
        status, _, _ = engine.http(
            "/api/stream.mp4?src=live&duration=2",
            headers={"Origin": app_origin,
                     "X-CamDeck-Capability": H.mint_capability(
                         key, "live", H.OPS_READ)}, timeout=30)
        matrix.check("consumer-cap.released-slot",
                     "a released consumer slot is reusable", "200", status,
                     status == 200)
        matrix.evidence.write(
            "14_consumer_cap.json",
            [check for check in matrix.checks
             if check["id"].startswith(("multi.", "consumer-cap."))],
            "multi-consumer auth and per-stream cap checks")

        # ---- 5. control API ---------------------------------------------------
        status, _, _ = engine.http("/control/health")
        matrix.check("control.unsigned", "unsigned control request is 401", "401",
                     status, status == 401)

        headers = H.control_request_headers(key, api_port)
        status, response_headers, body = engine.http("/control/health", headers=headers)
        proof = response_headers.get("x-camdeck-server-proof", "")
        nonce = headers["X-CamDeck-Nonce"]
        proof_ok = H.server_proof_ok(key, status, nonce, proof) if status == 200 else False
        matrix.check("control.signed", "signed control request is 200 with server proof",
                     "200, proof verifies",
                     {"status": status, "proof": bool(proof), "proof_ok": proof_ok,
                      "body": body.decode(errors="replace")[:100]},
                     status == 200 and proof_ok and body == b'{"status":"ok"}\n')

        stale = H.control_request_headers(key, api_port,
                                          timestamp=int(time.time()) - 120)
        status, _, _ = engine.http("/control/health", headers=stale)
        matrix.check("control.stale", "stale control timestamp is 401", "401", status,
                     status == 401)

        wrong_host = H.control_request_headers(key, api_port, host="evil.example:4711")
        status, _, _ = engine.http("/control/health", headers=wrong_host)
        matrix.check("control.wrong-host", "signature bound to Host", "401", status,
                     status == 401)

        status, headers, _ = engine.http("/control/health", method="POST")
        matrix.check("control.post", "POST /control/health is 405", "405", status,
                     status == 405 and headers.get("allow") == "GET")

        # ---- 6. loopback Host/Origin/Sec-Fetch-Site + CORS -------------------
        for name, extra_headers, expected in [
            ("bad-host", {"Host": "evil.example:4711"}, 403),
            ("bad-origin", {"Origin": "http://evil.example"}, 403),
            ("other-loopback-port", {"Origin": "http://127.0.0.1:9999"}, 403),
            ("null-origin", {"Origin": "null"}, 403),
            ("cross-site", {"Sec-Fetch-Site": "cross-site"}, 403),
        ]:
            status, _, _ = engine.http("/control/health", headers=extra_headers)
            matrix.check(f"transport.{name}", "non-loopback/cross-site request blocked",
                         str(expected), status, status == expected)

        # Exact-origin CORS matrix. The loopback Host/Origin/Sec-Fetch-Site middleware
        # is the outer layer (ADR-0004 5.4.2): it must still run for OPTIONS preflights,
        # so a foreign Host or a cross-site context is 403 and only a valid preflight is
        # answered 204 with the full exact-origin header set (C10b fix).
        cors_cases: dict[str, dict] = {}

        status, headers, _ = engine.http(
            "/api/stream.mp4?src=front_door", method="OPTIONS",
            headers={"Origin": app_origin, "Access-Control-Request-Method": "GET",
                     "Access-Control-Request-Headers": "x-camdeck-capability"})
        allowed_headers = headers.get("access-control-allow-headers", "")
        allow_methods = headers.get("access-control-allow-methods", "")
        preflight_ok = (
            status == 204
            and headers.get("access-control-allow-origin") == app_origin
            and headers.get("vary") == "Origin"
            and "content-type" in allowed_headers.lower()
            and "x-camdeck-capability" in allowed_headers.lower()
            and "GET" in allow_methods and "POST" in allow_methods
            and "OPTIONS" in allow_methods
            and headers.get("access-control-max-age") == "600"
            and headers.get("access-control-allow-origin") != "*")
        cors_cases["valid-preflight"] = {"status": status, "headers": headers}
        matrix.check("cors.preflight", "preflight answered before handlers", "204 + ACAO exact + Vary + ACAM + ACAH + max-age",
                     {"status": status, "acao": headers.get("access-control-allow-origin"),
                      "vary": headers.get("vary"), "acam": allow_methods,
                      "acah": allowed_headers,
                      "max_age": headers.get("access-control-max-age")},
                     preflight_ok)

        # A preflight with a foreign Host must be refused by the loopback middleware
        # before the CORS 204 short-circuit (this was the C10 residual defect).
        status, headers, _ = engine.http(
            "/api/stream.mp4?src=front_door", method="OPTIONS",
            headers={"Origin": app_origin, "Access-Control-Request-Method": "GET",
                     "Access-Control-Request-Headers": "x-camdeck-capability"},
            host="evil.example:4711")
        cors_cases["foreign-host-preflight"] = {"status": status, "headers": headers}
        matrix.check("cors.preflight-foreign-host",
                     "foreign-Host preflight refused before the CORS 204 handler",
                     "403, no CORS grant",
                     {"status": status, "acao": headers.get("access-control-allow-origin")},
                     status == 403 and not headers.get("access-control-allow-origin"))

        # A cross-site preflight must be refused for the same reason.
        status, headers, _ = engine.http(
            "/api/stream.mp4?src=front_door", method="OPTIONS",
            headers={"Origin": app_origin, "Access-Control-Request-Method": "GET",
                     "Access-Control-Request-Headers": "x-camdeck-capability",
                     "Sec-Fetch-Site": "cross-site"})
        cors_cases["cross-site-preflight"] = {"status": status, "headers": headers}
        matrix.check("cors.preflight-cross-site",
                     "cross-site preflight refused before the CORS 204 handler",
                     "403, no CORS grant",
                     {"status": status, "acao": headers.get("access-control-allow-origin")},
                     status == 403 and not headers.get("access-control-allow-origin"))

        status, headers, _ = engine.http(
            "/api/stream.mp4?src=front_door", method="OPTIONS",
            headers={"Origin": "http://127.0.0.1:9999"})
        cors_cases["foreign-origin-preflight"] = {"status": status, "headers": headers}
        matrix.check("cors.preflight-foreign-origin", "foreign-origin preflight blocked",
                     "403", status, status == 403)

        # A plain GET from the pinned origin keeps the exact grant on the response.
        status, headers, _ = engine.http(
            "/api/stream.mp4?src=front_door",
            headers={"Origin": app_origin,
                     "X-CamDeck-Capability": read_token})
        cors_cases["pinned-origin-get"] = {"status": status, "headers": headers}
        matrix.check("cors.get-exact-origin",
                     "GET from the pinned origin carries the exact ACAO + Vary",
                     "not 403 and ACAO exact + Vary: Origin",
                     {"status": status, "acao": headers.get("access-control-allow-origin"),
                      "vary": headers.get("vary")},
                     status != 403
                     and headers.get("access-control-allow-origin") == app_origin
                     and headers.get("vary") == "Origin")
        matrix.evidence.write("12_cors_matrix.json", cors_cases,
                              "CORS / preflight matrix incl. the C10b preflight negatives")

        # ---- 7. no config file, immutable stream registry, loopback sockets ---
        after_files = H.tree_hash(engine_dir)
        matrix.check("config.not-written",
                     "the engine never writes a config file or any file to its cwd",
                     "cwd stays empty", {"before": before_files, "after": after_files},
                     after_files == {} and before_files == {})

        sockets = H.process_sockets(engine.process.pid) if engine.process else {}
        listeners = sockets.get("tcp_listeners", [])
        udp = sockets.get("udp_endpoints", [])
        non_loopback = [
            row for row in listeners + udp if not H.endpoint_is_loopback(row["local"])
        ]
        rtsp_listener = [row for row in listeners if row["local"].endswith(":8554")]
        idle_ok = (not non_loopback
                   and not rtsp_listener
                   and any(row["local"].endswith(f":{api_port}") for row in listeners))
        matrix.check("sockets.idle-loopback",
                     "idle engine: loopback listeners only, RTSP listener disabled",
                     "no wildcard endpoint, no :8554, api listener present",
                     {"sockets": sockets, "non_loopback": non_loopback,
                      "rtsp_listener": rtsp_listener},
                     idle_ok)
        matrix.evidence.write("40_idle_sockets.json", sockets,
                              "engine sockets while idle (loopback-only proof)")

        # ---- 8. cache/preload endpoints removed but GET media still streams? --
        # (covered by the removed-endpoint list; no extra check needed here)
    finally:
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

    summary = matrix.summary({
        "result": "pass" if not matrix.failed else "fail",
        "engine_binary": str(args.engine),
        "engine_binary_sha256": H.hashlib.sha256(
            Path(args.engine).read_bytes()).hexdigest(),
        "api_port": api_port,
        "app_origin": app_origin,
        "handshake": "CAMDECK-PIPE/1 (session key + in-memory YAML on stdin)",
    })
    matrix.evidence.write("20_negative_matrix.json", summary,
                          "C10 negative matrix (all checks)")
    matrix.evidence.finalize(summary)
    print(json.dumps({"checks": len(matrix.checks), "failed": len(matrix.failed),
                      "result": summary["result"]}, indent=2))
    for check in matrix.failed:
        print("FAILED:", check["id"], check["observed"], file=sys.stderr)
    return 0 if not matrix.failed else 1


if __name__ == "__main__":
    sys.exit(main())
