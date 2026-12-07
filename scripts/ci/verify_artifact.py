#!/usr/bin/env python3
"""Verify an artifact directory against its ``SHA256SUMS`` manifest - strictly.

Used by ``verify-artifacts.yml`` (fresh checkout, fresh runner) and by the workflows
right after they build an artifact, so a broken upload is caught before it is offered to
a consumer.  Strictness matters more than convenience here:

* every file in the directory must be listed in the manifest - an unexpected extra file
  (a debug symbol, a stray log, an injected binary) is a failure, not a warning;
* every manifest entry must exist on disk - a truncated upload is a failure;
* paths must be relative, must not escape the directory (``..``, absolute paths) and must
  use POSIX separators;
* every SHA-256 must match, and every digest must be 64 lowercase hex characters;
* the manifest may not list itself;
* a file-count ceiling (``--max-files``) keeps a surprise blob out of the pipeline.

Usage::

    python scripts/ci/verify_artifact.py --root dist/engine
    python scripts/ci/verify_artifact.py --root dist --manifest SHA256SUMS --max-files 12 --json

Exit codes: 0 = verified, 1 = verification failure, 2 = usage/input error.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path, PurePosixPath

DEFAULT_MANIFEST = "SHA256SUMS"


class VerifyFailure(RuntimeError):
    """The artifact does not match its manifest."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_manifest(path: Path) -> dict[str, str]:
    if not path.is_file():
        raise VerifyFailure(f"{path}: manifest is missing")
    entries: dict[str, str] = {}
    for line_no, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        if not line.strip():
            continue
        parts = line.split("  ", 1)
        if len(parts) != 2:
            raise VerifyFailure(f"{path}:{line_no}: malformed line (expected '<sha>  <path>')")
        digest, name = parts
        if len(digest) != 64 or any(char not in "0123456789abcdef" for char in digest):
            raise VerifyFailure(f"{path}:{line_no}: {digest!r} is not a sha256 hex digest")
        if not name or name != name.strip():
            raise VerifyFailure(f"{path}:{line_no}: empty or padded path")
        pure = PurePosixPath(name)
        if pure.is_absolute() or ".." in pure.parts or "\\" in name:
            raise VerifyFailure(f"{path}:{line_no}: unsafe path {name!r}")
        if name in entries:
            raise VerifyFailure(f"{path}:{line_no}: duplicate entry {name!r}")
        if name == path.name:
            raise VerifyFailure(f"{path}:{line_no}: manifest must not list itself")
        entries[name] = digest
    if not entries:
        raise VerifyFailure(f"{path}: manifest is empty")
    return entries


def verify(root: Path, manifest_name: str, max_files: int) -> dict[str, object]:
    if not root.is_dir():
        raise VerifyFailure(f"{root}: artifact directory is missing")
    manifest_path = root / manifest_name
    entries = read_manifest(manifest_path)
    if len(entries) > max_files:
        raise VerifyFailure(
            f"{manifest_path}: {len(entries)} files listed, ceiling is --max-files {max_files}"
        )
    actual: dict[str, str] = {}
    for path in sorted(root.rglob("*")):
        if path.is_file():
            relative = path.relative_to(root).as_posix()
            if relative == manifest_name:
                continue
            actual[relative] = sha256_file(path)
    missing = sorted(set(entries) - set(actual))
    unexpected = sorted(set(actual) - set(entries))
    if missing:
        raise VerifyFailure("files listed in the manifest are missing: " + ", ".join(missing))
    if unexpected:
        raise VerifyFailure(
            "files present but not listed in the manifest (extra files are rejected): "
            + ", ".join(unexpected)
        )
    mismatched = [name for name in sorted(entries) if actual[name] != entries[name]]
    if mismatched:
        raise VerifyFailure("sha256 mismatch: " + ", ".join(mismatched))
    return {
        "root": str(root),
        "manifest": manifest_name,
        "files": len(entries),
        "sha256sums_sha256": sha256_file(manifest_path),
        "entries": entries,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True, help="artifact directory")
    parser.add_argument("--manifest", default=DEFAULT_MANIFEST, help="manifest file name")
    parser.add_argument(
        "--max-files",
        type=int,
        default=16,
        help="maximum number of files the artifact may contain (default 16)",
    )
    parser.add_argument("--json", action="store_true", help="print a JSON record")
    args = parser.parse_args(argv)

    try:
        report = verify(args.root, args.manifest, args.max_files)
    except VerifyFailure as exc:
        if args.json:
            print(json.dumps({"ok": False, "error": str(exc)}, indent=2))
        print(f"FAIL {exc}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps({"ok": True, **report}, indent=2, sort_keys=True))
    else:
        print(
            f"OK   {report['root']}: {report['files']} file(s) match "
            f"{report['manifest']} (manifest sha256 {report['sha256sums_sha256']})"
        )
        for name in sorted(report["entries"]):  # type: ignore[arg-type]
            print(f"  {report['entries'][name]}  {name}")  # type: ignore[index]
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
