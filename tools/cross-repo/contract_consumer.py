#!/usr/bin/env python3
"""Caller-side consumer of the published ``contracts/issue-task/v1`` contract (C13).

This is the *consumer* half of the cross-repo wiring: CamDeck Fork only ever vendors the
frozen contract, so every build must prove that the bytes it reads are still exactly the
bytes the reviewed authority pin describes.

The consumer is **offline by default**: it verifies against the committed
``tools/cross-repo/authority-lock.json`` fixture and needs no network, no token and no
mutable remote.  Two opt-in checks are layered on top for maintainers:

``--authority PATH``
    a local checkout of ``Shawlaw/UpstreamSync``; its ``HEAD`` must be the pinned commit and
    ``contracts/issue-task/v1`` must be byte-identical to the vendored tree.

``--cli PATH`` (or auto-detected ``upstream-sync``)
    the authority CLI's ``contract verify --path contracts/issue-task/v1``.  UpstreamSync
    publishes **no release/tag yet**, so there is no published CLI artifact to fetch; when
    the CLI is absent the check is reported as ``BLOCKED_DEPENDENCY`` (never as a pass),
    and the exit status only becomes non-zero with ``--require-cli``.

Exit codes: ``0`` verified (``BLOCKED_DEPENDENCY`` items are allowed and reported),
``1`` a contract/pin violation, ``2`` the lock is unreadable/malformed, ``3``
``--require-cli`` was given but the authority CLI is unavailable or failing.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

TOOL_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOL_DIR.parents[1]
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))

import authority_lock  # noqa: E402

SCHEMA = "camdeck.cross-repo.contract-consumer/v1"
CLI_ENV = "CAMDECK_UPSTREAM_SYNC_CLI"
CLI_RELATIVE_CANDIDATES = (
    Path("venv-upstreamsync") / "Scripts" / "upstream-sync.exe",
    Path("venv-upstreamsync") / "bin" / "upstream-sync",
)


def find_shared_agent_local() -> Path | None:
    """Locate the shared ``.agent-local`` directory (works from a git worktree too)."""
    for base in (REPO_ROOT, *REPO_ROOT.parents):
        for candidate in (base / ".agent-local", base):
            if candidate.name == ".agent-local" and (candidate / "taskpack").is_dir():
                return candidate
    return None


def find_authority_cli(explicit: Path | None = None) -> Path | None:
    """Best-effort discovery of an already-installed authority CLI (no network, no pip)."""
    if explicit is not None:
        return explicit if explicit.is_file() else None
    env = os.environ.get(CLI_ENV)
    if env:
        candidate = Path(env)
        if candidate.is_file():
            return candidate
    shared = find_shared_agent_local()
    if shared is not None:
        for relative in CLI_RELATIVE_CANDIDATES:
            candidate = shared / relative
            if candidate.is_file():
                return candidate
    found = shutil.which("upstream-sync")
    return Path(found) if found else None


def run_authority_cli(cli: Path, contract_dir: Path, timeout: int = 180) -> dict[str, Any]:
    """Run ``upstream-sync --version`` and ``contract verify --path`` and record both."""
    report: dict[str, Any] = {"path": str(cli), "status": "FAIL", "commands": []}
    version = subprocess.run(
        [str(cli), "--version"], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout
    )
    report["commands"].append(
        {"argv": [str(cli), "--version"], "exit_code": version.returncode, "stdout": version.stdout.strip()}
    )
    if version.returncode != 0:
        report["reason"] = f"--version exited {version.returncode}"
        return report
    report["version"] = version.stdout.strip()
    verify = subprocess.run(
        [str(cli), "contract", "verify", "--path", str(contract_dir)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )
    report["commands"].append(
        {
            "argv": [str(cli), "contract", "verify", "--path", str(contract_dir)],
            "exit_code": verify.returncode,
            "stdout": verify.stdout.strip(),
            "stderr": verify.stderr.strip(),
        }
    )
    report["verify_exit"] = verify.returncode
    if verify.returncode != 0:
        report["reason"] = f"contract verify exited {verify.returncode}: {verify.stderr.strip()}"
        return report
    if "contract OK" not in verify.stdout or "version=1.0.0" not in verify.stdout:
        report["reason"] = "contract verify output does not report 'contract OK version=1.0.0'"
        return report
    report["status"] = "PASS"
    return report


def consume(
    lock_path: Path = authority_lock.DEFAULT_LOCK,
    contract_dir: Path = authority_lock.DEFAULT_CONTRACT_DIR,
    authority: Path | None = None,
    cli: Path | None = None,
    require_cli: bool = False,
) -> dict[str, Any]:
    lock = authority_lock.load_lock(lock_path)
    report: dict[str, Any] = {
        "schema": SCHEMA,
        "ok": False,
        "lock": str(lock_path),
        "blocked_dependencies": [],
        "checks": [],
    }
    report["vendored"] = authority_lock.verify_vendored(lock, contract_dir)
    report["checks"].append({"name": "vendored-contract", "status": "PASS"})
    report["pin_consistency"] = authority_lock.verify_pin_consistency(lock)
    report["checks"].append({"name": "pin-consistency", "status": "PASS"})

    if authority is not None:
        report["authority_checkout"] = authority_lock.verify_authority_checkout(lock, authority)
        report["checks"].append({"name": "authority-checkout-byte-identity", "status": "PASS"})
    else:
        report["checks"].append(
            {
                "name": "authority-checkout-byte-identity",
                "status": "SKIPPED",
                "note": "no --authority checkout supplied (offline default)",
            }
        )

    cli_path = find_authority_cli(cli)
    cli_report: dict[str, Any]
    if cli_path is None:
        cli_report = {
            "status": "BLOCKED_DEPENDENCY",
            "dependency": "BD-UPSTREAMSYNC-PUBLISHED-CLI",
            "reason": (
                "no authority CLI is installed and Shawlaw/UpstreamSync publishes no "
                "tag/release (no fetchable published artifact); only a source install at the "
                "pinned commit is possible"
            ),
            "unblock_condition": (
                "UpstreamSync publishes a released CLI artifact (or the maintainer installs the "
                f"pinned source commit in an isolated venv and passes --cli {CLI_ENV}=<path>)"
            ),
        }
        report["blocked_dependencies"].append(cli_report)
    else:
        cli_report = run_authority_cli(cli_path, contract_dir)
        if cli_report["status"] == "BLOCKED_DEPENDENCY":
            report["blocked_dependencies"].append(cli_report)
    report["authority_cli"] = cli_report
    report["checks"].append({"name": "authority-cli-contract-verify", "status": cli_report["status"]})

    if cli_report["status"] == "FAIL":
        # A CLI that is present but rejects the vendored contract is a hard failure: the two
        # independent implementations disagree, which is exactly the drift a review must see.
        report["error"] = f"authority CLI check failed: {cli_report.get('reason', 'unknown')}"
        return report
    if require_cli and cli_report["status"] != "PASS":
        report["error"] = "--require-cli was given but the authority CLI check did not pass"
        return report
    report["ok"] = True
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Offline consumer of the vendored issue-task contract")
    parser.add_argument("--lock", type=Path, default=authority_lock.DEFAULT_LOCK)
    parser.add_argument("--contract-dir", type=Path, default=authority_lock.DEFAULT_CONTRACT_DIR)
    parser.add_argument("--authority", type=Path, default=None, help="local pinned UpstreamSync checkout")
    parser.add_argument("--cli", type=Path, default=None, help="authority `upstream-sync` executable")
    parser.add_argument("--require-cli", action="store_true", help="fail (exit 3) when the CLI is unavailable")
    parser.add_argument("--json", type=Path, default=None, help="write the machine-readable report here")
    args = parser.parse_args(argv)

    if args.cli is not None and not args.cli.is_file():
        print(f"FAIL --cli {args.cli} does not exist", file=sys.stderr)
        return 2

    try:
        report = consume(
            lock_path=args.lock,
            contract_dir=args.contract_dir,
            authority=args.authority,
            cli=args.cli,
            require_cli=args.require_cli,
        )
    except authority_lock.LockError as exc:
        print(f"FAIL lock invalid: {exc}", file=sys.stderr)
        return 2
    except authority_lock.ContractViolation as exc:
        print(f"FAIL contract violation: {exc}", file=sys.stderr)
        return 1

    if args.json is not None:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    vendored = report["vendored"]
    print(
        f"vendored contract OK  version={vendored['contract_version']} "
        f"files={vendored['file_count']} SHA256SUMS={vendored['sha256sums_sha256']}"
    )
    print(
        f"authority pin consistent  commit={vendored['authority_commit']} "
        f"({', '.join(report['pin_consistency']['checked'])})"
    )
    for check in report["checks"]:
        if check["name"] in {"vendored-contract", "pin-consistency"}:
            continue
        print(f"  {check['name']}: {check['status']}")
    for blocked in report["blocked_dependencies"]:
        print(f"BLOCKED_DEPENDENCY {blocked.get('dependency', '?')}: {blocked['reason']}")
    if not report["ok"]:
        print(f"FAIL {report.get('error', 'consumer check failed')}", file=sys.stderr)
        return 3 if args.require_cli else 1
    print("RESULT PASS: vendored contract matches the pinned authority lock")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
