# Latent

A light, fast raw photo developer in Rust, meant as a small alternative to Lightroom. ("Latent" is a working name.)
Opening a photo quickly and correctly must keep working.

## Start here

- Read [CONTRIBUTING.md](CONTRIBUTING.md) for the current state, what comes next and the rules for working on this.
- Read [SPEC.md](SPEC.md) for scope, decisions, known gaps and the next step.
- Run commands from the repo root with Rust 1.95 or later (MSVC toolchain on Windows).

## Working commands

| Task | Command | Expected result |
| --- | --- | --- |
| Get test photos (656 MiB) | `pwsh tools/fetch-samples.ps1` | 24 verified files in `samples/` |
| Run | `cargo run --release -- FILE` | A window showing the photo |
| Test the decoder for Nikon's High Efficiency raws | `cargo test --release -p nikon-he` | All pass; needs no samples |
| Compare it with LibRaw | `cargo run --release -p nikon-he --example compare -- FILE REFERENCE` | `0 values differ`. `vendor/nikon-he/README.md` says how to make the reference |
| Unit tests | `cargo test --release --lib` | All pass; needs no samples. Tests that draw are skipped without a GPU |
| Open every sample | `cargo run --release --bin probe -- --out out/samples samples` | 24 of 24 open; PNGs to look at. Also fails a raw that is turned differently from its preview |
| Test the AI models | `cargo test --release --lib -- --ignored downloaded` | Downloads them (117, 29, 176, 20 and 5 MB) to `%LOCALAPPDATA%\\Latent` if they are missing. Tests that need them are skipped without them |
| Look at noise reduction | `cargo run --release --bin probe -- --edits '{"ai_denoise": 100}' --export out/ai1 FILE` | A clean full-size JPEG. `--edits` takes any settings |
| See how noisy photos are | `LATENT_PHOTOS="FILE\|FILE" cargo test --release --lib the_noise_of_photos -- --ignored --nocapture` | Brightness and color noise of each. Below 0.004 for color, a raw starts like any other. `how_long_noise_reduction_takes` measures the shader |
| Look at the automatic settings | `cargo run --release --bin probe -- --auto --out out/auto samples` | PNGs without color casts |
| Look at automatic straightening | `cargo run --release --bin probe -- --straighten samples` | An angle for each photo and how sure it is |
| Compare colors with the camera's own pictures | `cargo run --release --bin probe -- --compare samples` | For each photo how much brighter it is, and how far the tint of 6 x 4 parts is off, of 255. Most raws are below 5. `--space "Adobe RGB"` is for cameras set to that. Exits 1 because of files that have no picture |
| See what is known about lenses | `cargo run --release --bin probe -- --lens samples` | For each photo the lens, the profile and how much is corrected, by the camera, by the profile and by lensfun, and the colors measured in the photo. The two should be similar |
| Look at selections without AI | `cargo run --release --bin probe -- --select sky --out out/select samples` | PNGs with the sky in red, and the time. `--select 0.2,0.2,0.7,0.8` (left, top, right, bottom) selects what is in that box |
| Check all profiles, presets and LUTs on this computer | `cargo run --release --bin probe -- --looks` | A count of each kind and `0 failed` |
| See what is taken over from Lightroom | `cargo run --release --bin probe -- --lightroom --export out/lr FILE` | JPEGs with the edits from its catalog on this computer, and what is left out. `--settings XMP ORIENTATION` takes one of its settings files |
| Look at the mask screen | `LATENT_PICTURE="FILE\|out/masks.png" cargo test --release --lib picture_of -- --ignored` | A picture of the whole window, made without opening one. Works on a copy of the photo. `LATENT_SELECT=Subject` (or `Background`, `Sky`, or a box like `360,420,500,600` on the screen) selects that with AI first, and `LATENT_SELECT='"rabbit"'`, with the quotes, types a name (needs the 1.75 GB model; without it, the picture shows the question about the download). `LATENT_MENU="1  Subject;Duplicate inverted"` right-clicks the first text at the end and clicks the others. `LATENT_HEAL="532,651,570,651"` shows the healing screen instead and paints from one place on the screen to the other; more strokes are separated by `;`. |
| Update the lens database | `pwsh tools/fetch-lensfun.ps1` | Writes `data/lensfun.xml.z`. Change the commit in the script first, and in `data/README.md` |
| Use a Lightroom preset without the window | `cargo run --release --bin probe -- --preset FILE.xmp --export out/exports FILE` | A full-size JPEG with its look |
| Export without the window | `cargo run --release --bin probe -- --export out/exports FILE` | Full-size JPEGs. `--format`, `--size`, `--sharpen`, `--quality`, `--max-kb` and `--space "Display P3"` (or `"ProPhoto RGB"`) as in the dialog |
| Export many photos like the app, and see how long it takes | `cargo run --release --bin probe -- --batch out/batch FILE FILE` | JPEGs with the names the app gives them, and the seconds. Takes the same options as `--export` |
| Look at all films | `cargo run --release --bin probe -- --films --out out/films FILE` | One picture for each raw: without a film, and with each of them. It prints which is where |
| Compare the films' colors with those of real things | `LATENT_SPECTRA=FILE cargo test --release --lib real_things -- --ignored --nocapture` | How far off each film is. The file has measured spectra, see the test. `how_long_a_film_takes` measures the shader |
| Update the film data | `python3 tools/make-films.py` | Writes `data/films.json.z`. Change the commit in the script first, and in `data/README.md` |
| Merge to HDR without the window | `cargo run --release --bin probe -- --hdr FILE FILE FILE` | A new DNG next to the files, how long each step took, and the settings it starts with |
| Make files to try that with | `LATENT_BRACKET="FILE\|out/bracket" LATENT_HAND=1 cargo test --release --lib make_a_bracket -- --ignored` | Three DNGs with different exposures from one raw, and a rectangle that is somewhere else in each. Without `LATENT_HAND` like from a tripod |
| Merge to a panorama without the window | `cargo run --release --bin probe -- --panorama FILE FILE FILE` | A new DNG next to the files, and how long each step took. `--flat`, `--cylinder` and `--sphere` choose the shape |
| Make files to try that with | `LATENT_PANORAMA="FILE\|out/panorama" cargo test --release --lib make_a_panorama -- --ignored` | Four DNGs cut out of one raw, turned, bent and not equally bright, with somebody walking through. `LATENT_LARGE=2` makes them twice as wide |
| See how long opening takes | `cargo run --release --bin probe -- --time samples` | Milliseconds for each step and all of them together, the best of three |
| Compare how the window draws photos before and after a change | `LATENT_PHOTOS="FILE\|FILE" LATENT_TO=out/shown cargo test --release --lib what_the_window_shows -- --ignored --nocapture` | Pictures of all of it, the middle and a corner, with and without the lens corrected, and the milliseconds for a frame. `LATENT_EDITS` takes any settings |
| See how long shaders take to compile | `WGPU_BACKEND=dx12 LATENT_SHADERS="src/image.wgsl" cargo test --release --lib how_long_the_shader -- --ignored --nocapture` | About 4 s with DirectX, at every start. Much less with Vulkan |
| See how good Remove is | `LATENT_PHOTOS="FILE\|FILE" LATENT_TO=out/removed cargo test --release --lib how_close_removals -- --ignored --nocapture` | Removes spots at random places, in the old and the new way. How far off each is from the photo, the detail, the milliseconds, and pictures. `LATENT_RADII=150` for large ones |
| See how long a stroke with a brush takes | `cargo test --release --lib how_long_a_dab -- --ignored --nocapture` | About 1 ms for each piece, however long the stroke is |
| Check that errors of the graphics card are harmless | `cargo test --release --lib errors_of_the -- --ignored` | Passes. It isn't part of the others, because it opens a second graphics card |
| Compare X-Trans demosaicing with the processor | `LATENT_PHOTOS="FILE\|FILE" cargo test --release --lib on_photos -- --ignored --nocapture` | dB for each photo, from cameras with another sensor |
| Look at the crop screen | `LATENT_KEYS="C,Shift+A" LATENT_PICTURE="FILE\|out/crop.png" cargo test --release --lib picture_of -- --ignored` | The window after these keys, made without opening one |
| Export in other ways | `cargo run --release --bin probe -- --export out/exports --format tiff --size 2048 --sharpen standard FILE` | Also `--quality`, and `--max-kb` for JPEGs |
| Look at the memory of a long session | `LATENT_SESSION=FOLDER cargo test --release --lib a_long_session -- --ignored --nocapture` | Goes through the photos for half a minute without changing them. Watch the process meanwhile |
| Check the real window | `target/release/latent FILE --screenshot out/shot.png` | Saves the finished frame and quits |
| Run the tests on another graphics system | `$env:WGPU_BACKEND="dx12"; cargo test --release --lib` | All pass. With `$env:WGPU_ADAPTER_NAME="Basic Render"` as well, Windows' software card draws everything: that takes about 15 minutes. `probe` listens to them, too |
| See how fast a big folder is | `cargo test --release --lib browsing_a_big -- --ignored --nocapture` | Milliseconds with 5000 photos |
| Look at "Find it in other photos" with real photos | `LATENT_FOLLOW="FOLDER\|0.3,0.2,0.7,0.9" cargo test --release --lib follow_real_photos -- --ignored --nocapture` | Selects the object in that box (left, top, right, bottom) of the first photo and finds it in all others. The seconds, how many are unsure, and pictures `out/ui/follow-*.png`. `LATENT_BACKGROUND=1` inverts the mask. Changes the photos' edits, so use copies |
| Look at only the masks it finds | `cargo run --release --example again -- OUT EXAMPLE=SELECTION.png PHOTO PHOTO` | Pictures in OUT with everything else dark and gray, how sure each is, and the time. The selection is a gray picture, white where the thing is |
| Look at any screen | `LATENT_CLICK="Help;Keyboard shortcuts" LATENT_SIZE=1024x640 LATENT_PICTURE="FILE\|out/ui.png" cargo test --release --lib picture_of -- --ignored` | The window after clicking these texts. Without a photo (`"\|out/start.png"`) it is the start page. FILE can be a folder, and `LATENT_WAIT=1` waits for each photo after a key |
| Look at the library | `LATENT_LIBRARY="$PWD/samples" cargo test --release --lib pictures_of_the_library -- --ignored` | `out/ui/library-*.png`: the library, an album, the dialogs, a search and a drive that is gone. Needs all 24 samples |
| See what waiting for the disk costs | `cargo test --release --lib what_a_save_costs -- --ignored --nocapture` | Milliseconds for one save, with and without |
| See how a library of 50,000 photos does | `cargo test --release --lib a_big_library -- --ignored --nocapture` | Milliseconds for loading, searching and saving, with made-up photos. `a_real_library` does it with `LATENT_LIBRARY=FOLDER` |
| Try the real trash | `LATENT_TRASH=FOLDER cargo test --release --lib the_real_trash -- --ignored --nocapture` | Milliseconds per file. Use a disk image that is only for this: 200 files end up in its trash |
| Compare the pictures for thumbnails with what `rawler` finds | `LATENT_PHOTOS=samples cargo test --release --lib pictures_are_the_same -- --ignored --nocapture` | A difference for each photo, below 5 of 255 |
| See how long exports after AI noise reduction take | `LATENT_PHOTOS="FILE\|FILE" cargo test --release --lib what_the_ai_has -- --ignored --nocapture` | The seconds with and without what is there already, and the same bytes |
| Copy a real folder like a card | `LATENT_CARD=samples cargo test --release --lib copy_a_real_card -- --ignored --nocapture` | The time, and no failures. The copies are deleted afterwards |
| Build to ship | `pwsh tools/package.ps1` | `out/Latent-VERSION-windows.zip` with the program, a guide for testers, the changelog and all licenses. Fails if the program needs a DLL that new computers don't have |
| Build the Windows version to ship on a Mac | `tools/package-windows.sh` | The same zip. Needs llvm-mingw, see the top of the file. The program and the tests run in Wine: build them with `--target x86_64-pc-windows-gnullvm` and `CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang`. Two tests that rename files from many threads at once fail there, but not on Windows |
| Check that the Mac version compiles, on any computer | `cargo check --release --lib --bin latent --target aarch64-apple-darwin --target-dir target/mac` | No errors. Needs `rustup target add aarch64-apple-darwin` |
| Build the Mac version to ship | Push to a branch called `mac…`, then `gh run download RUN -n Latent-mac` | GitHub runs the tests, `tools/package-mac.sh` and `tools/check-mac.sh` on a Mac. `-n Checks` has pictures of the window. One run takes a few hundred of the free minutes, because Macs count ten times |
| Draw the icon again | `python tools/make-icon.py` | `data/icon.png`, `data/icon.ico` and `data/icon.icns` |
| Make the font for Greek, Cyrillic and rare letters again | `python tools/make-letters.py` | `data/fonts/NotoSans.ttf`, 303 kB. Change the commit in the script first, and in `data/README.md` |
| Draw the signs of a Mac's keys again | `python tools/make-keys.py` | `data/fonts/keys.ttf`, 4 kB. No other font in Latent has them, and `no_sign_is_an_empty_box` notices |

