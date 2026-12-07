#!/usr/bin/env python3
"""Verify the vendored ``issue-task`` v1 contract (CamDeck Fork).

The contract is frozen by the authority repository ``Shawlaw/UpstreamSync`` and is only
ever *vendored* here, never edited.  This script proves three things without importing
the consumer package and without touching the network:

1. every file listed in ``v1/SHA256SUMS`` has exactly the recorded SHA-256;
2. ``v1/`` contains no missing and no unexpected files (a stray ``__pycache__`` or a hand
   edit is caught here);
3. the vendored bytes are identical to the task-pack copy and/or an authority checkout
   when those paths are supplied (byte-identity, not "looks similar").

Exit codes: ``0`` all requested checks passed, ``1`` contract mismatch, ``2`` usage or
missing path.  It is stdlib-only so it can run in any Python 3.11+ environment.

Usage::

    python contracts/issue-task/verify_vendored.py \
        --taskpack .agent-local/taskpack/contracts/issue-task/v1 \
        --authority .agent-local/build/C12/authority-UpstreamSync/contracts/issue-task/v1
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent  # contracts/issue-task
VENDORED = HERE / "v1"
REPO_ROOT = HERE.parents[1]
SUMS_FILE = "SHA256SUMS"


def find_shared_agent_local() -> Path | None:
    """Locate the shared ``.agent-local`` directory (works from a git worktree too)."""
    for base in (REPO_ROOT, *REPO_ROOT.parents):
        for candidate in (base / ".agent-local", base):
            if candidate.name == ".agent-local" and (candidate / "taskpack").is_dir():
                return candidate
    return None


_AGENT_LOCAL = find_shared_agent_local()
DEFAULT_TASKPACK = (
    (_AGENT_LOCAL / "taskpack" / "contracts" / "issue-task" / "v1")
    if _AGENT_LOCAL is not None
    else REPO_ROOT / ".agent-local" / "taskpack" / "contracts" / "issue-task" / "v1"
)
EXPECTED_SUMS_SHA256 = "bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240"
EXPECTED_AUTHORITY_COMMIT = "f9a36ced026acfc596de4193cd2715e1fb7c3f85"
EXPECTED_FILE_COUNT = 13


class VerificationError(Exception):
    """A contract invariant was violated."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(256 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_sums(contract_dir: Path) -> dict[str, str]:
    """Parse ``SHA256SUMS`` strictly (the same format the authority publishes)."""
    sums_path = contract_dir / SUMS_FILE
    if not sums_path.is_file():
        raise VerificationError(f"{sums_path}: missing {SUMS_FILE}")
    sums: dict[str, str] = {}
    for line_no, line in enumerate(sums_path.read_text(encoding="utf-8").splitlines(), start=1):
        if not line.strip():
            continue
        parts = line.split("  ", 1)
        if len(parts) != 2:
            raise VerificationError(f"{sums_path}:{line_no}: malformed SHA256SUMS line")
        digest, name = parts
        if len(digest) != 64 or any(ch not in "0123456789abcdef" for ch in digest):
            raise VerificationError(f"{sums_path}:{line_no}: malformed digest")
        if name in sums:
            raise VerificationError(f"{sums_path}:{line_no}: duplicate entry {name!r}")
        sums[name] = digest
    if not sums:
        raise VerificationError(f"{sums_path}: manifest is empty")
    return sums


def manifest_files(contract_dir: Path) -> list[str]:
    """All regular files under ``contract_dir`` as POSIX-style relative paths."""
    if not contract_dir.is_dir():
        raise VerificationError(f"{contract_dir}: contract directory is missing")
    files: list[str] = []
    for path in sorted(contract_dir.rglob("*")):
        if path.is_file():
            files.append(path.relative_to(contract_dir).as_posix())
    return files


