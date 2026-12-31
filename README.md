<img src="data/icon.png" width="96" alt="">

# Latent

A light, fast raw photo developer for Windows and Mac, written completely in Rust. It is meant to replace Lightroom
(the cloud one, not Classic) without a cloud and without a subscription. "Latent" is a working name.

This page says what exists and where things stand. The details are in:

- [CHANGELOG.md](CHANGELOG.md): what each version brought, for users
- [SPEC.md](SPEC.md): how it works, why it was decided that way, and all known gaps
- [AGENTS.md](AGENTS.md): commands, what each source file does, and rules for the code

## Where it stands (2026-12-31)

The newest version is **1.4.0**, on `main`. The programs for Windows and Mac are on the
[releases page](https://github.com/meister973/Latent/releases). They aren't signed, so both systems warn at the first start;
"Read me.txt" in the download says what to do.

1.4.0 ran on Windows 11 with an RTX 3080, with Vulkan and DirectX 12: all 507 tests, opening all 24 samples, exports,
and starting the real program with a raw. On GitHub's virtual Macs all 508 tests
passed, and the app opened three raws in its window; nobody has used it on a real Mac yet.
**Not tried yet:** 0.7.0 and later by hand in the real window, 1.3.0 and 1.4.0 on a real Mac, a real camera card, real
photos between ISO 800 and 32000 (one sample at ISO 32000 is all there was), HDR and panoramas with real series (only
with ones made from single raws), films with photos of people, Nikon HE files from a Z9 or Z6 III and upright ones, and
the Sigma cameras that SPEC.md lists as untried. The tests of the AI models count as passed where the models are
missing, so run them where they are downloaded.

## What it can do

- **Open** raws of nearly every camera, also Nikon's High Efficiency and Sigma's Foveon raws, and JPEG and PNG. A 33 MP Sony raw takes 0.2 to 0.4 s.
- **Edit**: light, kelvin, curves, color mixer, point color, grading, calibration, effects, sharpness, noise (also with
  AI), crop, perspective, lens correction, automatic settings, healing.
- **Masks**: gradients, brush, brightness, color, and subject, sky or objects found with or without AI. Something masked
  in one photo can be found in the others.
- **Looks**: 16 films with their grain, glow and softness, own presets, and the profiles, presets and LUTs that are installed on the computer.
- **From Lightroom**: edits, masks, crops, stars, flags and keywords. Its catalog is only read.
- **Many photos**: grid, filmstrip, comparing, stars and flags, pasting chosen settings, editing several at once,
  history, versions.
- **Library**: folders, search, albums, keywords, and copying from camera cards with a check of every file.
- **Sorting out**: rejected photos go to the trash of the system with their edits, after asking.
- **Merge to HDR**: 2 to 9 exposures become one raw (DNG).
- **Panoramas**: 2 to 20 photos next to each other become one raw (DNG).
- **Export**: JPEG, PNG, 16-bit TIFF, in sRGB, Display P3, Adobe RGB or ProPhoto RGB, with presets and names.

Photos are never changed, and only leave their place for the trash. Edits are in a small `.latent` file next to each one.

## How it got here

| Version | Date | In short |
| --- | --- | --- |
| 0.1.0 | 2026-12-28 | Raws, all basic edits, masks, healing, AI noise reduction, Lightroom's looks and edits, export |
| 0.2.0 | 2026-12-29 | A new look with menus and a start page, snapshots, point color; the first for testers |
| 0.3.0 | 2026-12-29 | Grid, comparing, choosing what to paste, faster exports |
| 0.4.0 | 2026-12-29 | Latent for Mac |
| 0.5.0 | 2026-12-29 | The library, camera cards, "Find it in other photos" |
| 0.6.0 | 2026-12-29 | Own presets, editing several at once, history, versions, more in masks |
| 0.7.0 | 2026-12-29 | Highlights, kelvin, more colors than sRGB |
| 0.8.0 | 2026-12-30 | Better look before any edit |
| 0.9.0 | 2026-12-30 | Merge to HDR |
| 1.0.0 | 2026-12-30 | Move to trash, faster exports and thumbnails |
| 1.1.0 | 2026-12-30 | Panoramas, keywords from Lightroom, exports without the location |
| 1.2.0 | 2026-12-30 | Film looks |
| 1.2.1 | 2026-12-30 | No more stopping when the window changes its size during work |
| 1.3.0 | 2026-12-31 | Highlights and shadows that keep local contrast, clean raws at high ISO, faster, and many fixes from a review of everything |
| 1.4.0 | 2026-12-31 | Free software under the GPL, Nikon's High Efficiency raws, Sigma's Foveon raws, more for whole masks, a better Remove |

## What comes next

1. Try 1.3.0 and 1.4.0 by hand, also on a Mac: the new highlights and shadows, the films with photos of people, a real series
   of exposures, a real panorama and a real camera card.
2. Look at real photos at high ISO, next to Lightroom: what they start with now depends on their noise.
3. Read Latent's own DNG files without `rawler`. They would open faster, and large panoramas would need half the memory.
4. "Find it in other photos" with people, lens blur, keywords from the catalog of Lightroom's cloud version.
5. For the films: compare them with real ones, add black and white films, and a choice of larger negatives.
6. Sign the apps.
7. Write to the author of spektrafilm.
8. Decide about the names of films, which belong to Kodak and Fujifilm, and about Nikon's High Efficiency raws: their
   compression (TicoRAW by intoPIX) may be covered by patents. LibRaw and darktable ship the same decoder.

This repository starts with 1.4.0. The versions before were made in a private one.

## Build and run

Needs Rust 1.95 or later.

```sh
cargo run --release -- PHOTO      # start it
cargo test --release --lib        # all tests, without opening a window
tools/package-mac.sh              # the Mac app, in out/
pwsh tools/package.ps1            # the Windows program, in out/, on Windows
tools/package-windows.sh          # the same on a Mac, needs llvm-mingw (see the file)
```

Build only with `--release`: without it, everything is far too slow.

## Rules for working on it

- The main tools for editing come first. No Relight, no "studio anywhere", no sidetracks. Light, fast, little memory.
- Work on a branch and open a pull request. The maintainer decides what is merged.
- Don't control the mouse, screen or windows unless asked. The tests have a window that is never shown.
- Photos and Lightroom data are only read. Never upload or commit anybody's.
- Never put files from Adobe or RNI, or AI models, into the repo or the program.
- Never run `cargo fmt`.
- Don't push branches called `mac…` or tags called `v…` without asking: they start long runs on GitHub's Macs.

## License

Copyright (C) 2026 The Latent authors. Latent is free software under the GNU General Public License, version 3:
see [LICENSE](LICENSE). It comes without any warranty. The source is at https://github.com/meister973/Latent.
Later versions of the GPL aren't included, because the film data may only become part of works under version 3.

Some parts come from others and stay under their own terms:

- `rawler`, which decodes the raws: LGPL 2.1. `THIRD-PARTY.txt`, which is made for each package, has the licenses of it
  and all other libraries. [vendor/README.md](vendor/README.md) says what was changed in one of them.
- The decoder for Nikon's High Efficiency raws in [vendor/nikon-he](vendor/nikon-he/README.md), made from LibRaw's:
  LGPL 2.1 or CDDL 1.0.
- Parts of x3f_tools in `src/x3f.rs`, for Sigma's raws: BSD, see
  [data/licenses/x3f-BSD.txt](data/licenses/x3f-BSD.txt).
- Lens data from lensfun (CC BY-SA 3.0; the changed copy in Latent is offered under 4.0) and film data from spektrafilm
  (CC BY-SA 4.0). Both are files of their own that Latent only reads: see [data/README.md](data/README.md).
- The font Hanken Grotesk: OFL 1.1, see [data/fonts/OFL.txt](data/fonts/OFL.txt).
- Letters from the font Noto Sans, for Greek, Cyrillic and others that Hanken Grotesk doesn't have: OFL 1.1, see
  [data/fonts/NotoSans-OFL.txt](data/fonts/NotoSans-OFL.txt).
- The font Hack, for the few signs that neither has: MIT and Bitstream Vera. Five small symbols from
  emoji-icon-font: MIT. Both come with `epaint_default_fonts`, and `THIRD-PARTY.txt` has their licenses.
- The AI models aren't part of Latent. They are separate downloads with licenses of their own.

Nothing from Adobe is included. What you contribute is taken under the same license as Latent.
