"""Takes the letters that Hanken Grotesk doesn't have out of Noto Sans, into data/fonts/NotoSans.ttf.

Usage: python tools/make-letters.py   (needs fonttools; made with 4.66.0)
Downloads the font and checks it. Its license is in data/fonts/NotoSans-OFL.txt, see data/README.md.
"""
import hashlib
import io
from pathlib import Path
from urllib.request import urlopen

from fontTools import subset
from fontTools.ttLib import TTFont

# Noto Sans 2.015. "Unhinted" is enough, because egui fits letters to the pixels itself.
COMMIT = "e0ddd89f2ace818daaa29029b6f19374b8ce4d77"
URL = f"https://raw.githubusercontent.com/notofonts/notofonts.github.io/{COMMIT}/fonts/NotoSans/unhinted/slim-variable-ttf/NotoSans%5Bwght%5D.ttf"
SHA256 = "fb53504de62e767a54695416123d68d67f71c9b69722175184ad56e7dd13547b"
BLOCKS = [
    (0x00A0, 0x036F),  # Latin with Extended-A and B, IPA, signs that change letters, accents
    (0x0370, 0x03FF),  # Greek
    (0x0400, 0x052F),  # Cyrillic with its supplement
    (0x1C80, 0x1C8F),  # Cyrillic Extended-C
    (0x1E00, 0x1EFF),  # Latin Extended Additional
    (0x1F00, 0x1FFF),  # Greek with ancient accents
    (0x2070, 0x209F),  # small digits, above and below
    (0x2C60, 0x2C7F),  # Latin Extended-C
    (0xA720, 0xA7FF),  # Latin Extended-D
    (0xFB00, 0xFB06),  # ligatures
]
SIGNS = {0x2113, 0x2116, 0x212E}  # ℓ № ℮
# A Greek or Cyrillic letter takes its accents from its own font, so these stay although Hanken Grotesk has some.
ACCENTS = set(range(0x0300, 0x0370))

fonts = Path(__file__).parent.parent / "data/fonts"
with urlopen(URL, timeout=60) as answer:
    file = answer.read()
if hashlib.sha256(file).hexdigest() != SHA256:
    raise SystemExit("The font isn't the one that is expected")
has = set(TTFont(fonts / "HankenGrotesk.ttf").getBestCmap())
letters = {letter for first, last in BLOCKS for letter in range(first, last + 1)} - has | SIGNS | ACCENTS

font = TTFont(io.BytesIO(file), recalcTimestamp=False)
options = subset.Options()
options.layout_features = ["kern", "mark", "mkmk", "ccmp"]
options.name_IDs = [0, 1, 2, 3, 4, 5, 6, 7, 13, 14]  # with the copyright and the license
options.notdef_outline = True
subsetter = subset.Subsetter(options)
subsetter.populate(unicodes=letters)
subsetter.subset(font)
to = fonts / "NotoSans.ttf"
font.save(to)
print(f"{len(font.getBestCmap())} letters, {to.stat().st_size} bytes")
