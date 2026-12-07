#!/usr/bin/env python3
"""Shared harness for the C10 engine security/media matrices.

Loopback only, synthetic media only, no secrets: every key used here is generated in
this process for the test run and never written to disk. The engine is started exactly
like the CamDeck supervisor starts it: an empty argv plus one CAMDECK-PIPE/1 frame on
stdin (session key + in-memory YAML).

The media/SDP helpers are adapted from ``scripts/engine/poc_stream_check.py`` (C02) so
the C02 synthetic matrix can be re-run against the minimised engine with the new
capability-token and preflight contract.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import http.client
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

IS_WINDOWS = os.name == "nt"

# ------------------------------------------------------------------ capabilities

OPS_READ = 0b001
OPS_SNAPSHOT = 0b010
OPS_PTZ = 0b100


def mint_capability(key: bytes, stream: str, ops: int, ttl: int = 60,
                    now: int | None = None) -> str:
    """Mint a C05 capability token exactly like crates/security/src/token.rs."""
    if now is None:
        now = int(time.time())
    nonce = secrets.token_hex(8)
    claims = {"v": 1, "s": stream, "e": now + ttl, "o": ops, "n": nonce}
    claims_json = json.dumps(claims, separators=(",", ":")).encode()
    claims_b64 = base64.urlsafe_b64encode(claims_json).rstrip(b"=").decode()
    mac = hmac.new(key, digestmod=hashlib.sha256)
    mac.update(b"camdeck-fork/capability-token/v1\x00")
    mac.update(claims_b64.encode())
    mac.update(b"\x00")
    return "c1." + claims_b64 + "." + base64.urlsafe_b64encode(mac.digest()).rstrip(b"=").decode()


def control_request_headers(key: bytes, port: int, path: str = "/control/health",
                            method: str = "GET", timestamp: int | None = None,
                            nonce: str | None = None, host: str | None = None) -> dict:
    timestamp = timestamp if timestamp is not None else int(time.time())
    nonce = nonce or secrets.token_hex(8)
    host = host or f"127.0.0.1:{port}"
    mac = hmac.new(key, digestmod=hashlib.sha256)
    mac.update(b"camdeck-fork/control-request/v1\x00")
    for part in (method, path, str(timestamp), nonce, host):
        mac.update(part.encode())
        mac.update(b"\x00")
    return {
        "X-CamDeck-Timestamp": str(timestamp),
        "X-CamDeck-Nonce": nonce,
        "X-CamDeck-Signature": mac.hexdigest(),
    }


def server_proof_ok(key: bytes, status: int, nonce: str, proof: str) -> bool:
    mac = hmac.new(key, digestmod=hashlib.sha256)
    mac.update(b"camdeck-fork/control-response/v1\x00")
    for part in (str(status), nonce):
        mac.update(part.encode())
        mac.update(b"\x00")
    return hmac.compare_digest(mac.hexdigest(), (proof or "").lower())


# ------------------------------------------------------------------ handshake

def encode_handshake(key: bytes, config: bytes, version: str = "CAMDECK-PIPE/1",
                     digest: str | None = None, length: int | None = None) -> bytes:
    key_b64 = base64.urlsafe_b64encode(key).rstrip(b"=").decode()
    digest = digest if digest is not None else hashlib.sha256(config).hexdigest()
    length = length if length is not None else len(config)
    line = f"{version} {key_b64} {length} {digest}\n".encode()
    return line + config


# ---------------------------------------------------------------------- process

class Engine:
    """One engine instance started with a CAMDECK-PIPE/1 stdin handshake."""

    def __init__(self, binary: Path, key: bytes, config: str, cwd: Path,
                 log_dir: Path | None = None):
        self.binary = Path(binary)
        self.key = key
        self.config = config.encode()
        self.cwd = Path(cwd)
        self.process: subprocess.Popen | None = None
        self.port = 0
        self.log_dir = Path(log_dir) if log_dir is not None else Path(cwd).parent
        self.log_dir.mkdir(parents=True, exist_ok=True)
        self.stderr_path = self.log_dir / f"engine-{cwd.name}-stderr.log"
        self._stderr_handle = None

    def start(self, handshake: bytes | None = None, timeout: float = 10.0) -> None:
        # stderr goes to a file so diagnostics can be read without blocking on a pipe
        # (a full pipe would deadlock the parent while the child is still running).
        self._stderr_handle = open(self.stderr_path, "wb")
        self.process = subprocess.Popen(
            [str(self.binary)], cwd=str(self.cwd), stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL, stderr=self._stderr_handle)
        assert self.process.stdin is not None
        if handshake is None:
            handshake = encode_handshake(self.key, self.config)
        try:
            self.process.stdin.write(handshake)
            self.process.stdin.flush()
        except BrokenPipeError:
            pass
        finally:
            self.process.stdin.close()

    def wait_port(self, port: int, timeout: float = 10.0) -> bool:
        self.port = port
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.process is not None and self.process.poll() is not None:
                return False
            try:
                with socket.create_connection(("127.0.0.1", port), 0.25):
                    return True
            except OSError:
                time.sleep(0.05)
        return False

    def stop(self) -> int:
        if self.process is None:
            return 0
        if self.process.poll() is None:
            self.process.terminate()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=5)
        if self._stderr_handle is not None:
            self._stderr_handle.close()
            self._stderr_handle = None
        return self.process.returncode

    def stderr_text(self) -> str:
        try:
            return self.stderr_path.read_text(encoding="utf-8", errors="replace")[-4000:]
        except OSError:
            return ""

    def http(self, path: str, method: str = "GET", headers: dict | None = None,
             body: bytes | None = None, host: str | None = None,
             timeout: float = 20.0):
        """One HTTP request; never follows redirects."""
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=timeout)
        all_headers = {"Host": host or f"127.0.0.1:{self.port}"}
        all_headers.update(headers or {})
        try:
            conn.request(method, path, body=body, headers=all_headers)
            response = conn.getresponse()
            data = response.read()
            return response.status, {k.lower(): v for k, v in response.getheaders()}, data
        finally:
            conn.close()


def run(cmd: list[str], timeout: float = 120.0) -> dict:
    process = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    return {
        "command": cmd,
        "exit_code": process.returncode,
        "stdout": process.stdout[-4000:],
        "stderr": process.stderr[-4000:],
    }


def free_port() -> int:
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


# ---------------------------------------------------------------------- evidence

class Evidence:
    def __init__(self, outdir: Path, label: str):
        self.outdir = Path(outdir)
        self.outdir.mkdir(parents=True, exist_ok=True)
        self.label = label
        self.manifest: list[dict] = []

    def write(self, name: str, data, description: str) -> str:
        path = self.outdir / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(data, (dict, list)):
            text = json.dumps(data, indent=2, sort_keys=True)
        else:
            text = str(data)
        path.write_text(text, encoding="utf-8")
        self.manifest.append({
            "file": name,
            "description": description,
            "bytes": path.stat().st_size,
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        })
        return str(path)

    def finalize(self, summary: dict) -> str:
        summary = dict(summary)
        summary["manifest"] = self.manifest
        self.write("99_evidence_manifest.json", summary, "matrix summary and manifest")
        return str(self.outdir / "99_evidence_manifest.json")


# ------------------------------------------------------------------ media / SDP

def generate_media(workdir: Path, ffmpeg: str) -> dict:
    """Synthetic H.264, H.265 and G.711 A-law sources (10 s, tiny)."""
    media = Path(workdir) / "media"
    media.mkdir(parents=True, exist_ok=True)
    jobs = {
        "h264.mp4": [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-t", "10",
            "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
            "-pix_fmt", "yuv420p", "-g", "30", "-f", "mp4", str(media / "h264.mp4"),
        ],
        "h265.mp4": [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-t", "10",
            "-c:v", "libx265", "-preset", "ultrafast", "-x265-params",
            "log-level=error", "-pix_fmt", "yuv420p", "-g", "30",
            "-f", "mp4", str(media / "h265.mp4"),
        ],
        "g711_alaw.wav": [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=8000:duration=10",
            "-c:a", "pcm_alaw", "-ac", "1", "-f", "wav",
            str(media / "g711_alaw.wav"),
        ],
    }
    report = {"ffmpeg": ffmpeg, "jobs": {}}
    for name, cmd in jobs.items():
        result = run(cmd)
        path = media / name
        result["output"] = str(path)
        result["output_size_bytes"] = path.stat().st_size if path.exists() else None
        report["jobs"][name] = result
        if result["exit_code"] != 0:
            raise RuntimeError(f"ffmpeg media generation failed for {name}: {result['stderr']}")
    report["probe"] = {}
    for name in jobs:
        report["probe"][name] = run([
            "ffprobe", "-hide_banner", "-v", "error", "-show_entries",
            "stream=codec_type,codec_name", "-of", "json", str(media / name)])
    return report


def build_webrtc_offer(kind: str = "av") -> str:
    """Minimal SDP offer with loopback ICE credentials (no STUN/TURN)."""
    fingerprint = ":".join("%02X" % ((i * 37) % 256) for i in range(32))
    video = [
        "m=video 9 UDP/TLS/RTP/SAVPF 96 99",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:abcd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle",
        "a=fingerprint:sha-256 " + fingerprint,
        "a=setup:actpass",
        "a=mid:0",
        "a=recvonly",
        "a=rtcp-mux",
        "a=rtpmap:96 H264/90000",
        "a=rtcp-fb:96 nack",
        "a=rtcp-fb:96 nack pli",
        "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
        "a=rtpmap:99 H265/90000",
    ]
    audio = [
        "m=audio 9 UDP/TLS/RTP/SAVPF 8 0",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:abcd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle",
        "a=fingerprint:sha-256 " + fingerprint,
        "a=setup:actpass",
        "a=mid:1",
        "a=recvonly",
        "a=rtcp-mux",
        "a=rtpmap:8 PCMA/8000",
        "a=rtpmap:0 PCMU/8000",
    ]
    lines = ["v=0", "o=- 1234567890 2 IN IP4 127.0.0.1", "s=-", "t=0 0"]
    if kind == "av":
        lines.append("a=group:BUNDLE 0 1")
    elif kind == "audio":
        lines.append("a=group:BUNDLE 1")
    else:
        lines.append("a=group:BUNDLE 0")
    lines.append("a=msid-semantic: WMS")
    lines.extend(video if kind != "audio" else [])
    lines.extend(audio if kind != "video" else [])
    # pion's SDP parser requires CRLF; a bare-LF body is rejected.
    return "\r\n".join(lines) + "\r\n"


def parse_sdp(text: str) -> dict:
    medias: list[dict] = []
    candidates: list[dict] = []
    current: dict | None = None
    for line in text.splitlines():
        if line.startswith("m="):
            parts = line[2:].split()
            current = {"kind": parts[0], "protocol": parts[2],
                       "payloads": parts[3:], "rtpmap": {}, "direction": None,
                       "mid": None}
            medias.append(current)
        elif line.startswith("a=rtpmap:") and current is not None:
            value = line[len("a=rtpmap:"):]
            pt, _, rest = value.partition(" ")
            current["rtpmap"][pt] = rest.split("/")[0]
        elif line.startswith("a=mid:") and current is not None:
            current["mid"] = line[len("a=mid:"):]
        elif line.startswith("a=") and current is not None and line[2:] in (
                "sendonly", "recvonly", "inactive", "sendrecv"):
            current["direction"] = line[2:]
        elif line.startswith("a=candidate:"):
            payload = line[len("a=candidate:"):]
            parts = payload.split()
            candidate = {"raw": line, "address": parts[4] if len(parts) > 4 else ""}
            for i, part in enumerate(parts):
                if part == "typ" and i + 1 < len(parts):
                    candidate["type"] = parts[i + 1]
            candidates.append(candidate)
    return {"medias": medias, "candidates": candidates}


def loopback_host_candidates(candidates: list[dict]) -> tuple[bool, str]:
    if not candidates:
        return False, "no ICE candidates in the SDP answer"
    for candidate in candidates:
        if candidate.get("type") != "host":
            return False, f"non-host candidate: {candidate['raw']}"
        if candidate["address"] not in ("127.0.0.1", "::1"):
            return False, f"non-loopback candidate: {candidate['raw']}"
    return True, f"{len(candidates)} loopback host candidate(s)"


# -------------------------------------------------------------------- sockets

def powershell_json(script: str) -> list[dict]:
    process = subprocess.run(["powershell", "-NoProfile", "-NonInteractive",
                              "-Command", script], capture_output=True, text=True,
                             timeout=120)
    if not process.stdout.strip():
        return []
    try:
        parsed = json.loads(process.stdout)
    except Exception:
        return []
    if isinstance(parsed, dict):
        return [parsed]
    return [item for item in parsed if isinstance(item, dict)]


def process_sockets(pid: int) -> dict:
    """TCP listeners/connections and UDP endpoints owned by one process."""
    if not IS_WINDOWS:
        process = subprocess.run(["ss", "-tulpn"], capture_output=True, text=True)
        rows = [line for line in process.stdout.splitlines() if f"pid={pid}," in line]
        return {"pid": pid, "raw": rows, "source": "ss -tulpn"}

    # The unfiltered cmdlet is used because `-State Listen` does not report Go's
    # listeners on this host (they come back with State=null). Classification:
    #   * a listener row has State null/0 and RemoteAddress 0.0.0.0/:: with RemotePort 0;
    #   * for each such port, Get-NetTCPConnection can additionally emit a duplicate
    #     0.0.0.0 row (a false positive); a duplicate is kept only when there is no
    #     specific-address row for the same port, so a real wildcard listener is still
    #     detected and reported.
    tcp_rows = powershell_json(
        f"Get-NetTCPConnection -OwningProcess {pid} -ErrorAction SilentlyContinue | "
        "Select-Object LocalAddress,LocalPort,RemoteAddress,RemotePort,State | "
        "ConvertTo-Json -Depth 3 -Compress")
    udp_rows = powershell_json(
        f"Get-NetUDPEndpoint -OwningProcess {pid} -ErrorAction SilentlyContinue | "
        "Select-Object LocalAddress,LocalPort | ConvertTo-Json -Depth 3 -Compress")

    rows = []
    for item in tcp_rows:
        address = str(item.get("LocalAddress") or "")
        port = item.get("LocalPort")
        local = f"[{address}]:{port}" if ":" in address else f"{address}:{port}"
        remote_address = str(item.get("RemoteAddress") or "")
        remote_port = item.get("RemotePort")
        remote = (f"[{remote_address}]:{remote_port}" if ":" in remote_address
                  else f"{remote_address}:{remote_port}")
        rows.append({"proto": "TCP", "local": local, "remote": remote,
                     "state": item.get("State"), "_port": port,
                     "_address": address})

    listeners, connections = [], []
    # A 0.0.0.0 duplicate row must be ignored whenever any specific-address row exists
    # for the same port (established connection or listener); it is an artifact of the
    # cmdlet, not a wildcard bind.
    specific_ports = {row["_port"] for row in rows
                      if row["_address"] not in ("0.0.0.0", "::", "")
                      and row["_port"] is not None}
    listener_candidates = [row for row in rows
                           if row["state"] in (None, 0, "None", "")
                           and row["_port"] is not None
                           and not (row["_address"] in ("0.0.0.0", "::", "")
                                    and row["_port"] in specific_ports)]
    for row in listener_candidates:
        listeners.append({key: value for key, value in row.items()
                          if not key.startswith("_")})
    for row in rows:
        if row in listener_candidates:
            continue
        connections.append({key: value for key, value in row.items()
                            if not key.startswith("_")})

    def format_udp(item: dict) -> dict:
        address = str(item.get("LocalAddress") or "")
        port = item.get("LocalPort")
        local = f"[{address}]:{port}" if ":" in address else f"{address}:{port}"
        return {"proto": "UDP", "local": local, "remote": "*:*", "state": None}

    udp = [format_udp(item) for item in udp_rows]
    return {"pid": pid, "tcp_listeners": listeners, "tcp_connections": connections,
            "udp_endpoints": udp, "source": "Get-NetTCPConnection/Get-NetUDPEndpoint"}


def endpoint_is_loopback(local: str) -> bool:
    host = local
    if host.startswith("["):
        host = host[1:host.index("]")]
    else:
        host = host.rsplit(":", 1)[0]
    return host in ("127.0.0.1", "::1")


def find_ffmpeg() -> str:
    for name in ("ffmpeg", "ffmpeg.exe"):
        found = shutil.which(name)
        if found:
            return found
    raise RuntimeError("ffmpeg not found on PATH")


def find_ffprobe() -> str:
    for name in ("ffprobe", "ffprobe.exe"):
        found = shutil.which(name)
        if found:
            return found
    raise RuntimeError("ffprobe not found on PATH")


def tree_hash(root: Path) -> dict[str, str]:
    """Hash every regular file under root (relative posix path -> sha256)."""
    result = {}
    if not Path(root).exists():
        return result
    for path in sorted(Path(root).rglob("*")):
        if path.is_file():
            result[path.relative_to(root).as_posix()] = hashlib.sha256(
                path.read_bytes()).hexdigest()
    return result
