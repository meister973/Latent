<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/hero-light.svg">
  <img alt="Latent: Raw photo developer for Windows and Mac" src="docs/images/hero-light.svg" width="880">
</picture>

<p>
  <strong>A light, fast alternative to Lightroom without a cloud or a subscription, written in Rust.</strong><br>
  Local, non-destructive, and free software under GPL-3.0-only. ("Latent" is a working name.)
</p>

<p>
  <a href="https://github.com/meister973/Latent/releases/latest"><img alt="Version 1.4.0" src="https://img.shields.io/badge/version-1.4.0-F2A63C?style=flat&amp;labelColor=242424"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0-only" src="https://img.shields.io/badge/license-GPL--3.0--only-525252?style=flat&amp;labelColor=242424"></a>
  <a href="#download"><img alt="Platforms: Windows and macOS" src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS-525252?style=flat&amp;labelColor=242424"></a>
  <a href="#build-from-source"><img alt="Rust 1.95+" src="https://img.shields.io/badge/Rust-1.95%2B-525252?style=flat&amp;labelColor=242424"></a>
</p>

<a id="download"></a>
<p>
  <a href="https://github.com/meister973/Latent/releases/download/builds-1.4.0/Latent-1.4.0-windows.zip">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/images/btn-windows-dark.svg">
      <source media="(prefers-color-scheme: light)" srcset="docs/images/btn-windows-light.svg">
      <img alt="Download for Windows (v1.4.0 ZIP)" src="docs/images/btn-windows-light.svg" width="258">
    </picture>
  </a>
  <a href="https://github.com/meister973/Latent/releases/download/builds-1.4.0/Latent-1.4.0-mac.zip">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/images/btn-mac-dark.svg">
      <source media="(prefers-color-scheme: light)" srcset="docs/images/btn-mac-light.svg">
      <img alt="Download for Mac (v1.4.0 ZIP)" src="docs/images/btn-mac-light.svg" width="258">
    </picture>
  </a>
</p>

<p>
  <a href="https://github.com/meister973/Latent/releases/latest">All releases</a>
  &nbsp;·&nbsp;
  <a href="#first-start-unsigned-builds">Unsigned build notes</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">Changelog</a>
  &nbsp;·&nbsp;
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

<p>
  <img src="docs/images/screen-edit.jpg" alt="Latent editing workspace showing a Fujifilm X-T1 raw photograph, histogram, Light and Color controls, and filmstrip" width="100%">
</p>

<sub>Editing a raw photo from a Fujifilm X-T1. All screenshots show public domain photos from <a href="https://raw.pixls.us">raw.pixls.us</a>.</sub>

</div>

<br>

## Features

<table>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-raw-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-raw-light.svg">
        <img src="docs/images/icon-raw-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>Fast raw engine</strong><br>
      GPU demosaicing for Bayer and X-Trans sensors, plus Nikon High Efficiency (HE / HE*) and Sigma Foveon (X3F). A 33 MP Sony raw opens in 0.2 to 0.4 s, using about 165 MB of RAM once open.
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-edit-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-edit-light.svg">
        <img src="docs/images/icon-edit-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>Color, tone, and optics</strong><br>
      Exposure, kelvin white balance, highlight recovery, local-contrast highlights and shadows, tone curves, color mixer, point color, color grading, calibration, lens correction, and classic or AI noise reduction.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-masks-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-masks-light.svg">
        <img src="docs/images/icon-masks-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>Masks and local AI selection</strong><br>
      Linear and radial gradients, brush, brightness and color ranges, plus subject, sky, object, and typed-name selection. Invert, duplicate, combine, copy between photos, or find the same subject across a shoot.
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-film-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-film-light.svg">
        <img src="docs/images/icon-film-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>16 film looks and presets</strong><br>
      Negative, slide, and cinema stocks modeled from measured sensitivity, dye, and paper curves with measured grain, glow, and softness. Also supports your own presets and installed camera profiles, presets, and LUTs.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-heal-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-heal-light.svg">
        <img src="docs/images/icon-heal-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>Healing and Remove</strong><br>
      Patch-based Remove for dust spots and larger distractions, alongside Heal and Clone. Works completely locally with no network connection or AI model download required.
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-library-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-library-light.svg">
        <img src="docs/images/icon-library-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>Library, culling, and camera cards</strong><br>
      Grid view, side-by-side compare, stars, flags, selective copy/paste, batch edits, versions, history, search, albums, keywords, system trash, and verified copying from camera cards.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-merge-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-merge-light.svg">
        <img src="docs/images/icon-merge-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>HDR and panoramas</strong><br>
      Merge 2 to 9 bracketed exposures to HDR with alignment and ghost handling, or stitch 2 to 20 overlapping raws into a flat, cylindrical, or spherical panorama. Both write standard DNG files you keep editing as raws.
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-export-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-export-light.svg">
        <img src="docs/images/icon-export-light.svg" width="32" height="32" alt="">
      </picture><br>
      <strong>Wide-gamut display and export</strong><br>
      Wide-gamut monitor color support and fast multi-photo export to JPEG, PNG, or 16-bit TIFF in sRGB, Display P3, Adobe RGB, or ProPhoto RGB, with export presets, file-size limits, custom naming, and location stripping.
    </td>
  </tr>
