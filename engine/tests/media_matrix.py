#!/usr/bin/env python3
"""C10 synthetic media matrix on the minimal engine (C02 matrix re-run).

Topology (loopback only, synthetic sources only):

    ffmpeg --RTSP ANNOUNCE--> camera instance (minimal engine, loopback RTSP server)
        --RTSP pull--> engine under test --fMP4/MSE + WebRTC egress--> this harness

The camera instance and the engine under test are the same layered binary. The harness
follows the production contract: exact-origin preflight, then a request carrying a
per-stream capability token (and a signed control-API health check at startup).

Expectations are the C02 matrix: H.264/H.265 over MSE and WebRTC, G.711 over WebRTC;
G.711 over MSE is UNSUPPORTED by the fMP4 consumer (no transcode path, unchanged).

Exit code: 0 = every expected result observed, 1 = mismatch, 2 = setup error.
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


class MediaMatrix:
    def __init__(self, outdir: Path):
        self.evidence = H.Evidence(outdir, "media")
        self.checks: list[dict] = []
        self.rows: list[dict] = []

    def check(self, check_id: str, description: str, expected, observed, ok: bool):
        self.checks.append({"id": check_id, "description": description,
                            "expected": expected, "observed": observed,
                            "ok": bool(ok)})

    def row(self, source: str, transport: str, result: str, detail: str):
        self.rows.append({"source": source, "transport": transport,
                          "result": result, "detail": detail})

    @property
    def failed(self):
        return [check for check in self.checks if not check["ok"]]

    def summary(self, extra: dict) -> dict:
        return {
            "matrix": "c10-media",
            "checks_total": len(self.checks),
            "checks_failed": len(self.failed),
            "failed": self.failed,
            "checks": self.checks,
            "feature_matrix": self.rows,
            **extra,
        }


def start_publishers(media: Path, cam_port: int, workdir: Path, ffmpeg: str) -> dict:
    streams = {
        "h264": ["-re", "-stream_loop", "-1", "-i", str(media / "h264.mp4")],
        "h265": ["-re", "-stream_loop", "-1", "-i", str(media / "h265.mp4")],
        "g711": ["-re", "-stream_loop", "-1", "-i", str(media / "g711_alaw.wav")],
    }
    publishers = {}
    for name, input_args in streams.items():
        command = [ffmpeg, "-hide_banner", "-loglevel", "error"] + input_args + [
            "-c", "copy", "-f", "rtsp", "-rtsp_transport", "tcp",
            f"rtsp://127.0.0.1:{cam_port}/{name}"]
        log = open(workdir / f"publisher-{name}.log", "wb")
        process = subprocess.Popen(command, stdout=log, stderr=log)
        publishers[name] = {"process": process, "command": command,
                            "log": str(workdir / f"publisher-{name}.log")}
    return publishers


def stop_publishers(publishers: dict) -> None:
    for item in publishers.values():
        process = item["process"]
        if process.poll() is None:
            process.terminate()
    for item in publishers.values():
        process = item["process"]
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def mse_request(engine: H.Engine, source: str, token: str, duration: int,
                outdir: Path) -> tuple[int, dict, bytes]:
    """Browser-shaped MSE request: preflight, then GET with Origin + capability."""
    preflight_status, _, _ = engine.http(
        f"/api/stream.mp4?src={source}", method="OPTIONS",
        headers={"Origin": APP_ORIGIN, "Access-Control-Request-Method": "GET",
                 "Access-Control-Request-Headers": "x-camdeck-capability"})
    status, headers, body = engine.http(
        f"/api/stream.mp4?src={source}&duration={duration}",
        headers={"Origin": APP_ORIGIN, "X-CamDeck-Capability": token,
                 "Access-Control-Request-Method": "GET"},
        timeout=duration + 30)
    return status, {"preflight": preflight_status, **headers}, body


def probe_media(path: Path, ffprobe: str) -> dict:
    result = H.run([ffprobe, "-hide_banner", "-v", "error", "-show_entries",
                    "stream=codec_name,codec_type:format=duration,size",
                    "-of", "json", str(path)])
    try:
        return json.loads(result["stdout"] or "{}")
    except Exception:
        return {"parse_error": result["stdout"], "stderr": result["stderr"]}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", type=Path, required=True)
    parser.add_argument("--outdir", type=Path, required=True)
    parser.add_argument("--workdir", type=Path, required=True)
    args = parser.parse_args(argv)

    outdir = args.outdir.resolve()
    workdir = args.workdir.resolve()
    if workdir.exists():
        shutil.rmtree(workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    matrix = MediaMatrix(outdir)

    try:
        ffmpeg = H.find_ffmpeg()
        ffprobe = H.find_ffprobe()
    except RuntimeError as exc:
        matrix.evidence.finalize(matrix.summary(
            {"result": "harness-error", "detail": str(exc)}))
        print(f"harness error: {exc}", file=sys.stderr)
        return 2

    media_report = H.generate_media(workdir, ffmpeg)
    matrix.evidence.write("10_synthetic_media.json", media_report,
                          "ffmpeg synthetic sources and ffprobe results")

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
  h264:
  h265:
  g711:
"""
    ffmpeg_posix = ffmpeg.replace("\\", "/")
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
  bin: "{ffmpeg_posix}"
