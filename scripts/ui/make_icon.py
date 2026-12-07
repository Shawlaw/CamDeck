#!/usr/bin/env python3
"""Generate the CamDeck Fork desktop window/installer icon without third-party packages.

The icon is a generated asset, not a committed binary: this script is the source of
truth and runs before `cargo build` / `tauri build`. Generated icons are gitignored
(see `.gitignore`: `apps/desktop/src-tauri/icons/icon.ico`).

Usage:
  python scripts/ui/make_icon.py            # writes apps/desktop/src-tauri/icons/icon.ico
  python scripts/ui/make_icon.py <outdir>   # writes <outdir>/icon.ico

Design: a dark rounded tile with a teal camera aperture (four blades) and a small
status dot. No text, no external assets.
"""

from __future__ import annotations

import struct
import sys
from pathlib import Path

SIZE = 256
BACKGROUND = (0x0B, 0x0F, 0x14, 0xFF)  # BMP stores BGRA
TILE = (0x14, 0x1B, 0x24, 0xFF)
ACCENT = (0x35, 0xC9, 0xE8, 0xFF)  # teal
ACCENT_DIM = (0x1F, 0x6E, 0x82, 0xFF)
DOT = (0x4A, 0xD9, 0x7A, 0xFF)


def pixel(x: int, y: int) -> tuple[int, int, int, int]:
    inset = 18
    radius = 44
    if x < inset or y < inset or x >= SIZE - inset or y >= SIZE - inset:
        return (0, 0, 0, 0)
    # Rounded corners.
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

    cx, cy = 128, 128
    dx, dy = x - cx, y - cy
    distance = (dx * dx + dy * dy) ** 0.5
    # Outer lens ring.
    if 58 <= distance <= 72:
        return ACCENT
    # Four aperture blades inside the ring, leaving a hexagonal hole in the middle.
    if 20 <= distance <= 54:
        if (abs(dy) <= 10 and abs(dx) <= 54) or (abs(dx) <= 10 and abs(dy) <= 54):
            return ACCENT_DIM
        # Rotated 45-degree bands.
        diag = (dx + dy) * 0.7071
        diag2 = (dx - dy) * 0.7071
        if abs(diag) <= 7 and abs(diag2) <= 7:
            return ACCENT_DIM
        return (0x0F, 0x25, 0x2E, 0xFF)
    # Status dot bottom-right of the tile.
    if (x - 198) ** 2 + (y - 198) ** 2 <= 13**2:
        return DOT
    # Tile body.
    return TILE


def build_bmp() -> bytes:
    header = struct.pack("<IiiHHIIiiII", 40, SIZE, SIZE * 2, 1, 32, 0, 0, 0, 0, 0, 0)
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
    repo_root = Path(__file__).resolve().parents[2]
    outdir = (
        Path(argv[1])
        if len(argv) > 1
        else repo_root / "apps" / "desktop" / "src-tauri" / "icons"
    )
    outdir.mkdir(parents=True, exist_ok=True)
    data = build_ico()
    (outdir / "icon.ico").write_bytes(data)
    print(f"wrote {outdir / 'icon.ico'} ({len(data)} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