</table>

## Screens

<table>
  <tr>
    <td width="50%" valign="top">
      <p><img src="docs/images/screen-masks.jpg" alt="Masks tool showing AI Sky selection on a mountain lake raw photograph" width="100%"></p>
      <strong>Masks and AI selection.</strong> Local AI sky, subject, object, and text masks alongside gradients, brush, and brightness or color ranges.
    </td>
    <td width="50%" valign="top">
      <p><img src="docs/images/screen-heal.jpg" alt="Heal tool after two power poles and two fence posts were removed from a photo of a meadow" width="100%"></p>
      <strong>Healing and Remove.</strong> Two power poles and two fence posts are gone from this meadow. Dots mark the spots, which can be changed or deleted later.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <p><img src="docs/images/screen-crop.jpg" alt="Crop and Straighten tool with automatic horizon leveling and perspective sliders" width="100%"></p>
      <strong>Crop, straighten, and perspective.</strong> Automatic horizon leveling, aspect ratios, rotation, and upright perspective controls.
    </td>
    <td width="50%" valign="top">
      <p><img src="docs/images/screen-library.jpg" alt="Library grid showing folders, albums, dates, keywords, offline drive thumbnails, and star ratings" width="100%"></p>
      <strong>Library view.</strong> Folders across drives (including previews for disconnected drives), search, albums, keywords, and camera card import.
    </td>
  </tr>
</table>

## Coming from Lightroom

Latent can read your existing work from Lightroom without modifying any Lightroom files or catalogs:

- **Edits and metadata:** Takes over edits, lens correction, crops, masks, healing spots, stars, flags, and keywords from `.xmp` sidecars, embedded XMP, or the local catalog of Lightroom's cloud version. Existing Latent edits are never overwritten.
- **Installed looks and lens profiles:** Reads `.dcp` camera profiles, `.lcp` lens profiles, `.xmp` presets, and `.cube`/`.3dl` LUTs directly from where they are already installed on your computer.
- **What is not taken over:** Lightroom Classic's catalog is not read directly (export `.xmp` sidecars instead), and photos stored only in Adobe's cloud cannot be read. Lens blur, point color, HDR, perspective, depth masks, defringe, and keywords from Lightroom's cloud catalog are left out; Latent reports how many photos are affected.

Latent is an independent project and is not affiliated with Adobe. Nothing from Adobe is included.

## Privacy and your files

<table>
  <tr>
    <td width="48" align="center" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-local-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-local-light.svg">
        <img src="docs/images/icon-local-light.svg" width="32" height="32" alt="">
      </picture>
    </td>
    <td valign="top">
      <strong>Completely local.</strong> No account, no cloud, no telemetry. Crash notes stay on your computer until you choose to copy them from <em>Help &gt; About</em>.
    </td>
  </tr>
  <tr>
    <td width="48" align="center" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-safe-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-safe-light.svg">
        <img src="docs/images/icon-safe-light.svg" width="32" height="32" alt="">
      </picture>
    </td>
    <td valign="top">
      <strong>Originals stay untouched.</strong> Photos are never written to, and camera cards stay read-only. Edits, ratings, flags, albums, keywords, and versions live in small <code>.latent</code> files beside each photo. Rejected photos go to the system trash only after confirmation.
    </td>
  </tr>
  <tr>
    <td width="48" align="center" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/icon-import-dark.svg">
        <source media="(prefers-color-scheme: light)" srcset="docs/images/icon-import-light.svg">
        <img src="docs/images/icon-import-light.svg" width="32" height="32" alt="">
      </picture>
    </td>
    <td valign="top">
      <strong>Optional local AI models.</strong> AI noise reduction and AI masking ask before downloading models once to your computer (5 MB to 1.75 GB depending on the tool) and run locally. Every other tool works with no download.
    </td>
  </tr>
</table>

## Supported cameras and formats

