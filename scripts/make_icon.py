"""Draw assets/rustboard.ico: four sticky notes tiled on the dark board.

Run with: python3 scripts/make_icon.py  (needs Pillow). The colours match
src/theme.rs (canvas background, sticky palette, important red).
"""
from pathlib import Path

from PIL import Image, ImageDraw

S = 1024  # drawn large, then downscaled for each icon size
BG = (0x19, 0x1C, 0x22)
EDGE = (0x31, 0x36, 0x41)
STICKIES = [(0xF0, 0xD4, 0x86), (0xE8, 0xA7, 0xB2), (0x93, 0xC6, 0xE8), (0xA8, 0xD8, 0xAD)]
INK = (0x25, 0x22, 0x1D)
RED = (0xEF, 0x4B, 0x4B)


def draw() -> Image.Image:
    image = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(image)
    d.rounded_rectangle([16, 16, S - 16, S - 16], radius=200, fill=BG, outline=EDGE, width=24)
    pad, gap = 170, 56
    tile = (S - 2 * pad - gap) // 2
    for index, colour in enumerate(STICKIES):
        x = pad + (index % 2) * (tile + gap)
        y = pad + (index // 2) * (tile + gap)
        d.rounded_rectangle([x, y, x + tile, y + tile], radius=48, fill=colour)
        if index == 1:  # an important note: red "!"
            cx = x + tile // 2
            d.rounded_rectangle([cx - 30, y + 70, cx + 30, y + tile - 150], radius=30, fill=RED)
            d.ellipse([cx - 34, y + tile - 120, cx + 34, y + tile - 52], fill=RED)
        else:  # two lines of "text"
            d.rounded_rectangle([x + 60, y + 110, x + tile - 60, y + 150], radius=20, fill=INK)
            d.rounded_rectangle([x + 60, y + 200, x + tile - 130, y + 240], radius=20, fill=INK)
    return image


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    image = draw()
    sizes = [16, 24, 32, 48, 64, 128, 256]
    image.save(root / "assets" / "rustboard.ico", sizes=[(s, s) for s in sizes])
    image.resize((256, 256), Image.LANCZOS).save(root / "assets" / "rustboard.png")


if __name__ == "__main__":
    main()