## Release a version

1. Set `version` in `Cargo.toml`: the second number for new features, the third for fixes only.
2. Describe it at the top of `CHANGELOG.md`, for users. The program shows this file; a test compares the versions.
3. Run the tests and `pwsh tools/package.ps1`.
4. After merging, tag the merge: `git tag vVERSION`.

## Follow one photo

- `src/main.rs` creates the window. `Early` in `src/app.rs` opens the graphics card and starts loading the photo before that.
- `src/app.rs` owns all UI state. `App::open` starts a loader thread; results come back as messages, and outdated ones are dropped.
- `src/newest.rs` runs the loaders: two at a time, and of those that wait only the newest.
- `src/raw.rs` is the only module that decodes with `rawler`: preview, sensor data, black level, demosaic, color matrix, EXIF.
- `src/high_efficiency.rs` finds the sensor data in Nikon's High Efficiency raws and makes a file without it that `rawler` accepts. `vendor/nikon-he` decodes it; `raw.rs` puts both together.
- `src/x3f.rs` decodes Sigma's X3F files, which `rawler` can't. Only `raw.rs` asks it for sensor data, `embedded.rs` and `facts.rs` for pictures and dates.
- `src/edits.rs` owns `Edits`, everything a user can change. `src/look.rs` turns them into what the shader needs.
- `src/grade.rs` is all color math that looks at one pixel at a time: tone curves, profiles, LUTs, curves, mixer, grading. It is baked into a 64³ grid that the shader looks up.
- `src/profile.rs` reads Adobe camera profiles (`.dcp`), Lightroom profiles (`.xmp`) and LUTs (`.cube`, `.3dl`). `src/settings.rs` translates Lightroom's settings, for presets. `src/table.rs` has the math for them, `src/xml.rs` a small XML reader.
- `src/film.rs` works out what a film makes of the light, and the paper it is printed on: spectrum, layers, dyes. `grade.rs` asks it for the grid. It also works out grain, softness and glow, which `image.wgsl` draws from `Emulsion` in `gpu.rs`. A film is a profile called `film:…` in `Style`. The measurements are in `data/films.json.z`, made by `tools/make-films.py`.
- `src/shelf.rs` finds these files on the computer and keeps the few that are in use. `src/browser.rs` is the list to choose from, and `src/swatches.rs` makes its small pictures.
- `src/lightroom.rs` takes over the edits, crops, ratings and flags from Lightroom: from `.xmp` files, its cloud catalog (`src/sqlite.rs` reads that) or the photo itself. `src/lightroom_masks.rs` translates the masks.
- `src/mask.rs` owns the masks and draws them on a small grid, for the shader and the CPU. Masks by brightness or color look at a `Guide`: the photo in small with the default settings. `Mask::invert` and `Mask::combine` work on whole masks; a mask in a mask is a `Shape::Group`, so look at parts with `any_shape` or go into groups. `src/mask_tool.rs` is the mask screen; `MaskTool::act` does what the menu of a mask says, and `App::change_mask` makes one step of it.
- `src/select_ai.rs` finds the subject, the sky or an object: it picks the network for `Method` and runs it on the processor with `rten`, or asks `src/select.rs`, which does it without AI. `src/select_tool.rs` has the buttons for it on the mask screen. The answer becomes a `Shape::Picture`.
- `src/again.rs` finds what is selected in one photo in others; it only knows pictures. `src/follow.rs` does that for a list of files in the background and has the dialog. `Following` in `app.rs` saves the masks, and `Mask::found` says which masks belong together and how sure each is. 1 is only for masks the user made, changed or confirmed.
- `src/sam.rs` and `sam.wgsl` find things by a typed name with SAM 3.1 on the graphics card. `src/words.rs` turns the text into numbers on the processor, `src/tensors.rs` reads the model file piece by piece.
- `src/select.rs` finds the sky or an object without AI: guesses on a small copy, then `refine` follows the edges in the large one. Everything works on plain pixels, so its tests need no photos.
- `src/heal.rs` owns the healing spots and works out what goes under one. `src/inpaint.rs` finds and blends the pieces; it only knows pixels. Its `Method::First` must never change, or spots in people's files would: a better way is another `Method`. `src/healing.rs` changes the textures and remembers what was there. `src/heal_tool.rs` is the healing screen.
- `src/lens.rs` owns what a lens does to a photo and picks where the numbers come from: `src/lens_maker.rs` (written by the camera), `src/lens_profiles.rs` (Adobe's `.lcp` files), `src/lensfun.rs` (the database in `data/`) and `src/fringes.rs` (colored edges, measured in the photo).
- `src/models.rs` downloads AI models and checks them, or takes over a file the user already has.
- `src/crop.rs` owns the crop geometry and the perspective. `src/straighten.rs` finds the angle that makes a photo level, and how upright lines converge.
- `src/versions.rs` knows what versions of a photo are called and where the photo is; `src/app/making.rs` makes and deletes them, and starts merging.
- `src/trash.rs` moves photos to the trash with their edits and versions, and `src/app/trashing.rs` asks first and goes on to the next photo. `system::to_trash` puts them into a folder `.trash` in tests, never into the real one.
- `src/merge.rs` makes one photo out of several exposures. `src/align.rs` finds where things are in the other photos, `src/dng.rs` writes the file.
- `src/panorama.rs` puts photos next to each other. `src/corners.rs` finds what is in two of them, `src/stitch.rs` where the camera looked and how the world gets flat (only math), and `src/seams.rs` which photo is seen where and how to hide that. The dialog is in `src/app/making.rs`.
- `src/presets.rs` has the presets that are made in Latent and their dialog, `src/history.rs` the steps of undo and their names.
- `src/library.rs` loads and saves the edits, rating and flag of each photo and does undo and redo. `Library::summary` is what the filmstrip needs to know and never reads a file.
- `src/auto.rs` has the histogram, automatic white balance and automatic tone.
- `src/theme.rs` has all colors, sizes and fonts, `src/icons.rs` the symbols, and `src/controls.rs` the sliders, headers and buttons that every panel uses.
- `src/system.rs` has what differs between Windows and Macs: folders, names of keys, quitting. `src/mac.rs` adds what winit leaves out there.
- `src/memory.rs` gets large pieces of memory straight from macOS, so they go back when they are freed. Only on a Mac.
- `src/menu.rs` is the bar along the top. Menus and keys both end in `App::command`. Its `SHORTCUTS` are what F1 shows.
- `src/pages.rs` has the dialogs (export, shortcuts, what's new, about) and the start page. `src/crash.rs` writes down why the program stopped, for "About".
- `src/parts.rs` has the kinds of settings that can be pasted apart from each other, and the dialog to choose them. A new field of `Edits` needs a part there, or it doesn't compile.
- `src/panel.rs` is the side panel, `src/crop_tool.rs` the crop screen.
- `src/export.rs` writes JPEGs, PNGs and TIFFs, in three steps: load, draw, finish. `src/batch.rs` runs them for many photos, some at the same time, and shows the progress and what failed. `src/preferences.rs` keeps the last choices for the next start, also the window's place, the view, the filter and the open sections. `src/app/window.rs` puts the window back there.
- `src/display.rs` finds the color profile of the monitor and turns it into the last step of the shader.
- `src/open.rs` does everything from a raw file to the graphics card, as much as possible at once. Its `preview` shows the camera's small picture first. `src/demosaic.rs` (`.wgsl`) and `src/xtrans.rs` (`.wgsl`) make colors out of the sensor data there.
- `src/measure.rs` (`.wgsl`) measures the noise in a photo and shrinks it, on the graphics card; the noise sliders in `image.wgsl` are relative to it, and what raws start with (`Basics` in `look.rs`) depends on it.
- `src/denoise.rs` is AI noise reduction: cuts the photo into tiles and puts the results together (`denoise.wgsl`). `Model::for_photo` picks the network: `src/neural.rs` and `nafnet.wgsl` for Bayer sensors, `src/unet.rs` and `unet.wgsl` for all others.
- `src/folder.rs` lists the folder and loads thumbnails on background threads, with a cheap imitation of the edits. `src/embedded.rs` finds the camera's picture for them without reading the whole raw, and a small one to show first.
- `src/filmstrip.rs` is the row of thumbnails and the grid: the filter, stars and flags, and which photo comes next.
- `src/catalog.rs` is the index of the library: its folders, the background scan, search, albums, dates. It can always be made again from the photos and their `.latent` files. `src/facts.rs` reads when and with what a photo was taken, `src/thumbs.rs` keeps the small pictures. `src/sidebar.rs` draws the left side and the dialog for albums and keywords, and `src/app/collection.rs` connects all of it to the window.
- `src/ingest.rs` copies from camera cards, `src/card.rs` is its dialog, and `src/app/copying.rs` runs both.
- `src/compare.rs` has the photo that stays on the left while comparing, and the names and stars above both. `App::photo_screen` draws them.
- `src/regions.rs` works out how bright the surroundings of each place are, for highlights and shadows: the same lines for the shader, the histogram and Auto.
- `src/gpu.rs` and `src/image.wgsl` upload pixels once and draw them. White balance, exposure, highlights/shadows, clarity, vignette and grain are shader parameters; the rest is in the grid from `grade.rs`.

## Constraints

- Every call into `rawler` goes through `guarded` in `src/raw.rs`, because it panics on some files. Never set `panic = "abort"`.
- Latent is GPL-3.0-only, because of the film data and others (see SPEC.md). Never write "or later". Code copied or ported from elsewhere needs a license that fits that, and its notice. So does every new library.
- Files from Adobe, RNI and others are read where they are installed. Never copy them into the repo or the program.
- Don't hold a lock while waiting for `rayon`, or call something that locks from a `rayon` job that may run inside that wait. It hung once: see `find_items` in `shelf.rs`.
- Don't pass large arrays through `fold` and `reduce`, or return them from `rayon` jobs. A waiting worker takes on more jobs on the same 2 MB stack, and histograms overflowed it. Check with `RUST_MIN_STACK=500000 cargo test --release --lib app::`.
- Never turn on `default_fonts` of `eframe`: it puts Ubuntu-Light into the program, whose license may not fit the GPL.
- Colors, sizes and fonts come from `theme.rs`, and grays stay neutral: a tint next to a photo changes how its colors look.
- A new shortcut goes into `App::keys`, a menu and `SHORTCUTS`. Write it like on Windows (`Ctrl+E`) and pass every text with one through `system::keys`.
- The repo isn't formatted with `cargo fmt`. Don't run it on whole files.
- `Look::to_srgb_with` in `look.rs` and `fs` in `image.wgsl` are the same math. Change them together.
- Keep values below black negative until display. Clipping them early gives purple shadows.
- Lightroom's catalog and files are only ever read, too.
- The films' data is from spektrafilm (CC BY-SA 4.0), whose program is GPL-3.0. Never copy from that program. The name of its author has to stay in "About", `THIRD-PARTY.txt` and `data/README.md`.
- Places in masks, healing and textures are *recorded*: where the sensor saw them. The crop and the screen are *corrected*. Convert with `lens::Upright`, and use `Edits::as_recorded` to draw a photo as the sensor saw it.
- `Edits` can be large, because masks are in it. Cloning it is cheap; `Masks::edit` copies what is shared.
- A `Guide` and the lines in `regions.rs` never depend on the user's settings, or masks would move with the sliders. A `Guide` only exists while a mask needs it.
- Every scroll area needs its own `id_salt`. Two with the same place in the layout share their position, and the filmstrip jumped back.
- Test the interface with `Window` in the tests of `app.rs`: the whole app with mouse and keys, without a window. Don't move the real mouse on the user's computer.
- `rawler` decodes DNG files completely even when asked for the head only. `dng_head` in `raw.rs` reads what is needed.
- Photos are only ever read. Nothing may write to a user's raw file, and only `trash.rs` may take one away: into the system's trash, after asking. The only file made next to it is `NAME.latent`; change its meaning only together with `VERSION` in `library.rs`.
- Another window may have changed a `.latent` file since it was read. Write it only through `Photo` or `Library`, which read it again first, under one `Lock`. Asking for a second `Lock` while holding one waits for itself.
- Nothing on a camera's card is ever changed, and no copy replaces a file. Whatever writes next to a photo asks `ingest::card_of` first. Tests never look for real cards (`ingest::cards`); a folder with the file `TEST_CARD` in it is one for them.
- Albums and keywords belong into the `.latent` files. The index must not know anything that can't be found again.
- Temporary files get a new name each time (`replace_with`), so nothing of the user's is overwritten. `replace_file` waits for the disk; `replace_quickly` is for many files at once and for what can be made again.
- Test with copies of photos: editing in the app writes `.latent` files next to them.
- The AI models for noise reduction are GPL-3.0. All models stay separate downloads; don't put them into the program or the repo.
- A model with operators that `operators()` in `select_ai.rs` doesn't list fails to load. Add only what is needed; all of them would make the program larger.
- `nafnet.wgsl` and `unet.wgsl` run without protection against endless loops (1.5 times faster). Every loop in them has to count up to a constant.
- The steps in `sam.wgsl` run in groups, so the last group goes past the end. Each step has to stop there itself, or it overwrites what follows. That once cost 1% of accuracy without any error.
- In `batch.rs` each worker takes one photo from start to end, which limits how many are in memory. Only one at a time is on the graphics card, and files get their names in the order of the photos.
- Never keep a whole demosaiced photo in RAM; pass rows on from `Negative::develop`, or read from the graphics card what is needed.
- The window shows the last picture again while nothing changes. Whatever writes into a texture that `image.wgsl` reads has to count it in `GpuImage::changes`, `Healed::changes` or `Lines::changes`; parameters are noticed by themselves.
- Work on the graphics card that can run out of memory goes through `Gpu::checked`, or its errors only show up as a message in the window.
- In `image.wgsl`, read the photo with the size it should have (`read`, `read_level`), never with the one the card guesses.
- `render_deep` in `gpu.rs` lists the same bindings as `mask_layers`. Add a new one of `image.wgsl` to both.
- `from`, `target` and others are reserved words in WGSL. A bind group may only have what its entry point uses.
- `vendor/nikon-he` is made from LibRaw (LGPL 2.1 or CDDL 1.0). Nothing of it may move into Latent's own code, and nothing of Latent belongs into it. Its texts of licenses and names of authors have to stay.
- `vendor/wgpu-core` has one change, which `vendor/README.md` explains. Change nothing else there, and remove it once `eframe` uses wgpu 31.
- `samples/` and `out/` are not committed.
