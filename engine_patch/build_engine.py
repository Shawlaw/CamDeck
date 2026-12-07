#!/usr/bin/env python3
"""Reproducibly build CamDeck's customized go2rtc engine from pinned upstream base + engine_patch/.

Usage:
  python3 engine_patch/build_engine.py --target mac      # builds bin/go2rtc
  python3 engine_patch/build_engine.py --target win      # builds bin/go2rtc_sd4.exe (Win64)
  python3 engine_patch/build_engine.py --target win32    # builds bin/go2rtc_win32.exe (Win32 x86)
  python3 engine_patch/build_engine.py --target all      # builds mac + win + win32 + runs race tests
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PATCH_DIR = ROOT / "engine_patch"
SRC_DIR = ROOT / "build" / "go2rtc_src"
BIN_DIR = ROOT / "bin"
UPSTREAM_REPO = "https://github.com/AlexxIT/go2rtc.git"


def run(cmd: list[str], cwd: Path | None = None, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=str(cwd) if cwd else None, env=env, check=True)


def prepare_source(fresh: bool = False) -> None:
    base_commit = (PATCH_DIR / "BASE_COMMIT").read_text(encoding="utf-8").strip()
    if fresh and SRC_DIR.exists():
        shutil.rmtree(SRC_DIR)
    if not SRC_DIR.exists():
        SRC_DIR.parent.mkdir(parents=True, exist_ok=True)
        run(["git", "clone", UPSTREAM_REPO, str(SRC_DIR)])
    run(["git", "checkout", "-f", base_commit], cwd=SRC_DIR)
    run(["git", "clean", "-fd"], cwd=SRC_DIR)
    patch_file = PATCH_DIR / "go2rtc_camdeck.patch"
    if patch_file.stat().st_size > 0:
        run(["git", "apply", "--whitespace=nowarn", str(patch_file)], cwd=SRC_DIR)
    new_files_root = PATCH_DIR / "new_files"
    for src in new_files_root.rglob("*"):
        if src.is_file():
            rel = src.relative_to(new_files_root)
            dst = SRC_DIR / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--target", choices=("mac", "win", "win32", "linux-amd64", "linux-arm64", "all"), default="all")
    ap.add_argument("--skip-prepare", action="store_true", help="Build from existing build/go2rtc_src")
    ap.add_argument("--fresh", action="store_true", help="Re-clone upstream base before patching")
    ap.add_argument("--skip-tests", action="store_true")
    args = ap.parse_args()

    if not args.skip_prepare:
        prepare_source(fresh=args.fresh)

    if not args.skip_tests:
        run(
            [
                "go", "test", "-race", "-count=1",
                "./internal/api/...",
                "./internal/xiaomi/...",
                "./pkg/xiaomi/miss/...",
                "./internal/streams/...",
            ],
            cwd=SRC_DIR,
        )

    BIN_DIR.mkdir(parents=True, exist_ok=True)
    base_env = dict(os.environ, CGO_ENABLED="0", GOTOOLCHAIN="local")
    if args.target in ("mac", "all"):
        env = dict(base_env, GOOS="darwin", GOARCH="arm64")
        run(["go", "build", "-trimpath", "-ldflags=-s -w", "-o", str(BIN_DIR / "go2rtc"), "."], cwd=SRC_DIR, env=env)
    if args.target in ("win", "all"):
        env = dict(base_env, GOOS="windows", GOARCH="amd64")
        run(["go", "build", "-trimpath", "-ldflags=-s -w", "-o", str(BIN_DIR / "go2rtc_sd4.exe"), "."], cwd=SRC_DIR, env=env)
    if args.target in ("win32", "all"):
        env = dict(base_env, GOOS="windows", GOARCH="386")
        run(["go", "build", "-trimpath", "-ldflags=-s -w", "-o", str(BIN_DIR / "go2rtc_win32.exe"), "."], cwd=SRC_DIR, env=env)
    if args.target == "linux-amd64":
        env = dict(base_env, GOOS="linux", GOARCH="amd64")
        run(["go", "build", "-trimpath", "-ldflags=-s -w", "-o", str(BIN_DIR / "go2rtc_linux_amd64"), "."], cwd=SRC_DIR, env=env)
    if args.target == "linux-arm64":
        env = dict(base_env, GOOS="linux", GOARCH="arm64")
        run(["go", "build", "-trimpath", "-ldflags=-s -w", "-o", str(BIN_DIR / "go2rtc_linux_arm64"), "."], cwd=SRC_DIR, env=env)
    print("Done.")


if __name__ == "__main__":
    main()
