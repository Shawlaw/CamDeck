#!/usr/bin/env python3
"""Generate the C03 PoC window/installer icon without third-party packages.

The icon is a generated asset, not a committed binary: this script is the source
of truth and runs before `cargo build` / `tauri build`. It emits a 256x256 32bpp
Windows .ico (BMP payload) with a dark rounded tile and a light play triangle.

Usage:
  python scripts/poc/make_icon.py poc/tauri-player/src-tauri/icons
"""

from __future__ import annotations

import struct
import sys
from pathlib import Path

SIZE = 256
BG = (0x10, 0x14, 0x18, 0xFF)  # ABGR order in BMP: B,G,R,A
ACCENT = (0xEA, 0xC6, 0x8F, 0xFF)
DIAL = (0x36, 0x34, 0x2B, 0xFF)


def pixel(x: int, y: int) -> tuple[int, int, int, int]:
    # Rounded square tile.
    inset = 18
    radius = 44
    if x < inset or y < inset or x >= SIZE - inset or y >= SIZE - inset:
        return (0, 0, 0, 0)
    # Corner rounding.
    for cx, cy in (
        (inset + radius, inset + radius),
        (SIZE - inset - radius, inset + radius),
        (inset + radius, SIZE - inset - radius),
        (SIZE - inset - radius, SIZE - inset - radius),
    ):
        inside_x = (x < cx) if cx < SIZE // 2 else (x > cx)
        inside_y = (y < cy) if cy < SIZE // 2 else (y > cy)
        if inside_x and inside_y:
            if (x - cx) ** 2 + (y - cy) ** 2 > radius**2:
                return (0, 0, 0, 0)
    # Play triangle (right-pointing), centred.
    cx, cy = 108, 128
    half = 66
    if cx <= x <= cx + half:
        t = (x - cx) / half
        extent = int((1.0 - t) * half)
        if abs(y - cy) <= extent:
            return ACCENT
    # Small "camera" dot top-left of the tile.
    if (x - 70) ** 2 + (y - 70) ** 2 <= 12**2:
        return DIAL
    return BG


def build_bmp() -> bytes:
    # BITMAPINFOHEADER with height doubled (XOR + AND mask).
    header = struct.pack(
        "<IiiHHIIiiII",
        40, SIZE, SIZE * 2, 1, 32, 0, 0, 0, 0, 0, 0,
    )
    rows = []
    for y in range(SIZE - 1, -1, -1):
        row = bytearray()
        for x in range(SIZE):
            r, g, b, a = pixel(x, y)
            row += bytes((b, g, r, a))
        rows.append(bytes(row))
    xor = b"".join(rows)
    mask_row = ((SIZE + 31) // 32) * 4
    and_mask = b"\x00" * (mask_row * SIZE)
    return header + xor + and_mask


def build_ico() -> bytes:
    image = build_bmp()
    icondir = struct.pack("<HHH", 0, 1, 1)
    entry = struct.pack("<BBBBHHII", 0, 0, 0, 0, 1, 32, len(image), 22)
    return icondir + entry + image


def main(argv: list[str]) -> int:
    outdir = Path(argv[1]) if len(argv) > 1 else Path("poc/tauri-player/src-tauri/icons")
    outdir.mkdir(parents=True, exist_ok=True)
    data = build_ico()
    (outdir / "icon.ico").write_bytes(data)
    print(f"wrote {outdir / 'icon.ico'} ({len(data)} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
