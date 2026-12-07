#!/usr/bin/env python3
"""Reproducible build of the CamDeck engine (go2rtc + CamDeck patch).

This is the CamDeck Fork replacement for the upstream ``engine_patch/build_engine.py``
reference script.  Differences from the upstream script (deliberate, see
``docs/engine/poc-report.md``):

* pins are verified before anything is built: the go2rtc base commit (from
  ``engine_patch/BASE_COMMIT``), the SHA-256 of ``engine_patch/go2rtc_camdeck.patch``
  and of every ``engine_patch/new_files/**`` asset, cross-checked against
  ``tools.lock.toml`` when that file is present;
* ``git apply --check`` is executed *and recorded* before ``git apply``;
* the build is offline-friendly: no ``-race``, no re-clone on every run - a supplied
  clone is used to materialise a pristine source tree, so two independent builds can
  be produced from the same immutable input;
* the pinned flags are ``CGO_ENABLED=0 GOTOOLCHAIN=local go build -trimpath
  -buildvcs=false -ldflags=-s -w`` (the upstream script omits ``-buildvcs=false``);
* every invocation emits a JSON provenance record (go version, base commit, patch
  hash, applied file list, flags, output path/size/SHA-256).

Only the Python standard library is used.

Usage examples::

    python scripts/engine/build_engine.py --target windows/amd64 \
        --clone .agent-local/build/c02/src/upstream-clone \
        --work .agent-local/build/c02/build-a \
        --output .agent-local/build/c02/bin/go2rtc-a.exe \
        --provenance .agent-local/build/c02/provenance-a.json

    python scripts/engine/build_engine.py --target darwin/arm64 \
        --clone .agent-local/build/c02/src/upstream-clone \
        --work .agent-local/build/c02/build-mac \
        --output .agent-local/build/c02/bin/go2rtc-darwin-arm64 \
        --provenance .agent-local/build/c02/provenance-mac.json

Exit codes: 0 = build produced and provenance verified, 2 = pin/lock mismatch
(refuses to build), 1 = any other failure.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

# --------------------------------------------------------------------------- pins

ENGINE_REPOSITORY = "AlexxIT/go2rtc"
DEFAULT_REMOTE = "https://github.com/AlexxIT/go2rtc.git"

#: Base commit that the CamDeck patch is generated against (== tag v1.10.0).
PINNED_BASE_COMMIT = "e220416fd477324be6d4e85491b1b2903a8bf4ee"

#: SHA-256 of the unmodified upstream CamDeck patch (see tools.lock.toml).
PINNED_PATCH_SHA256 = "b0362b9a382db8a6ae39f50f6542f418ef1fee806052687019dd4c6ac1f86aac"

#: SHA-256 of engine_patch/BASE_COMMIT (see tools.lock.toml).
PINNED_BASE_COMMIT_FILE_SHA256 = (
    "8424d7d9b2209e516ddf7cd0440bcd3922c7bc57ce2956ad6006b297cf65c28e"
)

#: Pinned Go toolchain (tools.lock.toml [toolchains] go).
PINNED_GO_VERSION = "1.27.4"

#: Pinned build flags.  Kept as separate argv items on purpose so the exact command
#: line is reconstructible from the provenance record.
BUILD_FLAGS = ["-trimpath", "-buildvcs=false", "-ldflags=-s -w"]

TARGETS = {
    "windows/amd64": "windows",
    "windows/386": "windows",
    "darwin/amd64": "darwin",
    "darwin/arm64": "darwin",
    "linux/amd64": "linux",
    "linux/arm64": "linux",
}

REPO_ROOT = Path(__file__).resolve().parents[2]


# ------------------------------------------------------------------------ helpers


class PinError(RuntimeError):
    """Raised when a pinned input does not match the frozen value."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run(cmd: list[str], cwd: Path | None = None, env: dict[str, str] | None = None,
        check: bool = True) -> subprocess.CompletedProcess:
    print("+", " ".join(cmd), flush=True)
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if proc.stdout:
        print(proc.stdout, end="", flush=True)
    if proc.stderr:
        print(proc.stderr, end="", file=sys.stderr, flush=True)
    if check and proc.returncode != 0:
        raise SystemExit(f"command failed ({proc.returncode}): {' '.join(cmd)}")
    return proc


