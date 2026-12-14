"""Generates the app icon (run by hand; the outputs are committed).

    python3 scripts/make_icon.py <path to egui-phosphor/res>

Writes app/assets/icon/: icon.png (1024), TableX.icns (macOS) and
TableX.ico (Windows). Needs Pillow and, for the .icns, macOS `iconutil`.
"""

import os
import subprocess
import sys
import tempfile

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

RES = sys.argv[1]
OUT = os.path.join(os.path.dirname(__file__), "..", "app", "assets", "icon")
S = 1024
MONITOR = ""
CURSOR = ""


def gradient(size, top, bottom):
    """Diagonal gradient from top-left to bottom-right."""
    g = Image.new("RGBA", (size, size))
    px = g.load()
    for y in range(size):
        for x in range(size):
            t = (x + y) / (2 * (size - 1))
            px[x, y] = tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,)
    return g


def icon():
    # macOS grid: 824 px rounded square centred in 1024, radius ~185.
    inset, radius = 100, 185
    body = gradient(S, (0x8B, 0x5C, 0xFF), (0x2A, 0x14, 0x7A))
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle((inset, inset, S - inset, S - inset), radius, fill=255)

    # Soft glow at the top-left, like the app's art panels.
    glow = Image.new("L", (S, S), 0)
    ImageDraw.Draw(glow).ellipse((60, 40, 700, 520), fill=90)
    glow = glow.filter(ImageFilter.GaussianBlur(120))
    white = Image.new("RGBA", (S, S), (255, 255, 255, 255))
    body = Image.composite(white, body, glow)

    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    img.paste(body, (0, 0), mask)

    # Thin light border.
    ring = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(ring).rounded_rectangle(
        (inset, inset, S - inset - 1, S - inset - 1), radius, outline=(255, 255, 255, 60), width=4
    )
    img = Image.alpha_composite(img, ring)

    d = ImageDraw.Draw(img)
    regular = ImageFont.truetype(os.path.join(RES, "Phosphor-Bold.ttf"), 560)
    fill = ImageFont.truetype(os.path.join(RES, "Phosphor-Fill.ttf"), 200)
    d.text((S / 2, S / 2 - 10), MONITOR, font=regular, fill=(255, 255, 255, 255), anchor="mm")
    # Cursor badge at the bottom-right of the screen.
    cx, cy, r = 680, 640, 140
    d.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(0x2A, 0x14, 0x7A, 255))
    d.ellipse((cx - r, cy - r, cx + r, cy + r), outline=(255, 255, 255, 70), width=4)
    d.text((cx + 4, cy + 4), CURSOR, font=fill, fill=(0xD9, 0xCC, 0xFF, 255), anchor="mm")
    return img


def main():
    os.makedirs(OUT, exist_ok=True)
    img = icon()
    img.save(os.path.join(OUT, "icon.png"))

    # Windows: multi-size .ico (the tight crop reads better at 16-32 px).
    tight = img.crop((100, 100, S - 100, S - 100))
    tight.save(
        os.path.join(OUT, "TableX.ico"),
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )

    # macOS: .iconset → .icns.
    with tempfile.TemporaryDirectory() as tmp:
        iconset = os.path.join(tmp, "TableX.iconset")
        os.makedirs(iconset)
        for base in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                px = base * scale
                name = f"icon_{base}x{base}{'@2x' if scale == 2 else ''}.png"
                img.resize((px, px), Image.LANCZOS).save(os.path.join(iconset, name))
        subprocess.run(
            ["iconutil", "-c", "icns", iconset, "-o", os.path.join(OUT, "TableX.icns")], check=True
        )


if __name__ == "__main__":
    main()
