"""Draws the icon of the program, the same four discs as in the window, into data/icon.png, .ico and .icns.

Four discs with a corner missing: the eye sees a frame between them that nobody drew.

Usage: python tools/make-icon.py   (needs Pillow)
"""
from pathlib import Path

from PIL import Image, ImageDraw

AMBER = (242, 166, 60)  # theme::ACCENT
TILE = (30, 30, 30)  # A neutral gray: the icon lies next to photos, too.
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
FINE = 8  # Drawn this many times larger and then made smaller, for smooth edges.


def draw(size, room, corner):
    """The icon on a dark tile with `room` pixels around it, whose corners have the radius `corner`."""
    picture = Image.new("RGBA", (size * FINE, size * FINE))
    pen = ImageDraw.Draw(picture)
    tile = size - 2 * room
    pen.rounded_rectangle([room * FINE, room * FINE, (size - room) * FINE - 1, (size - room) * FINE - 1],
                          radius=corner * FINE, fill=TILE + (255,))
    # The frame is whole pixels wide and in the middle, so that its edges are sharp at the small sizes.
    half = max(2, round(tile * 104 / 448))
    radius = tile * 84 / 448
    middle = size / 2
    for x in (-1, 1):
        for y in (-1, 1):
            cx, cy = (middle + x * half) * FINE, (middle + y * half) * FINE
            pen.ellipse([cx - radius * FINE, cy - radius * FINE, cx + radius * FINE - 1, cy + radius * FINE - 1],
                        fill=AMBER + (255,))
    pen.rectangle([(middle - half) * FINE, (middle - half) * FINE, (middle + half) * FINE - 1, (middle + half) * FINE - 1],
                  fill=TILE + (255,))
    return picture.resize((size, size), Image.LANCZOS)


data = Path(__file__).parent.parent / "data"
pictures = [draw(size, max(1, round(size * 0.06)), size * 0.2) for size in SIZES]
pictures[-1].save(data / "icon.png", optimize=True)
pictures[-1].save(data / "icon.ico", sizes=[(s, s) for s in SIZES], append_images=pictures[:-1])

# Icons of Macs are all rounded squares of the same size, with some room around them.
draw(1024, 100, 185).save(data / "icon.icns")