def load_tools_lock(path: Path) -> dict:
    """Best-effort read of the lock file (tomllib on Python >= 3.11)."""
    if not path.is_file():
        return {}
    try:
        import tomllib  # type: ignore[import-not-found]

        with path.open("rb") as fh:
            return tomllib.load(fh)
    except Exception:  # pragma: no cover - fallback for Python < 3.11
        return {}


def verify_pins(patch_dir: Path, tools_lock: Path) -> dict:
    """Verify every pinned input; raise PinError on the first mismatch."""
    base_file = patch_dir / "BASE_COMMIT"
    patch_file = patch_dir / "go2rtc_camdeck.patch"
    new_files_root = patch_dir / "new_files"
    if not base_file.is_file():
        raise PinError(f"missing pin file: {base_file}")
    if not patch_file.is_file():
        raise PinError(f"missing patch file: {patch_file}")
    if not new_files_root.is_dir():
        raise PinError(f"missing patch assets: {new_files_root}")

    base_file_hash = sha256_file(base_file)
    base_commit = base_file.read_text(encoding="utf-8").strip()
    patch_hash = sha256_file(patch_file)

    if base_file_hash != PINNED_BASE_COMMIT_FILE_SHA256:
        raise PinError(
            "engine_patch/BASE_COMMIT sha256 mismatch: "
            f"{base_file_hash} != {PINNED_BASE_COMMIT_FILE_SHA256}"
        )
    if base_commit != PINNED_BASE_COMMIT:
        raise PinError(
            f"engine base commit mismatch: {base_commit} != {PINNED_BASE_COMMIT}"
        )
    if patch_hash != PINNED_PATCH_SHA256:
        raise PinError(
            "engine_patch/go2rtc_camdeck.patch sha256 mismatch: "
            f"{patch_hash} != {PINNED_PATCH_SHA256}"
        )

    # Individual patch assets are verified against the lock when available.
    expected_assets: dict[str, str] = {}
    lock = load_tools_lock(tools_lock)
    for key, value in (lock.get("engine_patch_assets") or {}).items():
        expected_assets[key] = value
    new_file_hashes = {}
    for src in sorted(new_files_root.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(patch_dir).as_posix()
        new_file_hashes[rel] = sha256_file(src)
    lock_base = (lock.get("upstreams") or {}).get("engine_base_commit")
    if lock_base and lock_base != base_commit:
        raise PinError(f"tools.lock.toml engine_base_commit mismatch: {lock_base}")
    if expected_assets:
        # every locked engine_patch asset must exist on disk and match its hash
        repo_root = patch_dir.parent
        for rel, digest in expected_assets.items():
            if not rel.startswith("engine_patch/"):
                continue
            src = repo_root / rel
            if not src.is_file():
                raise PinError(f"locked patch asset missing: {rel} ({src})")
            actual = sha256_file(src)
            if actual != digest:
                raise PinError(
                    f"locked patch asset sha256 mismatch for {rel}: "
                    f"{actual} != {digest}"
                )

    return {
        "engine_patch_dir": str(patch_dir),
        "base_commit": base_commit,
        "base_commit_file_sha256": base_file_hash,
        "patch_file": str(patch_file),
        "patch_sha256": patch_hash,
        "new_files_sha256": new_file_hashes,
        "tools_lock_checked": bool(lock),
    }


def go_version(go: str) -> str:
    proc = run([go, "version"], check=True)
    return (proc.stdout or "").strip()


def git(cwd: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    return run(["git", *args], cwd=cwd, check=check)


def prepare_source(clone: Path | None, remote: str, work: Path, fresh: bool) -> tuple[Path, dict]:
    """Materialise a pristine source tree at the pinned commit."""
    work = work.resolve()
    source = work / "source"
    clone_dir = work / "upstream-clone"
    if clone is not None:
        try:
            clone.resolve().relative_to(work)
        except ValueError:
            pass
        else:
            raise SystemExit(
                "--clone must not live inside --work: a clean build removes --work"
            )
    if fresh and work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True, exist_ok=True)

    info: dict = {"work_dir": str(work)}
    if clone is not None:
        clone = clone.resolve()
        if not (clone / ".git").exists() and not (clone / "HEAD").exists():
            raise SystemExit(f"--clone does not look like a git clone: {clone}")
        cat = git(clone, "cat-file", "-e", PINNED_BASE_COMMIT, check=False)
        if cat.returncode != 0:
            raise SystemExit(
                f"supplied clone does not contain pinned commit {PINNED_BASE_COMMIT}: {clone}"
            )
        info["source_clone"] = str(clone)
        clone_ref = str(clone)
    else:
        info["source_clone"] = remote
        if not clone_dir.exists():
            git(work, "clone", "--no-checkout", remote, str(clone_dir))
        clone_ref = str(clone_dir)
        git(clone_dir, "cat-file", "-e", PINNED_BASE_COMMIT)

    if source.exists():
        shutil.rmtree(source)
    # Local clone: independent object store, no hardlinks, no checkout yet.
    git(work, "clone", "--no-hardlinks", "--no-checkout", clone_ref, str(source))
    git(source, "checkout", "-f", PINNED_BASE_COMMIT)
    git(source, "clean", "-fdx")

    head = (git(source, "rev-parse", "HEAD").stdout or "").strip()
    if head != PINNED_BASE_COMMIT:
        raise SystemExit(f"source tree HEAD {head} != pinned {PINNED_BASE_COMMIT}")
    status = (git(source, "status", "--porcelain").stdout or "").strip()
    if status:
        raise SystemExit(f"source tree is not pristine after checkout:\n{status}")

    info["head"] = head
    info["pristine"] = True
    return source, info


def apply_patch(source: Path, patch_dir: Path) -> dict:
    patch_file = patch_dir / "go2rtc_camdeck.patch"
    check = git(source, "apply", "--check", "--whitespace=nowarn", str(patch_file),
                  check=False)
    if check.returncode != 0:
        raise SystemExit(
            "git apply --check failed:\nstdout: %s\nstderr: %s"
            % (check.stdout, check.stderr)
        )
    applied = git(source, "apply", "--whitespace=nowarn", str(patch_file), check=False)
    if applied.returncode != 0:
        raise SystemExit(
            "git apply failed:\nstdout: %s\nstderr: %s" % (applied.stdout, applied.stderr)
        )

    new_files_root = patch_dir / "new_files"
    copied = []
    for src in sorted(new_files_root.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(new_files_root)
        dst = source / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        copied.append(rel.as_posix())

    status = (git(source, "status", "--porcelain").stdout or "").splitlines()
    changed = []
    for line in status:
        line = line.rstrip()
        if not line:
            continue
        changed.append(line)
    return {
        "apply_check": {
            "exit_code": check.returncode,
            "stdout": check.stdout,
            "stderr": check.stderr,
        },
        "apply": {
            "exit_code": applied.returncode,
            "stdout": applied.stdout,
            "stderr": applied.stderr,
        },
        "new_files_copied": copied,
        "git_status_after_patch": changed,
    }


def build(source: Path, target: str, output: Path, go: str) -> dict:
    if target not in TARGETS:
        raise SystemExit(f"unsupported target {target}; choose one of {sorted(TARGETS)}")
    goos, goarch = target.split("/", 1)
    output = output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)

    env = dict(os.environ)
    env["CGO_ENABLED"] = "0"
    env["GOTOOLCHAIN"] = "local"
    env["GOOS"] = goos
    env["GOARCH"] = goarch
    env.pop("GOFLAGS", None)  # never inherit ambient build flags
    env.pop("GOEXPERIMENT", None)

    cmd = [go, "build", *BUILD_FLAGS, "-o", str(output), "."]
    started = time.time()
    proc = subprocess.run(
        cmd, cwd=str(source), env=env, text=True, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    elapsed = round(time.time() - started, 3)
    if proc.stdout:
        print(proc.stdout, end="", flush=True)
    if proc.stderr:
        print(proc.stderr, end="", file=sys.stderr, flush=True)
    if proc.returncode != 0:
        raise SystemExit(f"go build failed ({proc.returncode}): {' '.join(cmd)}")
    if not output.is_file():
        raise SystemExit(f"go build produced no file: {output}")

    env_proc = subprocess.run(
        [go, "env", "GOOS", "GOARCH", "CGO_ENABLED", "GOTOOLCHAIN", "GOMODCACHE",
         "GOCACHE"],
        cwd=str(source), env=env, text=True, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    go_env = dict(zip(
        ["GOOS", "GOARCH", "CGO_ENABLED", "GOTOOLCHAIN", "GOMODCACHE", "GOCACHE"],
        (env_proc.stdout or "").splitlines(),
    ))
    return {
        "target": target,
        "command": cmd,
        "env": {"CGO_ENABLED": "0", "GOTOOLCHAIN": "local", "GOOS": goos,
                "GOARCH": goarch, "GOPROXY": os.environ.get("GOPROXY", "")},
        "go_env": go_env,
        "exit_code": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
        "elapsed_seconds": elapsed,
        "output_path": str(output),
        "size_bytes": output.stat().st_size,
        "sha256": sha256_file(output),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--target", default="windows/amd64",
                        help="GOOS/GOARCH, e.g. windows/amd64 (default), darwin/arm64, "
                             "linux/amd64")
    parser.add_argument("--clone", type=Path, default=None,
                        help="existing go2rtc clone that contains the pinned base commit")
    parser.add_argument("--remote", default=DEFAULT_REMOTE,
                        help=f"remote to clone when --clone is not given "
                             f"(default {DEFAULT_REMOTE})")
    parser.add_argument("--work", type=Path, required=True,
                        help="scratch directory for the pristine source tree")
    parser.add_argument("--output", type=Path, required=True,
                        help="engine binary output path")
    parser.add_argument("--patch-dir", type=Path, default=REPO_ROOT / "engine_patch",
                        help="directory with BASE_COMMIT/go2rtc_camdeck.patch/new_files")
    parser.add_argument("--tools-lock", type=Path, default=REPO_ROOT / "tools.lock.toml",
                        help="tools.lock.toml used to cross-check the pins")
    parser.add_argument("--go", default=os.environ.get("GO_BIN", "go"),
                        help="go executable (default: go from PATH, or $GO_BIN)")
    parser.add_argument("--provenance", type=Path, default=None,
                        help="write the JSON provenance record to this path too")
    parser.add_argument("--fresh", action="store_true", default=True,
                        help="remove the scratch directory first (default: true)")
    parser.add_argument("--no-fresh", dest="fresh", action="store_false",
                        help="keep an existing scratch directory")
    args = parser.parse_args(argv)

    started = time.time()
    try:
        pins = verify_pins(args.patch_dir.resolve(), args.tools_lock.resolve())
    except PinError as exc:
        print(f"PIN MISMATCH: {exc}", file=sys.stderr)
        return 2

    go = args.go
    version = go_version(go)
    if f"go{PINNED_GO_VERSION} " not in version and version != f"go{PINNED_GO_VERSION}":
        print(
            f"PIN MISMATCH: go toolchain is {version!r}, expected go{PINNED_GO_VERSION}. "
            "Refusing to build.",
            file=sys.stderr,
        )
        return 2

    source, source_info = prepare_source(args.clone, args.remote, args.work, args.fresh)
    patch_info = apply_patch(source, args.patch_dir.resolve())
    build_info = build(source, args.target, args.output, go)

    provenance = {
        "schema": "camdeck.engine.build/v1",
        "recorded_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "python": platform.python_version(),
        },
        "engine": {
            "repository": ENGINE_REPOSITORY,
            "base_commit": pins["base_commit"],
            "base_tag": "v1.10.0",
            "patch_sha256": pins["patch_sha256"],
            "patch_base_commit_file_sha256": pins["base_commit_file_sha256"],
            "patch_assets_sha256": pins["new_files_sha256"],
        },
        "pin_verification": {
            "ok": True,
            "expected_base_commit": PINNED_BASE_COMMIT,
            "expected_patch_sha256": PINNED_PATCH_SHA256,
            "expected_base_commit_file_sha256": PINNED_BASE_COMMIT_FILE_SHA256,
            "tools_lock_checked": pins["tools_lock_checked"],
        },
        "source": source_info,
        "patch": patch_info,
        "toolchain": {
            "go_version": version,
            "pinned_go_version": PINNED_GO_VERSION,
        },
        "build": build_info,
        "wall_clock_seconds": round(time.time() - started, 3),
        "result": "ok",
    }

    text = json.dumps(provenance, indent=2)
    print(text)
    if args.provenance is not None:
        args.provenance.parent.mkdir(parents=True, exist_ok=True)
        args.provenance.write_text(text + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