streams:
  h264: "rtsp://127.0.0.1:{cam_port}/h264#backchannel=0"
  h265: "rtsp://127.0.0.1:{cam_port}/h265#backchannel=0"
  g711: "rtsp://127.0.0.1:{cam_port}/g711#backchannel=0"
"""
    camera = H.Engine(args.engine, camera_key, camera_config, workdir / "camera-cwd", log_dir=workdir / "logs")
    engine = H.Engine(args.engine, key, engine_config, workdir / "engine-cwd", log_dir=workdir / "logs")
    (workdir / "camera-cwd").mkdir(parents=True, exist_ok=True)
    (workdir / "engine-cwd").mkdir(parents=True, exist_ok=True)

    publishers: dict = {}
    try:
        camera.start()
        if not camera.wait_port(cam_port):
            raise RuntimeError("camera instance did not start: " + camera.stderr_text()[:500])
        publishers = start_publishers(workdir / "media", cam_port, workdir, ffmpeg)
        time.sleep(1.5)

        engine.start()
        if not engine.wait_port(api_port):
            raise RuntimeError("engine did not start: " + engine.stderr_text()[:500])

        # Signed control health proves the C05 contract before any media.
        control_headers = H.control_request_headers(key, api_port)
        status, response_headers, body = engine.http("/control/health",
                                                     headers=control_headers)
        proof_ok = status == 200 and H.server_proof_ok(
            key, status, control_headers["X-CamDeck-Nonce"],
            response_headers.get("x-camdeck-server-proof", ""))
        matrix.check("control.health", "signed control health check", "200 + proof",
                     {"status": status, "proof_ok": proof_ok, "body": body.decode()[:80]},
                     proof_ok)

        tokens = {
            source: {"read": H.mint_capability(key, source, H.OPS_READ),
                     "snapshot": H.mint_capability(key, source, H.OPS_SNAPSHOT)}
            for source in ("h264", "h265", "g711")
        }

        # ---- MSE / fMP4 ---------------------------------------------------
        for source, expected_codec in (("h264", "h264"), ("h265", "hevc")):
            attempts = 0
            status = 0
            headers: dict = {}
            body = b""
            while attempts < 20:
                status, headers, body = mse_request(
                    engine, source, tokens[source]["read"], 4, outdir)
                if status == 200 and len(body) > 10000:
                    break
                attempts += 1
                time.sleep(1.0)
            output = outdir / f"20_mse_{source}.mp4"
            output.write_bytes(body)
            probe = probe_media(output, ffprobe) if body else {}
            codecs = [stream.get("codec_name") for stream in probe.get("streams", [])]
            ok = (status == 200 and headers.get("preflight") == 204
                  and headers.get("access-control-allow-origin") == APP_ORIGIN
                  and expected_codec in codecs)
            matrix.check(f"mse.{source}", f"MSE fMP4 {source}", 
                         f"200, preflight 204, codec {expected_codec}",
                         {"status": status, "preflight": headers.get("preflight"),
                          "bytes": len(body), "codecs": codecs, "attempts": attempts},
                         ok)
            matrix.row(source, "mse", "PASS" if ok else "FAIL",
                       f"HTTP {status}, {len(body)} B, ffprobe codecs {codecs}, "
                       f"preflight {headers.get('preflight')}")

        # G.711 over MSE: no transcode path, so the fMP4 consumer must refuse it with a
        # codec-mismatch error (unchanged from C02).
        status, headers, body = mse_request(engine, "g711", tokens["g711"]["read"], 2,
                                            outdir)
        ok = status == 500 and b"codecs not matched" in body
        matrix.check("mse.g711", "G.711 over MSE is refused by the fMP4 consumer",
                     "500 codec mismatch", {"status": status,
                                            "body": body[:200].decode(errors="replace")}, ok)
        matrix.row("g711", "mse", "UNSUPPORTED" if ok else "UNEXPECTED",
                   f"HTTP {status}: {body[:160].decode(errors='replace')}")

        # ---- WebRTC signalling --------------------------------------------
        webrtc_cases = [
            ("h264", "video", "H264"),
            ("h265", "video", "H265"),
            ("g711", "audio", "PCMA"),
        ]
        for source, kind, expected_codec in webrtc_cases:
            offer = H.build_webrtc_offer(kind="audio" if kind == "audio" else "video")
            status, headers, body = engine.http(
                f"/api/webrtc?src={source}", method="POST",
                headers={"Origin": APP_ORIGIN,
                         "X-CamDeck-Capability": tokens[source]["read"],
                         "Content-Type": "application/sdp"},
                body=offer.encode(), timeout=30)
            answer = body.decode(errors="replace")
            (outdir / f"21_webrtc_{source}_answer.sdp").write_text(answer, encoding="utf-8")
            parsed = H.parse_sdp(answer)
            codecs = [codec for media in parsed["medias"]
                      for codec in media["rtpmap"].values()]
            candidate_ok, candidate_detail = H.loopback_host_candidates(
                parsed["candidates"])
            direction_ok = any(media["kind"] == kind and media["direction"] == "sendonly"
                               for media in parsed["medias"])
            ok = (status in (200, 201) and expected_codec in codecs and direction_ok
                  and candidate_ok)
            matrix.check(f"webrtc.{source}", f"WebRTC {kind} {source}",
                         f"answer {expected_codec} sendonly, loopback host candidate",
                         {"status": status, "codecs": codecs,
                          "direction_ok": direction_ok,
                          "candidates": candidate_detail,
                          "sdp_head": answer[:200]},
                         ok)
            matrix.row(source, "webrtc", "PASS" if ok else "FAIL",
                       f"HTTP {status}, SDP {kind} sendonly {expected_codec}, "
                       f"{candidate_detail}")

        # ---- snapshot (VID-14) --------------------------------------------
        status, headers, body = engine.http(
            "/api/frame.jpeg?src=h264",
            headers={"Origin": APP_ORIGIN,
                     "X-CamDeck-Capability": tokens["h264"]["snapshot"]},
            timeout=30)
        ok = status == 200 and body[:2] == b"\xff\xd8" and len(body) > 1000
        snapshot_path = outdir / "22_snapshot_h264.jpg"
        snapshot_path.write_bytes(body)
        matrix.check("snapshot.h264", "JPEG snapshot with snapshot capability",
                     "200 image/jpeg", {"status": status, "bytes": len(body),
                                         "magic": body[:2].hex(),
                                         "content_type": headers.get("content-type")}, ok)

        # ---- sockets during media/WebRTC (no wildcard UDP, loopback only) --
        socket_snapshots = []

        def snapshot_sockets(label: str) -> dict:
            sockets = H.process_sockets(engine.process.pid)
            # Closed/transitional connection rows are reported by Get-NetTCPConnection
            # with a 0.0.0.0 duplicate and RemotePort 0; they are not a listening or
            # connected surface, so only real peers are considered.
            active_connections = [row for row in sockets.get("tcp_connections", [])
                                  if not row["remote"].endswith(":0")]
            non_loopback = [row for row in sockets.get("tcp_listeners", [])
                            + active_connections
                            + sockets.get("udp_endpoints", [])
                            if not H.endpoint_is_loopback(row["local"])]
            socket_snapshots.append({"label": label, "sockets": sockets,
                                     "active_connections": active_connections,
                                     "non_loopback": non_loopback})
            return sockets

        # Start an MSE stream and snapshot sockets while it is active.
        mse_status: dict = {}

        def stream_mse():
            status, _, _ = engine.http(
                "/api/stream.mp4?src=h264&duration=4",
                headers={"X-CamDeck-Capability": tokens["h264"]["read"]}, timeout=40)
            mse_status["status"] = status

        thread = threading.Thread(target=stream_mse)
        thread.start()
        time.sleep(2.0)
        snapshot_sockets("mse-active")
        thread.join(timeout=60)

        # Create a fresh WebRTC peer connection and snapshot sockets immediately: this
        # is where pion used to open wildcard UDP mDNS sockets (C02 finding).
        offer = H.build_webrtc_offer(kind="video")
        status, _, _ = engine.http(
            f"/api/webrtc?src=h264", method="POST",
            headers={"Origin": APP_ORIGIN, "X-CamDeck-Capability": tokens["h264"]["read"],
                     "Content-Type": "application/sdp"},
            body=offer.encode(), timeout=30)
        time.sleep(0.5)
        snapshot_sockets("webrtc-active")

        non_loopback_all = [row for snapshot in socket_snapshots
                            for row in snapshot["non_loopback"]]
        udp_wildcard = [
            row for snapshot in socket_snapshots
            for row in snapshot["sockets"].get("udp_endpoints", [])
            if not H.endpoint_is_loopback(row["local"])
        ]
        matrix.check("sockets.no-wildcard", "no wildcard UDP/TCP socket during "
                     "WebRTC/MSE (pion mDNS disabled)",
                     "every endpoint 127.0.0.1/::1", 
                     {"non_loopback": non_loopback_all,
                      "udp_wildcard": udp_wildcard,
                      "snapshots": [snapshot["label"] for snapshot in socket_snapshots]},
                     not non_loopback_all and not udp_wildcard)
        matrix.evidence.write("40_sockets_during_media.json", socket_snapshots,
                              "engine sockets during MSE and WebRTC sessions")
    except Exception as exc:  # noqa: BLE001 - recorded as harness error
        matrix.evidence.write("98_harness_error.txt", repr(exc),
                              "harness exception")
        matrix.evidence.finalize(matrix.summary({"result": "harness-error",
                                                 "detail": repr(exc),
                                                 "camera_stderr": camera.stderr_text()[:1000],
                                                 "engine_stderr": engine.stderr_text()[:1000]}))
        print(f"harness error: {exc}", file=sys.stderr)
        return 2
    finally:
        try:
            engine.stop()
        finally:
            camera.stop()
            stop_publishers(publishers or {})
            time.sleep(0.3)

    summary = matrix.summary({
        "result": "pass" if not matrix.failed else "fail",
        "engine_binary": str(args.engine),
        "engine_binary_sha256": H.hashlib.sha256(
            Path(args.engine).read_bytes()).hexdigest(),
        "api_port": api_port,
        "camera_rtsp_port": cam_port,
        "app_origin": APP_ORIGIN,
        "synthetic_only": True,
    })
    matrix.evidence.write("21_media_matrix.json", summary, "C10 media matrix")
    matrix.evidence.write("23_feature_matrix.tsv",
                          "source\ttransport\tresult\tdetail\n" + "\n".join(
                              f"{row['source']}\t{row['transport']}\t{row['result']}\t"
                              f"{row['detail']}" for row in matrix.rows) + "\n",
                          "feature matrix as TSV")
    matrix.evidence.finalize(summary)
    print(json.dumps({"checks": len(matrix.checks), "failed": len(matrix.failed),
                      "result": summary["result"]}, indent=2))
    for check in matrix.failed:
        print("FAILED:", check["id"], check["observed"], file=sys.stderr)
    return 0 if not matrix.failed else 1


if __name__ == "__main__":
    sys.exit(main())


