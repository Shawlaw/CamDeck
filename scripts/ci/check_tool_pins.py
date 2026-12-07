#!/usr/bin/env python3
"""Assert that the toolchain running in a CI job matches the pin in ``tools.lock.toml``.

``tools.lock.toml`` ``[ci]`` records the versions CI is expected to install (Python,
Node.js, Go, Rust).  The workflows set those versions explicitly, but an action default
or a runner-image change can silently produce a different compiler/test runtime; a green
run then proves nothing about the pinned toolchain.  This script turns the pin into an
assertion: it invokes the tool, normalises its ``--version`` output and compares it with
the lock.

Usage::

    python scripts/ci/check_tool_pins.py                 # every tool present on PATH
    python scripts/ci/check_tool_pins.py --tool go       # one tool (what each job does)
    python scripts/ci/check_tool_pins.py --tool rust --json

Exit codes: 0 = all checked tools match, 1 = mismatch or tool missing, 2 = usage error.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
LOCK_FILE = REPO_ROOT / "tools.lock.toml"


def load_ci_pins(path: Path = LOCK_FILE) -> dict[str, str]:
    with path.open("rb") as handle:
        data = tomllib.load(handle)
    ci = data.get("ci")
    if not isinstance(ci, dict):
        raise SystemExit(f"{path}: missing [ci] table")
    return {key: str(value) for key, value in ci.items() if key in TOOLS}


def run(*command: str) -> str:
    completed = subprocess.run(
        list(command),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=120,
    )
    if completed.returncode != 0:
        raise RuntimeError(
            f"{' '.join(command)} exited {completed.returncode}: {completed.stderr.strip()[:200]}"
        )
    return (completed.stdout or completed.stderr).strip()


def _python_version() -> str:
    # The interpreter running this script is the one the job installed.
    return ".".join(str(part) for part in sys.version_info[:2])


def _node_version() -> str:
    match = re.search(r"v?(\d+\.\d+\.\d+)", run("node", "--version"))
    return match.group(1) if match else ""


def _go_version() -> str:
    match = re.search(r"go(\d+\.\d+\.\d+)", run("go", "version"))
    return match.group(1) if match else ""


def _rust_version() -> str:
    match = re.search(r"rustc (\d+\.\d+\.\d+)", run("rustc", "--version"))
    return match.group(1) if match else ""


TOOLS: dict[str, dict[str, object]] = {
    # name: how to obtain the version, whether a prefix match is enough, the command
    # node/go/rust are exact x.y.z pins: a major-only pin such as "24" can never equal
    # `node --version` (e.g. 24.23.0), so equality is the only sound comparison there.
    # python matches the minor line because setup-python chooses the patch level.
    "python": {"version": _python_version, "prefix": True, "command": (sys.executable, "--version")},
    "node": {"version": _node_version, "prefix": False, "command": ("node", "--version")},
    "go": {"version": _go_version, "prefix": False, "command": ("go", "version")},
    "rust": {"version": _rust_version, "prefix": False, "command": ("rustc", "--version")},
}


def check(tool: str, expected: str) -> dict[str, object]:
    spec = TOOLS[tool]
    command = spec["command"]
    assert isinstance(command, tuple)
    if tool != "python" and shutil.which(command[0]) is None:
        raise RuntimeError(f"{tool}: '{command[0]}' not found on PATH")
    actual = spec["version"]()  # type: ignore[operator]
    if not actual:
        raise RuntimeError(f"{tool}: could not parse version from {run(*command)!r}")
    match = actual.startswith(expected) if spec["prefix"] else actual == expected
    return {"tool": tool, "expected": expected, "actual": actual, "match": match}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--tool",
        action="append",
        choices=[*TOOLS, "all"],
        default=None,
        help="tool to check (repeatable; default: every tool present on PATH)",
    )
    parser.add_argument("--json", action="store_true", help="print a JSON record")
    args = parser.parse_args(argv)

    try:
        pins = load_ci_pins()
    except (OSError, SystemExit) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 2
    if not pins:
        print("FAIL tools.lock.toml [ci] names no known tool", file=sys.stderr)
        return 2

    requested = args.tool or list(pins)
    if "all" in requested:
        requested = list(pins)

    records: list[dict[str, object]] = []
    failed = False
    for tool in requested:
        if tool not in pins:
            print(f"FAIL {tool}: no [ci] pin recorded", file=sys.stderr)
            failed = True
            continue
        try:
            record = check(tool, pins[tool])
        except RuntimeError as exc:
            print(f"FAIL {exc}", file=sys.stderr)
            failed = True
            continue
        records.append(record)
        status = "OK  " if record["match"] else "FAIL"
        if not record["match"]:
            failed = True
        print(f"{status} {tool}: expected {record['expected']}, found {record['actual']}")

    if args.json:
        print(json.dumps({"pins": pins, "checks": records, "ok": not failed}, indent=2))
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
