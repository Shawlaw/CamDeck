#!/usr/bin/env python3
"""Generate crisp multi-resolution Windows .ico and PNG app icon for ImiCamera Viewer."""

from pathlib import Path
from PIL import Image, ImageDraw


def draw_icon(size: int = 512) -> Image.Image:
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)

    # Rounded dark navy-indigo background square
    pad = int(size * 0.06)
    radius = int(size * 0.22)
    d.rounded_rectangle(
        [pad, pad, size - pad, size - pad],
        radius=radius,
        fill=(15, 23, 42, 255),
        outline=(59, 130, 246, 220),
        width=max(2, int(size * 0.025)),
    )

    # Subtle inner glow ring
    inner_pad = int(size * 0.11)
    d.rounded_rectangle(
        [inner_pad, inner_pad, size - inner_pad, size - inner_pad],
        radius=int(radius * 0.8),
        fill=(21, 32, 56, 255),
    )

    cx, cy = size // 2, int(size * 0.48)

    # Outer lens housing ring
    r_outer = int(size * 0.28)
    d.ellipse(
        [cx - r_outer, cy - r_outer, cx + r_outer, cy + r_outer],
        fill=(30, 41, 59, 255),
        outline=(96, 165, 250, 255),
        width=max(2, int(size * 0.032)),
    )

    # Mid cyan-blue optics ring
    r_mid = int(size * 0.19)
    d.ellipse(
        [cx - r_mid, cy - r_mid, cx + r_mid, cy + r_mid],
        fill=(12, 74, 110, 255),
        outline=(56, 189, 248, 255),
        width=max(2, int(size * 0.02)),
    )

    # Inner dark pupil
    r_core = int(size * 0.105)
    d.ellipse(
        [cx - r_core, cy - r_core, cx + r_core, cy + r_core],
        fill=(7, 13, 25, 255),
    )

    # Specular lens highlight
    hx = cx - int(size * 0.065)
    hy = cy - int(size * 0.065)
    hr = int(size * 0.042)
    d.ellipse([hx - hr, hy - hr, hx + hr, hy + hr], fill=(224, 242, 254, 235))

    hx2 = cx + int(size * 0.055)
    hy2 = cy + int(size * 0.055)
    hr2 = int(size * 0.022)
    d.ellipse([hx2 - hr2, hy2 - hr2, hx2 + hr2, hy2 + hr2], fill=(56, 189, 248, 190))

    # Live status green LED dot (top-right inside badge)
    lx = int(size * 0.77)
    ly = int(size * 0.23)
    lr = int(size * 0.048)
    d.ellipse([lx - lr - 4, ly - lr - 4, lx + lr + 4, ly + lr + 4], fill=(34, 197, 94, 80))
    d.ellipse([lx - lr, ly - lr, lx + lr, ly + lr], fill=(34, 197, 94, 255))

    # Base stand bar below lens
    stand_w = int(size * 0.34)
    stand_h = int(size * 0.055)
    sy = int(size * 0.80)
    d.rounded_rectangle(
        [cx - stand_w // 2, sy, cx + stand_w // 2, sy + stand_h],
        radius=stand_h // 2,
        fill=(59, 130, 246, 230),
    )

    return img


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    assets = root / "assets"
    assets.mkdir(parents=True, exist_ok=True)

    master = draw_icon(512)
    png_path = assets / "app_icon.png"
    master.save(png_path, format="PNG")

    ico_path = assets / "app.ico"
    sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    master.save(ico_path, format="ICO", sizes=sizes)
    print(f"Generated {ico_path} ({ico_path.stat().st_size} bytes) and {png_path}")


if __name__ == "__main__":
    main()
