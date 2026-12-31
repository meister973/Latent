"""Packs the film and paper profiles of spektrafilm into data/films.json.z.

Usage: python3 tools/make-films.py

Only the measurements are taken, not the program they belong to. Change COMMIT to update them, and
data/README.md with it.
"""

import json
import math
import pathlib
import urllib.request
import zlib

COMMIT = "3bb2c2d2801ff68b92019cf1dbcbb133d60832bc"
SOURCE = "https://raw.githubusercontent.com/andreavolpato/spektrafilm/{}/src/spektrafilm/data/profiles/{}.json"

# The file, its group and name in Latent, and the paper it is printed on.
KODAK, FUJI, CINEMA = "kodak_portra_endura", "fujifilm_crystal_archive_typeii", "kodak_2383"
FILMS = [
    ("kodak_portra_160", "Negative film", "Kodak Portra 160", KODAK),
    ("kodak_portra_400", "Negative film", "Kodak Portra 400", KODAK),
    ("kodak_portra_800", "Negative film", "Kodak Portra 800", KODAK),
    ("kodak_ektar_100", "Negative film", "Kodak Ektar 100", KODAK),
    ("kodak_gold_200", "Negative film", "Kodak Gold 200", KODAK),
    ("kodak_ultramax_400", "Negative film", "Kodak UltraMax 400", KODAK),
    ("fujifilm_c200", "Negative film", "Fujifilm C200", FUJI),
    ("fujifilm_xtra_400", "Negative film", "Fujifilm Superia X-Tra 400", FUJI),
    ("fujifilm_pro_400h", "Negative film", "Fujifilm Pro 400H", FUJI),
    ("kodak_kodachrome_64", "Slide film", "Kodak Kodachrome 64", None),
    ("kodak_ektachrome_100", "Slide film", "Kodak Ektachrome E100", None),
    ("fujifilm_provia_100f", "Slide film", "Fujifilm Provia 100F", None),
    ("fujifilm_velvia_100", "Slide film", "Fujifilm Velvia 100", None),
    ("kodak_vision3_50d", "Cinema film", "Kodak Vision3 50D", CINEMA),
    ("kodak_vision3_250d", "Cinema film", "Kodak Vision3 250D", CINEMA),
    ("kodak_vision3_500t", "Cinema film", "Kodak Vision3 500T", CINEMA),
]
# How the makers' data sheets describe grain and sharpness. spektrafilm has none of this.
#
# Grain is the "diffuse rms granularity" of the red, green and blue layer: how much the density differs
# between circles of 48 micrometers, times 1000. Kodak has curves of each layer for the Vision3 films (read at
# middle gray). Of slide films and those from Fujifilm there is one number for all layers together. Of Kodak's
# other films there is only the Print Grain Index: 28 for Portra 160, 37 for 400 and 48 for 800, 44 for Gold,
# 46 for UltraMax, and Ektar has 21 less than Portra 400 in larger prints. Double the magnification is 22 more,
# so that much is taken for double the grain. Portra 400 is taken to be as fine as Vision3 250D.
#
# Blur is how far light spreads in each layer, in micrometers. From the modulation transfer at 50 lines per
# millimeter, compared to that of large things. Fujifilm and the sheet of Kodachrome have one curve for all
# layers. The sheet of Vision3 500T calls the sharpest layer the red one, but red is the lowest in all of these
# films, so that is taken for a mistake. There is no curve for Gold and UltraMax: they are taken to be like
# Portra 400 and 800.
#
# Edge is how much stronger small differences become, because developer is used up at edges: what the same
# curves have above 100% at 10 to 15 lines.
def together(rms, blue=3.0):
    """What each layer has if all together have this. The shares are those of the Vision3 films."""
    return [rms * 1.3, rms * 1.45, rms * blue]


def one_curve(blur):
    return [blur * 1.2, blur, blur * 0.95]


