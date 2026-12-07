#!/usr/bin/env python3
"""Smoke-test a built CamDeck engine binary on loopback and exit.

``verify-artifacts.yml`` treats "the hash matches" as necessary but not sufficient: the
binary must also **run** as the CamDeck supervisor runs it and behave fail-closed.  This
script does exactly that, with no third-party packages and no real camera, media or
credential:

1. starts the engine with an empty argv plus the one-frame startup handshake on stdin
   (session key + in-memory YAML), exactly like ``crates/security`` + the desktop shell do;
2. waits for the loopback API port;
3. asserts the loopback control API is reachable but *closed*: an unsigned
   ``GET /control/health`` must be rejected, a request signed with the session key must
   return 200 with a valid server proof;
4. asserts the upstream stream surface is gone/fail-closed: ``GET /api/streams`` must be
   404 (it was removed by the minimisation layer - querying it is exactly what a hostile
   client would try), ``GET /api/stream.mp4?src=...`` without a capability token must be
   401, a correctly minted read token must be accepted (not 401/403), and a token minted
   for a different stream must not authorize this stream;
5. terminates the engine.

The handshake version string is *not* duplicated here: it is imported from
``engine/tests/camdeck_harness.py``, the single reviewed definition, so this script holds
no protocol constant of its own.

Usage::

    python scripts/ci/engine_smoke.py --binary dist/engine/go2rtc
    python scripts/ci/engine_smoke.py --binary go2rtc.exe --json

Exit codes: 0 = all smoke assertions passed, 1 = assertion failure, 2 = usage/unrunnable.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import os
import secrets
import socket
import subprocess
import sys
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
HARNESS_DIR = REPO_ROOT / "engine" / "tests"
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import camdeck_harness as harness  # noqa: E402  (path set above)

READ_OPS = 0b001


class SmokeFailure(RuntimeError):
    """A smoke assertion failed."""


def free_port() -> int:
    sock = socket.socket()
    try:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])
    finally:
        sock.close()


def binary_kind(path: Path) -> str:
    with path.open("rb") as handle:
        magic = handle.read(4)
    if magic[:2] == b"MZ":
        return "windows-pe"
    if magic == b"\x7fELF":
        return "linux-elf"
    if magic[:4] in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe"):
        return "mach-o"
    return "unknown"


def host_kind() -> str:
    if os.name == "nt":
        return "windows-pe"
    if sys.platform.startswith("linux"):
        return "linux-elf"
    if sys.platform == "darwin":
        return "mach-o"
    return "unknown"


def request(
    port: int, method: str, path: str, headers: dict[str, str] | None = None
) -> tuple[int, dict[str, str], bytes]:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        connection.request(
            method, path, headers={"Host": f"127.0.0.1:{port}", **(headers or {})}
        )
        response = connection.getresponse()
        body = response.read()
        return response.status, {key.lower(): value for key, value in response.getheaders()}, body
    finally:
        connection.close()


def wait_port(port: int, timeout: float) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), 0.25):
                return True
        except OSError:
            time.sleep(0.05)
    return False


def config_for(port: int) -> str:
    origin = f"http://127.0.0.1:{port}"
    return (
        "log:\n"
        "  level: warn\n"
        "api:\n"
        f'  listen: "127.0.0.1:{port}"\n'
        f'  origin: "{origin}"\n'
        "rtsp:\n"
        '  listen: ""\n'
        "webrtc:\n"
        '  listen: ""\n'
        "  candidates: []\n"
        "streams:\n"
        # A dead loopback source: the smoke test proves the API surface, it must never
        # reach a real camera or the network.
        '  front_door: "rtsp://127.0.0.1:1/not-running#backchannel=0"\n'
    )


def media_headers(origin: str, token: str | None) -> dict[str, str]:
    headers = {"Origin": origin}
    if token is not None:
        headers["X-CamDeck-Capability"] = token
    return headers


def run_smoke(binary: Path, timeout: float) -> dict[str, object]:
    kind = binary_kind(binary)
    if kind != host_kind():
        raise SmokeFailure(
            f"{binary} is {kind} but this host is {host_kind()}: the artifact cannot be "
            "smoke-tested here (run it on a matching runner)"
        )
    port = free_port()
    origin = f"http://127.0.0.1:{port}"
    key = secrets.token_bytes(32)
    handshake = harness.encode_handshake(key, config_for(port).encode())

    process = subprocess.Popen(
        [str(binary)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    checks: list[dict[str, object]] = []

    def record(name: str, status: int, ok: bool) -> None:
        checks.append({"check": name, "status": status, "ok": ok})

    try:
        assert process.stdin is not None
        process.stdin.write(handshake)
        process.stdin.flush()
        process.stdin.close()
        if not wait_port(port, timeout):
            stderr = b""
            if process.poll() is not None and process.stderr is not None:
                stderr = process.stderr.read() or b""
            raise SmokeFailure(
                f"engine did not open 127.0.0.1:{port} within {timeout}s "
                f"(exit={process.poll()}): {stderr.decode(errors='replace')[-400:]}"
            )

        status, _, _ = request(port, "GET", "/control/health")
        record("unsigned loopback control request is rejected", status, status == 401)

        signed = harness.control_request_headers(key, port, "/control/health")
        status, headers, _ = request(port, "GET", "/control/health", signed)
        proof = headers.get("x-camdeck-server-proof", "")
        proof_ok = harness.server_proof_ok(key, status, signed["X-CamDeck-Nonce"], proof)
        record("signed control request returns 200 and a valid server proof", status, status == 200 and proof_ok)

        status, _, _ = request(port, "GET", "/api/streams")
        record("removed upstream endpoint /api/streams is fail-closed (404)", status, status == 404)

        status, _, _ = request(port, "GET", "/api/stream.mp4?src=front_door", media_headers(origin, None))
        record("media endpoint without a capability token is rejected", status, status == 401)

        token = harness.mint_capability(key, "front_door", READ_OPS, ttl=60)
        status, _, _ = request(port, "GET", "/api/stream.mp4?src=front_door", media_headers(origin, token))
        record("media endpoint accepts a correctly minted capability token", status, status not in (401, 403))

        foreign = harness.mint_capability(key, "other_stream", READ_OPS, ttl=60)
        status, _, _ = request(port, "GET", "/api/stream.mp4?src=front_door", media_headers(origin, foreign))
        record("token minted for another stream is refused", status, status in (401, 403))
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)

    failed = [check for check in checks if not check["ok"]]
    if failed:
        raise SmokeFailure(
            "failed checks: "
            + "; ".join(f"{check['check']} (status {check['status']})" for check in failed)
        )
    return {
        "binary": str(binary),
        "binary_kind": kind,
        "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "size_bytes": binary.stat().st_size,
        "engine_exit_code": process.returncode,
        "checks": checks,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", type=Path, required=True, help="engine binary to smoke-test")
    parser.add_argument("--timeout", type=float, default=30.0, help="seconds to wait for the API port")
    parser.add_argument("--json", action="store_true", help="print a JSON record")
    args = parser.parse_args(argv)

    if not args.binary.is_file():
        print(f"FAIL no engine binary at {args.binary}", file=sys.stderr)
        return 2
    try:
        report = run_smoke(args.binary, args.timeout)
    except (SmokeFailure, OSError) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps({"ok": True, **report}, indent=2, sort_keys=True))
    else:
        print(
            f"OK   {report['binary']} ({report['binary_kind']}, "
            f"{report['size_bytes']} bytes, sha256 {report['sha256']})"
        )
        for check in report["checks"]:  # type: ignore[union-attr]
            print(f"  [{check['status']}] {check['check']}")
        print(f"engine exit code after terminate: {report['engine_exit_code']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
