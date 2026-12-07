#!/usr/bin/env python3
"""Unit and live-socket integration tests for CamDeck NAS / Docker server mode."""

from __future__ import annotations

import base64
import json
import os
import socket
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import server as srv


class _MockGo2RTCHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    recorded_headers: list[dict[str, str]] = []
    recorded_paths: list[tuple[str, str]] = []

    def log_message(self, format: str, *args) -> None:  # pragma: no cover
        pass

    def do_GET(self) -> None:
        type(self).recorded_paths.append(("GET", self.path))
        type(self).recorded_headers.append({k.lower(): v for k, v in self.headers.items()})

        # Enforce loopback Host & no non-loopback Origin (mirrors go2rtc middlewareLoopbackHost)
        host = (self.headers.get("Host") or "").split(":", 1)[0].lower()
        if host not in ("127.0.0.1", "localhost", ""):
            self.send_error(403, "forbidden host")
            return
        if self.headers.get("Origin"):
            self.send_error(403, "unexpected forwarded origin")
            return

        if self.path == "/api":
            self._reply(200, b'{"version":"1.9.14"}', "application/json")
            return
        if self.path == "/api/xiaomi":
            self._reply(200, b'["10001"]', "application/json")
            return
        if self.path.startswith("/api/xiaomi?"):
            body = json.dumps({
                "sources": [
                    {"name": "客厅云台", "url": "xiaomi://10001:cn@192.168.1.50?did=555&model=isa.camera.hlmax"}
                ]
            }).encode("utf-8")
            self._reply(200, body, "application/json")
            return
        if self.path.startswith("/api/xiaomi/timeline?"):
            body = json.dumps({"segments": [{"start": 1765000000, "duration": 3600}]}).encode("utf-8")
            self._reply(200, body, "application/json")
            return
        if self.path.startswith("/api/xiaomi/playback?"):
            body = json.dumps({"active": True, "is_playback": True, "ts": 1765000123}).encode("utf-8")
            self._reply(200, body, "application/json")
            return
        if self.path == "/video-stream.js":
            self._reply(200, b"export class VideoStream extends HTMLElement {}", "application/javascript")
            return
        if self.path == "/api/config":
            self._reply(200, b"xiaomi:\n  10001: SECRET_TOKEN\n", "text/plain")
            return
        if self.path.startswith("/api/ws?"):
            # Complete RFC 6455 upgrade handshake and echo one binary/text message back
            self.close_connection = True
            self.connection.sendall(
                b"HTTP/1.1 101 Switching Protocols\r\n"
                b"Upgrade: websocket\r\n"
                b"Connection: Upgrade\r\n"
                b"Sec-WebSocket-Accept: dummy-accept\r\n\r\n"
            )
            data = self.connection.recv(1024)
            if data:
                self.connection.sendall(b"ECHO:" + data)
            return
        self.send_error(404)

    def do_PATCH(self) -> None:
        type(self).recorded_paths.append(("PATCH", self.path))
        self._reply(200, b"{}", "application/json")

    def do_DELETE(self) -> None:
        type(self).recorded_paths.append(("DELETE", self.path))
        self._reply(200, b"{}", "application/json")

    def _reply(self, status: int, body: bytes, ctype: str) -> None:
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class TestNasDockerServer(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.tmp_path = Path(self.tmp.name)
        _MockGo2RTCHandler.recorded_headers = []
        _MockGo2RTCHandler.recorded_paths = []

        self.mock_go2rtc = ThreadingHTTPServer(("127.0.0.1", 0), _MockGo2RTCHandler)
        self.go_port = self.mock_go2rtc.server_address[1]
        self.go_thread = threading.Thread(target=self.mock_go2rtc.serve_forever, daemon=True)
        self.go_thread.start()

        self.orig_ports = (srv.GO2RTC_PORT, srv.GO2RTC_RTSP_PORT, srv.GO2RTC_WEBRTC_PORT)
        srv.GO2RTC_PORT = self.go_port
        srv.GO2RTC._clear_http_pool()

        self.patches = [
            patch.object(srv, "DATA_DIR", self.tmp_path),
            patch.object(srv, "CONFIG_PATH", self.tmp_path / "config.json"),
            patch.object(srv, "GO2RTC_YAML", self.tmp_path / "go2rtc.yaml"),
            patch.object(srv, "DEFAULT_SNAPSHOT_DIR", self.tmp_path / "snapshots"),
            patch.object(srv, "DEFAULT_RECORDING_DIR", self.tmp_path / "recordings"),
        ]
        for p in self.patches:
            p.start()
        srv.WEB_AUTH._secret = None
        srv.WEB_AUTH._failures.clear()
        with srv._CAMERA_REGISTRY_LOCK:
            srv._CAMERA_REGISTRY.clear()
            srv._SD_ACTIVE_STREAMS.clear()
            srv._SD_SEEK_GEN.clear()

        self.httpd = ThreadingHTTPServer(("0.0.0.0", 0), srv.AppHandler)
        self.port = self.httpd.server_address[1]
        self.srv_thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.srv_thread.start()

    def tearDown(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.mock_go2rtc.shutdown()
        self.mock_go2rtc.server_close()
        for p in reversed(self.patches):
            p.stop()
        srv.GO2RTC_PORT, srv.GO2RTC_RTSP_PORT, srv.GO2RTC_WEBRTC_PORT = self.orig_ports
        srv.GO2RTC._clear_http_pool()
        self.tmp.cleanup()

    def _req(self, path: str, method: str = "GET", body: bytes | None = None, headers: dict[str, str] | None = None):
        hdrs = dict(headers or {})
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}{path}", data=body, headers=hdrs, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as r:
                return r.status, r.read(), dict(r.headers.items())
        except urllib.error.HTTPError as e:
            return e.code, e.read(), dict(e.headers.items())

    def test_health_and_web_auth_cookie_lifecycle_and_rate_limit(self) -> None:
        with patch.dict(os.environ, {"CAMDECK_DOCKER": "1", "CAMDECK_USER": "nasadmin", "CAMDECK_PASSWORD": "secret-pass"}):
            # /api/health is always unauthenticated for Docker HEALTHCHECK
            code, body, _ = self._req("/api/health")
            self.assertEqual(code, 200)
            self.assertTrue(json.loads(body)["go2rtc_ready"])

            # /api/status & /go2rtc/* must require auth (401)
            code, _, _ = self._req("/api/status")
            self.assertEqual(code, 401)
            code, _, _ = self._req("/go2rtc/video-stream.js")
            self.assertEqual(code, 401)

            # Wrong password rejected (401)
            code, _, _ = self._req(
                "/api/auth/login",
                method="POST",
                body=json.dumps({"username": "nasadmin", "password": "wrong"}).encode(),
                headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}"},
            )
            self.assertEqual(code, 401)

            # Valid login sets HttpOnly cookie
            code, body, hdrs = self._req(
                "/api/auth/login",
                method="POST",
                body=json.dumps({"username": "nasadmin", "password": "secret-pass"}).encode(),
                headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}"},
            )
            self.assertEqual(code, 200)
            set_cookie = hdrs.get("Set-Cookie", "")
            self.assertIn("camdeck_session=", set_cookie)
            self.assertIn("HttpOnly", set_cookie)
            cookie_val = set_cookie.split(";", 1)[0]

            # Authenticated /api/status succeeds with docker_mode=True
            code, body, _ = self._req("/api/status", headers={"Cookie": cookie_val})
            self.assertEqual(code, 200)
            st = json.loads(body)
            self.assertTrue(st["docker_mode"])
            self.assertTrue(st["auth_enabled"])
            self.assertEqual(st["go2rtc_proxy_url"], "/go2rtc")

            # Basic auth also works for headless scripts/NVR
            basic = base64.b64encode(b"nasadmin:secret-pass").decode()
            code, _, _ = self._req("/api/status", headers={"Authorization": f"Basic {basic}"})
            self.assertEqual(code, 200)

            # Rotating CAMDECK_PASSWORD immediately invalidates old session cookie
            with patch.dict(os.environ, {"CAMDECK_PASSWORD": "rotated-pass"}):
                code, _, _ = self._req("/api/status", headers={"Cookie": cookie_val})
                self.assertEqual(code, 401)

            # Rate limiting triggers 429 after MAX_FAILURES
            for _ in range(srv.WebAuthManager.MAX_FAILURES):
                self._req(
                    "/api/auth/login",
                    method="POST",
                    body=json.dumps({"username": "nasadmin", "password": "bad"}).encode(),
                    headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}"},
                )
            code, _, _ = self._req(
                "/api/auth/login",
                method="POST",
                body=json.dumps({"username": "nasadmin", "password": "secret-pass"}).encode(),
                headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}"},
            )
            self.assertEqual(code, 429)

    def test_go2rtc_proxy_allowlist_and_websocket_tunnel(self) -> None:
        # Allowed JS proxy works without leaking Origin to loopback go2rtc
        code, body, _ = self._req("/go2rtc/video-stream.js")
        self.assertEqual(code, 200)
        self.assertIn(b"VideoStream", body)

        # Sensitive go2rtc endpoints MUST be strictly forbidden
        for forbidden in ("/go2rtc/api/config", "/go2rtc/api/xiaomi", "/go2rtc/api/streams", "/go2rtc/api/exit"):
            code, _, _ = self._req(forbidden)
            self.assertEqual(code, 403, f"{forbidden} must be blocked")

        # Invalid src injection rejected on WS & stream.mp4
        code, _, _ = self._req("/go2rtc/api/stream.mp4?src=xiaomi://1:cn@10.0.0.1")
        self.assertEqual(code, 400)

        # Real raw TCP WebSocket tunnel to /go2rtc/api/ws?src=cam_555
        with socket.create_connection(("127.0.0.1", self.port), timeout=5) as s:
            req = (
                "GET /go2rtc/api/ws?src=cam_555 HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{self.port}\r\n"
                f"Origin: http://127.0.0.1:{self.port}\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                "Sec-WebSocket-Version: 13\r\n\r\n"
            ).encode("latin-1")
            s.sendall(req)
            resp = s.recv(4096)
            self.assertIn(b"101 Switching Protocols", resp)
            s.sendall(b"PING_FRAME")
            echoed = s.recv(4096)
            self.assertEqual(echoed, b"ECHO:PING_FRAME")

        # Cross-site WebSocket upgrade blocked (CSWSH defense)
        with socket.create_connection(("127.0.0.1", self.port), timeout=5) as s:
            req = (
                "GET /go2rtc/api/ws?src=cam_555 HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{self.port}\r\n"
                "Origin: https://evil.attacker.example\r\n"
                "Sec-Fetch-Site: cross-site\r\n"
                "Upgrade: websocket\r\n"
                "Connection: Upgrade\r\n"
                "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                "Sec-WebSocket-Version: 13\r\n\r\n"
            ).encode("latin-1")
            s.sendall(req)
            resp = s.recv(4096)
            self.assertIn(b"403", resp)

    def test_reverse_proxy_allowed_hosts_and_port_remapping(self) -> None:
        h = object.__new__(srv.AppHandler)
        h.server = SimpleNamespace(server_address=("0.0.0.0", 8787))

        # Docker port-remapped LAN IP (-p 18787:8787) allowed with matching Origin
        h.headers = {"Host": "192.168.1.100:18787", "Origin": "http://192.168.1.100:18787", "Sec-Fetch-Site": "same-origin"}
        self.assertTrue(h._is_trusted_host())
        self.assertTrue(h._is_trusted_post_origin())

        # Mismatched port in Origin blocked
        h.headers = {"Host": "192.168.1.100:18787", "Origin": "http://192.168.1.100:8787", "Sec-Fetch-Site": "same-site"}
        self.assertFalse(h._is_trusted_post_origin())

        # Custom domain requires CAMDECK_ALLOWED_HOSTS
        h.headers = {"Host": "cam.my-nas.example", "Origin": "https://cam.my-nas.example", "Sec-Fetch-Site": "same-origin"}
        self.assertFalse(h._is_trusted_host())
        with patch.dict(os.environ, {"CAMDECK_ALLOWED_HOSTS": "cam.my-nas.example,nas.home.arpa"}):
            self.assertTrue(h._is_trusted_host())
            self.assertTrue(h._is_trusted_post_origin())

    def test_sd_playback_api_dual_lens_and_boot_bootstrap(self) -> None:
        # Persist one account & run NAS boot stream bootstrap
        srv.save_config({"accounts": {"10001": {"userId": "10001", "passToken": "V1:tok"}}, "region": "cn"})
        srv._bootstrap_registered_streams()

        # Dual-lens isa.camera.hlmax must auto-register both cam_555 and cam_555_ch2!
        with srv._CAMERA_REGISTRY_LOCK:
            self.assertIn("cam_555", srv._CAMERA_REGISTRY)
            self.assertIn("cam_555_ch2", srv._CAMERA_REGISTRY)

        # Unregistered stream rejected (prevents arbitrary SSRF)
        code, _, _ = self._req("/api/sd/timeline?stream_id=cam_unknown")
        self.assertEqual(code, 404)

        # Registered dual-lens channel=2 timeline & 4x playback works and preserves channel=2
        code, body, _ = self._req("/api/sd/timeline?stream_id=cam_555_ch2")
        self.assertEqual(code, 200)
        self.assertEqual(len(json.loads(body)["segments"]), 1)

        code, body, _ = self._req(
            "/api/sd/play",
            method="POST",
            body=json.dumps({"stream_id": "cam_555_ch2", "timestamp": 1765000010, "speed": 4}).encode(),
            headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}"},
        )
        self.assertEqual(code, 200)
        play_resp = json.loads(body)
        self.assertEqual(play_resp["playback_stream"], "sd_cam_555_ch2_1")
        patch_calls = [p for m, p in _MockGo2RTCHandler.recorded_paths if m == "PATCH" and "sd_cam_555_ch2_1" in p]
        self.assertEqual(len(patch_calls), 1)
        self.assertIn("channel%3D2", patch_calls[0])
        self.assertIn("speed%3D4", patch_calls[0])

        # Invalid speed (e.g. 2x) rejected cleanly
        code, _, _ = self._req(
            "/api/sd/play",
            method="POST",
            body=json.dumps({"stream_id": "cam_555_ch2", "timestamp": 1765000010, "speed": 2}).encode(),
            headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}"},
        )
        self.assertEqual(code, 400)

        # Stop cleans up transient SD stream
        code, body, _ = self._req(
            "/api/sd/stop",
            method="POST",
            body=json.dumps({"stream_id": "cam_555_ch2"}).encode(),
            headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}"},
        )
        self.assertEqual(code, 200)
        self.assertTrue(json.loads(body)["stopped"])

    def test_write_go2rtc_yaml_rtsp_auth_and_webrtc_candidates(self) -> None:
        with patch.dict(
            os.environ,
            {
                "CAMDECK_RTSP_USER": "nvr",
                "CAMDECK_RTSP_PASSWORD": "nvr-secret",
                "CAMDECK_WEBRTC_CANDIDATES": "192.168.1.100:8555, stun:8555",
            },
        ):
            srv.write_go2rtc_yaml({"10001": "V1:tok"}, bind_host="0.0.0.0")
        txt = (self.tmp_path / "go2rtc.yaml").read_text(encoding="utf-8")
        self.assertIn('listen: "127.0.0.1:', txt)
        self.assertIn('username: "nvr"', txt)
        self.assertIn('password: "nvr-secret"', txt)
        self.assertIn("candidates:", txt)
        self.assertIn('"192.168.1.100:8555"', txt)


if __name__ == "__main__":
    unittest.main()