| Kind | Support |
| --- | --- |
| **Raw cameras** | 738 camera definitions via `rawler`, covering Sony (`.ARW`), Canon (`.CR2`, `.CR3`, `.CRW`), Nikon (`.NEF`, including High Efficiency `HE` and `HE*`), Fujifilm (`.RAF`, Bayer and X-Trans), Leica and phone `.DNG`, Panasonic (`.RW2`), OM System / Olympus (`.ORF`), Pentax (`.PEF`), Samsung (`.SRW`), Phase One (`.IIQ`), and Sigma Foveon (`.X3F` for SD9 through DP Merrill) |
| **Other inputs** | JPEG and PNG |
| **Exports** | JPEG, 8-bit PNG, and 16-bit TIFF in sRGB, Display P3, Adobe RGB, or ProPhoto RGB |
| **Known format limits** | Sigma Quattro cameras currently show the embedded camera preview only. Formats without an embedded preview (such as `.CRW`, `.ORF`, `.SRW`, `.IIQ`) open cleanly when selected, but show their filename instead of a thumbnail in the grid. |

## First start (unsigned builds)

> [!NOTE]
> The downloadable builds are not code-signed yet, so Windows and macOS show a warning the first time you open Latent. Nothing is installed in the background, and you can remove Latent at any time by deleting its folder (or removing it from Applications).

<details>
<summary><strong>Windows (Windows 10 and 11)</strong></summary>

1. Download and unpack `Latent-1.4.0-windows.zip` into any folder. Nothing is installed.
2. Run `latent.exe`.
3. If SmartScreen shows **"Windows protected your PC"**, click **More info**, then **Run anyway**.
4. Click **Open folder** or drop a raw file onto the window.

To remove Latent, delete the unpacked folder. Settings and optional AI models are stored in `%LOCALAPPDATA%\Latent`.

</details>

<details>
<summary><strong>macOS (macOS 11 or later, Apple Silicon and Intel)</strong></summary>

1. Download `Latent-1.4.0-mac.zip`, double-click to unpack it, and drag **Latent** into **Applications**.
2. Double-click **Latent**. macOS will warn that Apple could not check it; click **Done** (not *Move to Trash*).
3. Open **System Settings > Privacy & Security**, scroll down to the note about Latent, and click **Open Anyway**. This is needed only once. *(On macOS 14 and older, right-click Latent and choose **Open** instead.)*
4. Click **Open folder** or drop a photo onto the window.

To remove Latent, delete it from **Applications**. Settings and optional AI models are stored in `~/Library/Application Support/Latent`.

</details>

## Status and known limits

Latent **1.4.0** is an early public release. Even though originals are never modified, try it on copies of your photos first.

- **Testing coverage:** 1.4.0 ran on Windows 11 (RTX 3080, Vulkan and DirectX 12) across all 507 unit tests, 24 CC0 camera samples, exports, and starting the program with a raw. The Mac build passed all 508 tests and opened sample raws on GitHub's virtual Macs. Most of the checks are automatic: versions since 0.7.0 have hardly been used by hand yet, and 1.3.0 and 1.4.0 not at all on a real Mac.
- **Not yet tested on real-world shoots:** Real HDR exposure brackets and real panorama shoots (only synthetic series from single raws so far), real camera cards, real photos between ISO 800 and 32000, film looks on portraits, Nikon HE files from a Z9 or Z6 III (checked on Zf and Z8), and several Sigma X3F models listed in [SPEC.md](SPEC.md).
- **Other limits:** Panoramas are capped at 50 MP. Chinese, Japanese, Korean, Arabic, Hebrew, and emoji characters in filenames, albums, or keywords currently render as empty boxes because no bundled font includes them. No cloud sync or face recognition.

For the full list of decisions, known gaps, and planned work, see [SPEC.md](SPEC.md), [CHANGELOG.md](CHANGELOG.md), and [CONTRIBUTING.md](CONTRIBUTING.md).

## Build from source

Requires **Rust 1.95 or later** (MSVC toolchain on Windows). Always build with `--release`; debug builds are far too slow for raw processing.

```sh
cargo run --release -- PHOTO      # open a photo or folder
cargo test --release --lib        # run unit tests without opening a window
pwsh tools/package.ps1            # build the Windows ZIP in out/ (on Windows)
tools/package-mac.sh              # build the Mac app in out/ (on macOS)
tools/package-windows.sh          # cross-build the Windows ZIP on macOS (needs llvm-mingw)
```

For development status, version history, roadmap, and contribution rules, read [CONTRIBUTING.md](CONTRIBUTING.md). Source file layout and test commands are in [AGENTS.md](AGENTS.md).

## License

Copyright (C) 2026 The Latent authors. Latent is free software under the GNU General Public License, version 3:
see [LICENSE](LICENSE). It comes without any warranty. The source is at https://github.com/meister973/Latent.
Later versions of the GPL aren't included, because the film data may only become part of works under version 3.

<details>
<summary>Third-party components and licenses</summary>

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

</details>
