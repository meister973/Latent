"""Draws the signs of a Mac's keys, which no other font in Latent has, into data/fonts/keys.ttf.

Usage: python tools/make-keys.py   (needs fonttools)
"""
from math import atan2, cos, hypot, pi, sin
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

LINE = 58  # as thick as the letters of Hanken Grotesk
MIDDLE = 350  # of its capitals, whose height is 700


def arc(x, y, radius, start, end):
    steps = 32
    angles = [(start + (end - start) * i / steps) * pi / 180 for i in range(steps + 1)]
    return [(x + radius * cos(a), y + radius * sin(a)) for a in angles]


def command():
    half, loop = 105, 92
    end = half + loop
    lines = []
    for side in (-1, 1):
        lines.append([(side * half, -end), (side * half, end)])
        lines.append([(-end, side * half), (end, side * half)])
    lines.append(arc(end, end, loop, -90, 180))
    lines.append(arc(-end, end, loop, 0, 270))
    lines.append(arc(-end, -end, loop, 90, 360))
    lines.append(arc(end, -end, loop, 180, 450))
    return lines


SIGNS = {
    "⌘": (740, command()),
    "⇧": (740, [[(0, 300), (290, 0), (135, 0), (135, -290), (-135, -290), (-135, 0), (-290, 0), (0, 300)]]),
    "⌥": (740, [[(-290, 230), (-120, 230), (120, -230), (290, -230)], [(90, 230), (290, 230)]]),
    "⌃": (620, [[(-210, 40), (0, 260), (210, 40)]]),
}


def draw(pen, lines, shift):
    """Boxes along the lines, and a round dot wherever they start, turn or end."""

    def shape(points):
        # What is drawn in one direction adds up where it overlaps.
        area = sum(a[0] * b[1] - b[0] * a[1] for a, b in zip(points, points[1:] + points[:1]))
        points = [(round(x + shift), round(y + MIDDLE)) for x, y in (points if area < 0 else points[::-1])]
        pen.moveTo(points[0])
        for point in points[1:]:
            pen.lineTo(point)
        pen.closePath()

    half = LINE / 2
    for line in lines:
        for (x1, y1), (x2, y2) in zip(line, line[1:]):
            length = hypot(x2 - x1, y2 - y1)
            dx, dy = (y2 - y1) / length * half, (x1 - x2) / length * half
            shape([(x1 + dx, y1 + dy), (x2 + dx, y2 + dy), (x2 - dx, y2 - dy), (x1 - dx, y1 - dy)])
        for i, (x, y) in enumerate(line):
            if 0 < i < len(line) - 1:
                before, after = line[i - 1], line[i + 1]
                turn = atan2(y - before[1], x - before[0]) - atan2(after[1] - y, after[0] - x)
                if abs(sin(turn)) < 0.3:
                    continue
            shape(arc(x, y, half, 0, 345)[::2])


names = [".notdef"] + [f"uni{ord(sign):04X}" for sign in SIGNS]
glyphs, widths = {".notdef": TTGlyphPen(None).glyph()}, {".notdef": (500, 0)}
for sign, (width, lines) in SIGNS.items():
    pen = TTGlyphPen(None)
    draw(pen, lines, width / 2)
    glyph = pen.glyph()
    name = f"uni{ord(sign):04X}"
    glyphs[name], widths[name] = glyph, (width, 0)
font = FontBuilder(1000, isTTF=True)
font.setupGlyphOrder(names)
font.setupCharacterMap({ord(sign): f"uni{ord(sign):04X}" for sign in SIGNS})
font.setupGlyf(glyphs)
font.setupHorizontalMetrics({name: (width, glyphs[name].xMin if name != ".notdef" else 0) for name, (width, _) in widths.items()})
font.setupHorizontalHeader(ascent=1000, descent=-303)
font.setupNameTable({"familyName": "Latent Keys", "styleName": "Regular"})
font.setupOS2(sTypoAscender=1000, sTypoDescender=-303, usWinAscent=1000, usWinDescent=303)
font.setupPost()
to = Path(__file__).parent.parent / "data/fonts/keys.ttf"
font.save(to)
print(f"{to.stat().st_size} bytes")
