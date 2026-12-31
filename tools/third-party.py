"""Writes the licenses of everything that is in the program into one file, to ship next to it.

Usage: python tools/third-party.py OUT [TARGET]   (needs cargo, and the sources of the crates it has fetched)
"""
import json
import subprocess
import sys
from pathlib import Path

TARGET = sys.argv[2] if len(sys.argv) > 2 else "x86_64-pc-windows-msvc"
ROOT = Path(__file__).parent.parent
FONTS = ("Hack-Regular.txt", "emoji-icon-font-mit-license.txt")
NAMES = ("license", "licence", "copying", "notice", "copyright", "unlicense")


def cargo(*args):
    done = subprocess.run(["cargo", *args], cwd=ROOT, capture_output=True, encoding="utf8", check=True)
    return done.stdout


def texts(folder):
    files = [f for f in folder.iterdir() if f.is_file() and f.name.lower().startswith(NAMES)]
    more = [folder / "LICENSES", folder / "licenses", folder / "LICENSE"]
    # The fonts of egui that theme.rs uses. Ubuntu-Light and Noto Emoji aren't in the program.
    files += [f for f in (folder / "fonts").glob("*.txt") if f.name in FONTS]
    files += [f for sub in more if sub.is_dir() for f in sub.iterdir() if f.is_file()]
    return [f.read_text(encoding="utf8", errors="replace").strip() for f in sorted(set(files))]


# Only what ends up in the program: neither build tools nor what is for tests.
tree = cargo("tree", "--edges", "normal", "--prefix", "none", "--format", "{p}", "--target", TARGET)
used = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
packages = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", TARGET))["packages"]
packages = [p for p in packages if (p["name"], "v" + p["version"]) in used and p["name"] != "latent"]
packages.sort(key=lambda p: (p["name"], p["version"]))

out = [
    "Latent is free software under the GNU General Public License, version 3: see LICENSE.",
    "Its source is at https://github.com/meister973/Latent.",
    "",
    "It contains the work of many others, under their own licenses. Thank you!",
    "",
    "Lens data: the lensfun project, https://github.com/lensfun/lensfun, by its contributors.",
    "The original: Creative Commons Attribution-ShareAlike 3.0, https://creativecommons.org/licenses/by-sa/3.0/.",
    "Changed for Latent: joined into one file and compressed; comments, spaces and names in other languages",
    "removed. The changed copy: Creative Commons Attribution-ShareAlike 4.0,",
    "https://creativecommons.org/licenses/by-sa/4.0/.",
    "",
    "Film data: derived from spektrafilm by Andrea Volpato, https://github.com/andreavolpato/spektrafilm.",
    "Creative Commons Attribution-ShareAlike 4.0, https://creativecommons.org/licenses/by-sa/4.0/.",
    "Modified for Latent: 19 of the profiles joined into one file, rounded to four digits and compressed, gaps",
    "at the ends filled with the nearest value, numbers for grain and sharpness from data sheets added. The",
    "names of films and papers belong to their makers, who have nothing to do with Latent.",
    "",
    "Fonts: Hanken Grotesk, and letters from Noto Sans, https://github.com/notofonts/latin-greek-cyrillic, of which",
    "the others are left out. Both under the SIL Open Font License 1.1. The texts are at the end.",
    "Hack, MIT and Bitstream Vera licenses, and five symbols from emoji-icon-font, MIT license. Both come",
    "with epaint_default_fonts, whose texts are below. Its other fonts aren't in the program.",
    "",
    "Raw decoding: rawler, https://github.com/dnglab/dnglab, unchanged. GNU LGPL 2.1, whose text is",
    "below. To use another version of it, build Latent again with that, from its source.",
    "",
    "Raw decoding of Nikon's High Efficiency files: nikon-he, made for Latent from src/decoders/nikonhe.cpp of",
    "LibRaw, https://github.com/LibRaw/LibRaw. Copyright 2024 Alexey Danilchenko, 2024-2026 Alex Tutubalin,",
    "LibRaw LLC. Changed: written again in Rust, and works on one slice after the other. GNU LGPL 2.1 or CDDL 1.0,",
    "whose texts are below. For its source and to use another version of it, the same goes as for rawler.",
    "",
    "Reading Sigma's X3F files: a port of parts of x3f_tools, https://github.com/Kalpanika/x3f, by Roland",
    "Karlsson, Erik Karlsson and Mark Roden, to Rust. Under a BSD license, whose text is at the end.",
    "",
    "Libraries, all of them in Rust:",
    "",
]
by_text = {}
without = []
for package in packages:
    name = f"{package['name']} {package['version']}"
    license = package["license"] or "see its text below"
    if package["name"] == "epaint_default_fonts":
        license = "(MIT OR Apache-2.0), and for the fonts MIT AND Bitstream-Vera"
    out.append(f"  {name}: {license}  {package['repository'] or ''}".rstrip())
    found = texts(Path(package["manifest_path"]).parent)
    for project in ("objc2", "dispatch"):
        if not found and (package["repository"] or "").endswith(project) and "MIT" in license:
            # Only their repositories have the text.
            found = [(ROOT / f"data/licenses/{project}-MIT.txt").read_text(encoding="utf8").strip()]
    known = ("Apache", "Permission", "Redistribution", "GNU")
    if not any(word in text for text in found for word in known):
        without.append((name, license))
    for text in found:
        by_text.setdefault(" ".join(text.split()), (text, []))[1].append(name)
for name, license in without:
    # Some come without the text. Then it is in this file for others with the same license.
    sign, among = "Apache License Version 2.0, January 2004", ""
    if "Apache-2.0" not in license:
        sign, among = "Redistribution and use in source and binary forms", name.split("-")[0]
    same = [names for key, (_, names) in by_text.items() if sign in key and any(among in n for n in names)]
    if not same:
        sys.exit(f"{name} has no text for {license}")
    same[0].append(name)
by_text["font"] = ((ROOT / "data/fonts/OFL.txt").read_text(encoding="utf8").strip(), ["the font Hanken Grotesk"])
by_text["letters"] = ((ROOT / "data/fonts/NotoSans-OFL.txt").read_text(encoding="utf8").strip(), ["the font Noto Sans"])
by_text["x3f"] = ((ROOT / "data/licenses/x3f-BSD.txt").read_text(encoding="utf8").strip(), ["x3f_tools"])
for text, names in by_text.values():
    out += ["", "=" * 100, "For " + ", ".join(names), "", text]
Path(sys.argv[1]).write_text("\n".join(out) + "\n", encoding="utf8", newline="\r\n")
print(f"{len(packages)} libraries, {len(by_text)} texts")
