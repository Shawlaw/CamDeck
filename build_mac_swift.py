#!/usr/bin/env python3
"""Compile pure native Apple Silicon Swift 6 macOS preview app: dist/CamDeckSwift.app"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path
from PIL import Image

ROOT = Path(__file__).resolve().parent
CORE_SRC_DIR = ROOT / "Packages" / "CamDeckCore" / "Sources" / "CamDeckCore"
SRC_DIR = ROOT / "macos_native" / "Sources"
DIST = ROOT / "dist"
APP_BUNDLE = DIST / "CamDeckSwift.app"


def build_icns(src_png: Path, dst_icns: Path) -> None:
    im = Image.open(src_png).convert("RGBA")
    im.save(
        dst_icns,
        format="ICNS",
        sizes=[(16, 16), (32, 32), (64, 64), (128, 128), (256, 256), (512, 512), (1024, 1024)],
    )


def main() -> None:
    sources = sorted(str(p) for p in CORE_SRC_DIR.glob("*.swift")) + sorted(str(p) for p in SRC_DIR.glob("*.swift"))
    if not sources:
        raise RuntimeError(f"No Swift sources in {SRC_DIR}")

    if APP_BUNDLE.exists():
        shutil.rmtree(APP_BUNDLE)

    contents = APP_BUNDLE / "Contents"
    macos_dir = contents / "MacOS"
    res_dir = contents / "Resources"
    macos_dir.mkdir(parents=True, exist_ok=True)
    res_dir.mkdir(parents=True, exist_ok=True)

    # Generate CamDeck AppIcon.icns from canonical squircle-masked app_icon.png
    logo_png = ROOT / "assets" / "app_icon.png"
    if logo_png.exists():
        build_icns(logo_png, res_dir / "AppIcon.icns")

    dev_root_xml = (
        f"    <key>ImiProjectRoot</key>\n    <string>{ROOT}</string>\n"
        if os.environ.get("CAMDECK_DEV_ROOT") == "1"
        else ""
    )
    info_plist = f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>CamDeck</string>
    <key>CFBundleDisplayName</key>
    <string>CamDeck</string>
    <key>CFBundleIdentifier</key>
    <string>com.camdeck.app</string>
    <key>CFBundleVersion</key>
    <string>0.4.4</string>
    <key>CFBundleShortVersionString</key>
    <string>0.4.4</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleExecutable</key>
    <string>CamDeck</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>ITSAppUsesNonExemptEncryption</key>
    <false/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>CamDeck 需要访问本地局域网以发现并连接局域网摄像机（RTSP / ONVIF / 智能摄像机）实时视频流。</string>
{dev_root_xml}</dict>
</plist>
"""
    (contents / "Info.plist").write_text(info_plist, encoding="utf-8")

    mod_cache = ROOT / "build" / "swift_module_cache"
    mod_cache.mkdir(parents=True, exist_ok=True)

    out_bin = macos_dir / "CamDeck"
    cmd = [
        "swiftc",
        "-O",
        "-whole-module-optimization",
        "-parse-as-library",
        "-module-cache-path", str(mod_cache),
        "-target", "arm64-apple-macosx14.0",
        "-framework", "AppKit",
        "-framework", "SwiftUI",
        "-framework", "AVFoundation",
        "-framework", "AVKit",
        "-framework", "CoreMedia",
        "-framework", "VideoToolbox",
        "-framework", "QuartzCore",
        "-o", str(out_bin),
        *sources,
    ]
    print("Compiling native Swift 6 ARM64 binary (CamDeck v3.0) ...")
    subprocess.run(cmd, check=True)
    out_bin.chmod(0o755)
    subprocess.run(["codesign", "--force", "--deep", "--sign", "-", str(APP_BUNDLE)], check=True)
    print(f"Built & signed native macOS app: {APP_BUNDLE} ({out_bin.stat().st_size / 1024:.1f} KB binary)")


if __name__ == "__main__":
    main()