def verify_vendored(contract_dir: Path = VENDORED) -> dict[str, Any]:
    """Check hashes, file set and the pinned ``SHA256SUMS`` digest."""
    sums = read_sums(contract_dir)
    actual = manifest_files(contract_dir)
    missing = sorted(set(sums) - set(actual))
    unexpected = sorted(set(actual) - set(sums) - {SUMS_FILE})
    if missing:
        raise VerificationError("files listed in SHA256SUMS are missing: " + ", ".join(missing))
    if unexpected:
        raise VerificationError(
            "unexpected files not listed in SHA256SUMS (hand edit or stray __pycache__?): "
            + ", ".join(unexpected)
        )
    for name in sorted(sums):
        found = sha256_file(contract_dir / name)
        if found != sums[name]:
            raise VerificationError(f"{name}: expected {sums[name]}, found {found}")
    sums_digest = sha256_file(contract_dir / SUMS_FILE)
    if sums_digest != EXPECTED_SUMS_SHA256:
        raise VerificationError(
            f"{SUMS_FILE}: expected pinned digest {EXPECTED_SUMS_SHA256}, found {sums_digest}"
        )
    if len(actual) != EXPECTED_FILE_COUNT:
        raise VerificationError(f"expected {EXPECTED_FILE_COUNT} files, found {len(actual)}")
    return {
        "contract_dir": str(contract_dir),
        "file_count": len(actual),
        "sha256sums_sha256": sums_digest,
        "files": {name: sums[name] for name in sorted(sums)},
    }


def compare_trees(left: Path, right: Path, label: str) -> dict[str, Any]:
    """Prove byte-identity between the vendored tree and another contract copy."""
    if not right.is_dir():
        raise VerificationError(f"{label}: {right} does not exist")
    left_files = set(manifest_files(left))
    right_files = set(manifest_files(right))
    only_left = sorted(left_files - right_files)
    only_right = sorted(right_files - left_files)
    if only_left or only_right:
        raise VerificationError(
            f"{label}: file sets differ (only vendored: {only_left}, only other: {only_right})"
        )
    mismatches: list[str] = []
    identical: dict[str, str] = {}
    for name in sorted(left_files):
        left_hash = sha256_file(left / name)
        right_hash = sha256_file(right / name)
        identical[name] = left_hash
        if left_hash != right_hash:
            mismatches.append(f"{name}: vendored {left_hash} != {label} {right_hash}")
    if mismatches:
        raise VerificationError(f"{label}: byte-identity failed: " + "; ".join(mismatches))
    return {
        "label": label,
        "path": str(right),
        "file_count": len(identical),
        "identical": True,
        "files": identical,
    }


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--contract-dir",
        type=Path,
        default=VENDORED,
        help=f"vendored contract directory (default: {VENDORED})",
    )
    parser.add_argument(
        "--taskpack",
        type=Path,
        default=DEFAULT_TASKPACK,
        help=f"task-pack copy to compare against (default: {DEFAULT_TASKPACK})",
    )
    parser.add_argument(
        "--authority",
        type=Path,
        default=None,
        help="authority checkout of contracts/issue-task/v1 at the pinned commit (optional)",
    )
    parser.add_argument("--json", action="store_true", help="machine-readable result")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    report: dict[str, Any] = {
        "vendored": None,
        "comparisons": [],
        "skipped": [],
        "ok": False,
        "pinned_authority_commit": EXPECTED_AUTHORITY_COMMIT,
    }
    try:
        report["vendored"] = verify_vendored(args.contract_dir)
        if args.taskpack is not None:
            if args.taskpack.is_dir():
                report["comparisons"].append(
                    compare_trees(args.contract_dir, args.taskpack, "taskpack")
                )
            else:
                report["skipped"].append(f"taskpack copy not present: {args.taskpack}")
        if args.authority is not None:
            report["comparisons"].append(
                compare_trees(args.contract_dir, args.authority, "authority")
            )
        report["ok"] = True
    except VerificationError as exc:
        report["error"] = str(exc)
        if args.json:
            print(json.dumps(report, indent=2, sort_keys=True))
        else:
            print(f"contract verification FAILED: {exc}", file=sys.stderr)
        return 1

    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        vendored = report["vendored"]
        print(
            f"vendored contract OK  dir={vendored['contract_dir']}  "
            f"files={vendored['file_count']}  SHA256SUMS={vendored['sha256sums_sha256']}"
        )
        for name in sorted(vendored["files"]):
            print(f"  {vendored['files'][name]}  {name}")
        for comparison in report["comparisons"]:
            print(
                f"byte-identical to {comparison['label']} copy: "
                f"{comparison['path']} ({comparison['file_count']} files)"
            )
        for note in report["skipped"]:
            print(f"skipped: {note}")
        print(f"pinned authority commit: {EXPECTED_AUTHORITY_COMMIT}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