IMAGE = {
    "kodak_portra_160": (together(3.0, 2.6), [4.9, 3.3, 3.5], 0.12),  # E-4051
    "kodak_portra_400": (together(4.0), [4.4, 3.4, 3.5], 0.10),  # E-4050
    "kodak_portra_800": (together(5.7), [4.9, 3.6, 3.5], 0.10),  # E-4040
    "kodak_ektar_100": (together(2.1, 2.6), [5.1, 3.8, 4.0], 0.15),  # E-4046
    "kodak_gold_200": (together(5.0), [4.4, 3.4, 3.5], 0.10),  # E-7022
    "kodak_ultramax_400": (together(5.3), [4.9, 3.6, 3.5], 0.10),  # E-7023
    "fujifilm_c200": (together(4.0), one_curve(3.8), 0.05),  # AF3-0249E
    "fujifilm_xtra_400": (together(4.0), one_curve(3.6), 0.05),  # AF3-0217E
    "fujifilm_pro_400h": (together(4.0), one_curve(3.9), 0.05),  # AF3-176E
    "kodak_kodachrome_64": (together(10.0, 2.6), one_curve(5.2), 0.18),  # E-55
    "kodak_ektachrome_100": (together(8.0, 2.6), [5.4, 4.5, 3.9], 0.0),  # E-4000
    "fujifilm_provia_100f": (together(8.0, 2.6), one_curve(4.9), 0.05),  # AF3-036E
    "fujifilm_velvia_100": (together(8.0, 2.6), one_curve(4.1), 0.05),  # AF3-202E
    "kodak_vision3_50d": ([4.6, 4.9, 9.0], [4.9, 4.1, 4.3], 0.02),  # H-1-5203
    "kodak_vision3_250d": ([5.0, 6.3, 12.5], [4.8, 3.6, 3.3], 0.03),  # H-1-5207
    "kodak_vision3_500t": ([6.8, 7.5, 19.0], [4.7, 3.6, 3.4], 0.05),  # H-1-5219
}
PAPERS = [(name, "", "", None) for name in (KODAK, FUJI, CINEMA)]


def whole(values):
    """Repeats the nearest known value where nothing was measured, at both ends."""
    known = [i for i, v in enumerate(values) if v is not None and math.isfinite(v)]
    first, last = known[0], known[-1]
    assert len(known) == last - first + 1, "a gap in the middle"
    return [round(values[min(max(i, first), last)], 4) for i in range(len(values))]


def columns(rows):
    return [whole([row[c] for row in rows]) for c in range(3)]


def pack(file, group, name, paper):
    with urllib.request.urlopen(SOURCE.format(COMMIT, file), timeout=60) as answer:
        profile = json.load(answer)
    data, info = profile["data"], profile["info"]
    assert data["wavelengths"] == [380 + 5 * i for i in range(81)]
    exposure = data["log_exposure"]
    assert len(exposure) == 256 and exposure[0] == -3 and exposure[-1] == 4
    packed = {
        "key": file,
        "group": group,
        "name": name,
        "paper": paper,
        "reversal": info["type"] == "positive",
        "tungsten": info["reference_illuminant"] == "T",
        "sensitivity": columns(data["log_sensitivity"]),
        "dyes": columns(data["channel_density"]),
        "base": whole(data["base_density"]),
        "curves": columns(data["density_curves"]),
    }
    if file in IMAGE:
        grain, blur, edge = IMAGE[file]
        # How large the smallest clumps of dye are, in micrometers. This isn't published. Faster films have
        # larger ones, and slides have about 2.5 times the contrast, which makes the number larger, not them.
        clump = grain[1] * (0.3 if packed["reversal"] else 0.75)
        packed["image"] = {
            "clump": round(min(max(clump, 3.0), 7.0), 1),
            "grain": [round(v, 1) for v in grain],
            "blur": [round(v, 1) for v in blur],
            "edge": edge,
            "blocks_glow": info["antihalation"] == "strong",
        }
    return packed


packed = {
    "films": [pack(*film) for film in FILMS],
    "papers": [pack(*paper) for paper in PAPERS],
}
text = json.dumps(packed, separators=(",", ":"), allow_nan=False).encode()
path = pathlib.Path(__file__).parent.parent / "data" / "films.json.z"
path.write_bytes(zlib.compress(text, 9))
print(f"{path}: {len(FILMS)} films, {path.stat().st_size / 1024:.0f} KB")
