#!/usr/bin/env python3
"""Write a ``SHA256SUMS`` manifest for an artifact directory.

Every uploaded artifact carries a manifest so a consumer can prove that the file they
downloaded is the file CI produced, without trusting the transport or the artifact
service.  The format is the GNU coreutils one (``<hex>  <relative/path>``) so
``sha256sum -c SHA256SUMS`` also works; paths are POSIX-style and sorted, which makes the
manifest itself reproducible.

Usage::

    python scripts/ci/build_manifest.py --root dist/engine
    python scripts/ci/build_manifest.py --root dist --name SHA256SUMS --exclude '*.log'

Exit codes: 0 = manifest written, 1 = no files / unreadable input, 2 = usage error.
"""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import sys
from pathlib import Path

DEFAULT_MANIFEST = "SHA256SUMS"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def collect_files(root: Path, manifest_name: str, exclude: list[str]) -> list[Path]:
    files: list[Path] = []
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(root).as_posix()
        if relative == manifest_name:
            continue
        if any(fnmatch.fnmatch(relative, pattern) for pattern in exclude):
            continue
        files.append(path)
    return files


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True, help="artifact directory")
    parser.add_argument("--name", default=DEFAULT_MANIFEST, help="manifest file name")
    parser.add_argument(
        "--exclude",
        action="append",
        default=[],
        metavar="GLOB",
        help="relative-path glob to exclude (repeatable)",
    )
    args = parser.parse_args(argv)

    if not args.root.is_dir():
        print(f"FAIL artifact directory missing: {args.root}", file=sys.stderr)
        return 1
    files = collect_files(args.root, args.name, args.exclude)
    if not files:
        print(f"FAIL no files to hash under {args.root}", file=sys.stderr)
        return 1

    lines: list[str] = []
    for path in files:
        relative = path.relative_to(args.root).as_posix()
        digest = sha256_file(path)
        lines.append(f"{digest}  {relative}")
        print(f"{digest}  {relative}")
    manifest = args.root / args.name
    manifest.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"wrote {manifest} ({len(lines)} file(s))")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
