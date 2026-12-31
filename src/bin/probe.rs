//! Headless check: `probe [--out DIR] [--export DIR] [--auto] [--edits JSON] FILE_OR_DIR...` opens every file the
//! way the viewer does and prints timings. `--out` writes small PNGs, `--export` full JPEGs through
//! the graphics card (or what `--format`, `--size`, `--sharpen`, `--quality` and `--max-kb` ask for), and `--auto` applies the automatic settings to both. `--edits` takes other
//! settings, written like in a `.latent` file, and `--preset` a Lightroom preset. `--lightroom` takes
//! what Lightroom knows about each file, and `--settings XMP ORIENTATION` one of its settings files.
//! `--batch DIR` exports all files the way the app does, several at a time, and prints how long it took.
//! `--lens` prints what is known about the lens of each photo.
//! `--hdr` merges all files into one new raw next to them, and `--panorama` puts them next to each other in one.
//! `--flat`, `--cylinder` and `--sphere` choose its shape.
//! `--films` writes each photo to `--out` with every film, next to each other.
//! `--straighten` prints how each photo has to be turned to be level, and how sure that is.
//! `--select sky` or `--select LEFT,TOP,RIGHT,BOTTOM` (0 to 1) writes the photo to `--out` with what is
//! found without AI in red. `--looks` checks all profiles, presets and LUTs on this computer instead. Exits nonzero if any file fails.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Instant,
};

use rayon::prelude::*;

use latent::{
    auto::Proxy,
    batch::{self, To},
    export,
    fringes::Fringes,
    gpu::Gpu,
    edits::{Lens, Name, Style},
    film,
    lens::{CAMERA, Table},
    lensfun,
    merge,
    look::Edits,
    open,
    panorama,
    raw::{self, Negative, RawFile, develop, open_picture},
    select::{self, Hint},
    lightroom::{self, Lightroom},
    settings, space,
    shelf::{self, Item, Kind},
    stitch::Shape,
    straighten,
};

/// `--looks`: finds all profiles, presets and LUTs and tries to read each of them.
fn check_looks() -> ExitCode {
    let start = Instant::now();
    let items = shelf::items();
    println!("found {} files in {}ms", items.len(), start.elapsed().as_millis());
    let start = Instant::now();
    let check = |item: &Item| match item.kind {
        Kind::Profile => shelf::look(item.key).err(),
        Kind::Lut => shelf::lut(item.key).err(),
        Kind::Film => None,
        Kind::Preset => {
            let text = std::fs::read(item.key.get()).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            let applied = settings::apply_preset(&text, &mut Edits::default());
            applied.is_none().then(|| "not a preset".to_owned())
        }
    };
    let (mut failed, mut of_kind) = (0, [0; 3]);
    for item in items.iter() {
        of_kind[item.kind as usize] += 1;
        if let Some(why) = check(item) {
            failed += 1;
            println!("{} / {}: {why}", item.group, item.name);
        }
    }
    let [profiles, presets, luts] = of_kind;
    println!("{profiles} profiles, {presets} presets, {luts} LUTs, {failed} failed");
    println!("read all in {}ms", start.elapsed().as_millis());
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `--hdr` and `--panorama`: one photo of several.
fn check_merge(files: &[PathBuf], panorama: Option<Option<Shape>>) -> ExitCode {
    let start = Instant::now();
    let (stop, progress) = (AtomicBool::new(false), |done: f32| println!("{:>4.0}% {:>6}ms", done * 100.0, start.elapsed().as_millis()));
    let result = match panorama {
        Some(shape) => panorama::merge(files, shape, &stop, &progress),
        None => merge::hdr(files, &stop, &progress),
    };
    match result {
        Ok(Some(merged)) => {
            let moved = if merged.moved { ", something moved" } else { "" };
            println!("{}{moved}", merged.path.display());
            println!("{}", serde_json::to_string(&merged.edits).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::FAILURE,
        Err(e) => {
            println!("FAILED: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// `--straighten`: the angle that makes each photo level.
fn check_level(files: &[PathBuf]) -> ExitCode {
    let gpu = Gpu::headless().expect("a graphics card");
    let mut failed = 0;
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let start = Instant::now();
        let result = straighten::of_file(&gpu, path, 0);
        let ms = start.elapsed().as_millis();
        match result {
            Ok((level, _)) => {
                let use_it = if level.answer().is_some() { "" } else { "  not sure enough" };
                let (angle, sure) = (level.angle, level.sure * 100.0);
                let (lean, upright) = (level.lean, level.sure_upright * 100.0);
                println!("{name:<50} {angle:>6.2} degrees  {sure:>3.0}% sure  lean {lean:>5.2} {upright:>3.0}% sure  {ms:>4}ms{use_it}");
            }
            Err(e) => {
                failed += 1;
                println!("{name:<50} FAILED: {e:#}");
            }
        }
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `--batch`: exports all photos the way the app does, and tells how long that took.
fn check_batch(files: &[PathBuf], to: &Path, edits: &Edits, options: &export::Options) -> ExitCode {
    std::fs::create_dir_all(to).expect("create output directory");
    let gpu = Gpu::headless().expect("a graphics card");
    let photos: Vec<_> = files.iter().map(|path| (path.clone(), Some(edits.clone()))).collect();
    let failed = AtomicUsize::new(0);
    let start = Instant::now();
    batch::export(&gpu, &photos, &To::Folder(to.to_owned()), options, &AtomicBool::new(false), &|result| {
        if let Err(failure) = result {
            failed.fetch_add(1, Ordering::Relaxed);
            println!("{}: {}", failure.name, failure.why);
        }
    });
    let failed = failed.into_inner();
    println!("{} photos, {failed} failed, {:.2}s", files.len(), start.elapsed().as_secs_f32());
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `--time`: how long each step of opening a photo takes, the best of three. Then how long it takes
/// in the app until there is something to see, and until the photo is finished.
fn check_time(files: &[PathBuf]) -> ExitCode {
    let gpu = &Gpu::headless().expect("a graphics card");
    println!("{:<44} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}", "file (ms)", "open", "preview", "decode", "develop", "first", "all");
    let mut failed = 0;
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let run = || -> anyhow::Result<[f32; 6]> {
            let mut last = Instant::now();
            let mut lap = || {
                let ms = last.elapsed().as_secs_f32() * 1000.0;
                last = Instant::now();
                ms
            };
            let file = RawFile::open(path)?;
            let open = lap();
            if let Some(preview) = file.preview() {
                gpu.upload_picture(preview)?;
            }
            let preview = lap();
            let negative = Negative::new(file.decode()?)?;
            let decode = lap();
            let image = gpu.upload_raw(&negative)?;
            gpu.wait()?;
            let develop = lap();
            drop((image, negative, file));
            lap();
            // Like the app: the preview at the same time as everything else.
            let (first, all) = std::thread::scope(|scope| {
                let start = Instant::now();
                let ms = move || start.elapsed().as_secs_f32() * 1000.0;
                let preview = scope.spawn(move || {
                    let first = std::cell::Cell::new(None);
                    open::preview(gpu, path, &RawFile::open(path).ok()?, |_| first.set(Some(ms())));
                    first.get()
                });
                if let Some((_, image)) = open::develop(gpu, path, &|| true)? {
                    gpu.proxy(&image)?;
                }
                let first = preview.join().ok().flatten();
                anyhow::Ok((first, ms()))
            })?;
            Ok([open, preview, decode, develop, first.unwrap_or(all), all])
        };
        let mut best = [f32::INFINITY; 6];
        for _ in 0..3 {
            match run() {
                Ok(times) => (0..6).for_each(|i| best[i] = best[i].min(times[i])),
                Err(e) => {
                    failed += 1;
                    println!("{name:<44} FAILED: {e:#}");
                    break;
                }
            }
        }
        if best[5].is_finite() {
            println!("{name:<44} {}", best.map(|ms| format!("{ms:>7.0}")).join(" "));
        }
    }
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `--lens`: which lens each photo was taken with, and where the numbers to correct it come from.
fn check_lens(files: &[PathBuf]) -> ExitCode {
    let mut failed = 0;
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let lenses = match RawFile::open(path) {
            Ok(file) => file.lenses(),
            Err(e) => {
                failed += 1;
                println!("{name:<44} FAILED: {e:#}");
                continue;
            }
        };
        let negative = RawFile::open(path).and_then(|file| Negative::new(file.decode()?));
        let start = Instant::now();
        let fringes = negative.ok().and_then(|negative| Fringes::measure(&negative));
        let measured = start.elapsed().as_millis();
        let start = Instant::now();
        let profile = lenses.matching().map_or("no profile".into(), |found| found.file().to_owned());
        let ms = start.elapsed().as_millis();
        let start = Instant::now();
        let free = lensfun::Profile::find(&lenses.shot).map_or(String::new(), |found| found.file);
        let free_ms = start.elapsed().as_millis();
        let camera = if lenses.has_camera() { "camera and " } else { "" };
        let shot = &lenses.shot;
        println!(
            "{name:<44} {:?} {:?} {}mm ({}) f/{} {}m [{}]: {camera}{profile}  {ms}ms  {free} {free_ms}ms",
            shot.lens, shot.range, shot.focal, shot.focal_35, shot.aperture, shot.distance, shot.settings()
        );
        for source in [CAMERA, &profile, &free] {
            if source.is_empty() || (source == free && profile == free && source.as_ptr() != free.as_ptr()) {
                continue;
            }
            let wanted = Lens { profile: Name::new(source), ..Default::default() };
            let Some(table) = lenses.table(&wanted, [6000.0, 4000.0]) else { continue };
            let at = |r: f32| {
                let [red, green, blue, gain] = table.points[(r * Table::SCALE) as usize];
                format!("{green:.4} {:+.5} {:+.5} x{gain:.2}", red / green - 1.0, blue / green - 1.0)
            };
            let source = &source[..source.floor_char_boundary(7)];
            println!("    {source:<8} middle {}   half {}   corner {}", at(0.0), at(0.5), at(1.0));
        }
        if let Some(fringes) = fringes {
            let at = |r: f32| {
                let [red, blue] = fringes.at(r);
                format!("{:+.5} {:+.5}", red - 1.0, blue - 1.0)
            };
            let (middle, half, corner) = (at(0.0), at(0.5), at(1.0));
            println!("    colors in the photo: middle {middle}   half {half}   corner {corner}  {measured}ms");
        }
    }
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `--compare`: how far the average colors of 6 x 4 parts of the photo are from those in the camera's own picture,
/// of 255. Cameras choose their own brightness and contrast, so what all three channels share is told apart from
/// the tint. `--space "Adobe RGB"` is for cameras that were set to that.
fn check_colors(files: &[PathBuf], edits: &Edits, space: space::Space) -> ExitCode {
    const PARTS: [u32; 2] = [6, 4];
    println!("{:<44} {:>10} {:>9} {:>9}   {}", "file", "brightness", "tint", "worst", "tint of each part");
    let mut failed = 0;
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let run = || -> anyhow::Result<String> {
            let file = RawFile::open(path)?;
            let camera = file.preview().ok_or_else(|| anyhow::anyhow!("no picture from the camera"))?.into_rgb8();
            let own = develop(file.decode()?)?.render_in(1000, edits, space);
            anyhow::ensure!((camera.width() > camera.height()) == (own.width() > own.height()), "turned differently");
            let parts = |picture: &image::RgbImage| {
                let mut sums = [[0.0f64; 4]; (PARTS[0] * PARTS[1]) as usize];
                for (x, y, pixel) in picture.enumerate_pixels() {
                    let part = y * PARTS[1] / picture.height() * PARTS[0] + x * PARTS[0] / picture.width();
                    let sum = &mut sums[part as usize];
                    (0..3).for_each(|i| sum[i] += f64::from(pixel[i]));
                    sum[3] += 1.0;
                }
                sums.map(|sum| [0, 1, 2].map(|i| sum[i] / sum[3].max(1.0)))
            };
            let off = std::iter::zip(parts(&own), parts(&camera)).map(|(own, camera)| {
                let off = [0, 1, 2].map(|i| own[i] - camera[i]);
                let shared = off.iter().sum::<f64>() / 3.0;
                (shared, off.map(|v| (v - shared).abs()).into_iter().fold(0.0, f64::max))
            });
            let off: Vec<(f64, f64)> = off.collect();
            let average = |of: fn(&(f64, f64)) -> f64| off.iter().map(of).sum::<f64>() / off.len() as f64;
            let worst = off.iter().map(|part| part.1).fold(0.0, f64::max);
            let each: Vec<_> = off.iter().map(|part| format!("{:.0}", part.1)).collect();
            Ok(format!("{:>+10.1} {:>9.1} {worst:>9.1}   {}", average(|part| part.0), average(|part| part.1), each.join(" ")))
        };
        match run() {
            Ok(line) => println!("{name:<44} {line}"),
            Err(e) => {
                failed += 1;
                println!("{name:<44} FAILED: {e:#}");
            }
        }
    }
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `--select`: marks the sky, or what is in a box, in red.
fn check_select(files: &[PathBuf], area: Option<[f32; 4]>, out: Option<&Path>) -> ExitCode {
    let mut failed = 0;
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let run = || -> anyhow::Result<String> {
            let mut photo = match open_picture(path) {
                Some(picture) => {
                    let picture = picture?;
                    let is_large = picture.width().max(picture.height()) > 2048;
                    if is_large { picture.thumbnail(2048, 2048) } else { picture }.into_rgb8()
                }
                None => develop(RawFile::open(path)?.decode()?)?.render(2048, &Edits::default()),
            };
            let start = Instant::now();
            let weights = match area {
                Some(_) => select::object(&photo, &Hint { area, ..Default::default() }),
                None => select::sky(&photo),
            };
            let ms = start.elapsed().as_millis();
            let sum: u64 = weights.iter().flatten().map(|v| u64::from(*v)).sum();
            let share = sum as f64 / 2.55 / f64::from(photo.width() * photo.height());
            let is_there = weights.is_some();
            for (pixel, weight) in photo.pixels_mut().zip(weights.unwrap_or_default()) {
                let red = f32::from(weight) / 255.0 * 0.6;
                for (v, to) in pixel.0.iter_mut().zip([255.0, 0.0, 0.0]) {
                    *v = (f32::from(*v) * (1.0 - red) + to * red) as u8;
                }
            }
            if let Some(dir) = out {
                photo.save(dir.join(format!("{name}.png")))?;
            }
            let found = if is_there { format!("{share:.0}% of the photo") } else { "nothing".into() };
            Ok(format!("{ms:>4}ms  {found}"))
        };
        match run() {
            Ok(line) => println!("{name:<50} {line}"),
            Err(e) => {
                failed += 1;
                println!("{name:<50} FAILED: {e:#}");
            }
        }
    }
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `--films`: each photo without a film and with each of them, next to each other.
fn show_films(files: &[PathBuf], edits: &Edits, out: &Path) -> ExitCode {
    const ACROSS: u32 = 5;
    const EDGE: u32 = 480;
    let mut looks = vec![("No film", edits.clone())];
    for film in film::stocks() {
        let style = Style { profile: Name::new(&film.key()), ..edits.style };
        looks.push((&film.name, Edits { style, ..edits.clone() }));
    }
    for (i, row) in looks.chunks(ACROSS as usize).enumerate() {
        println!("row {}: {}", i + 1, row.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", "));
    }
    let mut failed = false;
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let run = || -> anyhow::Result<()> {
            let frame = develop(RawFile::open(path)?.decode()?)?;
            let pictures: Vec<_> = looks.par_iter().map(|(_, edits)| frame.render(EDGE, edits)).collect();
            let (w, h) = pictures[0].dimensions();
            let rows = (pictures.len() as u32).div_ceil(ACROSS);
            let mut sheet = image::RgbImage::new(ACROSS * (w + 6), rows * (h + 6));
            for (picture, i) in pictures.iter().zip(0..) {
                image::imageops::replace(&mut sheet, picture, (i % ACROSS * (w + 6)).into(), (i / ACROSS * (h + 6)).into());
            }
            Ok(sheet.save(out.join(format!("{name}.png")))?)
        };
        if let Err(e) = run() {
            failed = true;
            println!("{name}: FAILED: {e:#}");
        }
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn main() -> ExitCode {
    let (mut out, mut exports, mut auto) = (None, None, false);
    let (mut level, mut lens, mut time, mut hdr) = (false, false, false, false);
    let mut wide: Option<Option<Shape>> = None;
    let mut selecting = None;
    let mut films = false;
    let mut compare = false;
    let mut batch = None;
    let mut chosen = Edits::default();
    let mut options = export::Options::default();
    let mut files = Vec::new();
    let (mut settings, mut catalog, mut pictures) = (None, None, None);
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--out" {
            out = args.next().map(PathBuf::from);
            continue;
        }
        if arg == "--export" {
            exports = args.next().map(PathBuf::from);
            continue;
        }
        if arg == "--batch" {
            batch = args.next().map(PathBuf::from);
            continue;
        }
        if arg == "--format" {
            let name = args.next().unwrap_or_default();
            let name = name.to_string_lossy();
            let mut all = export::Format::ALL.into_iter();
            options.format = all
                .find(|format| format.name().eq_ignore_ascii_case(&name))
                .expect("--format jpeg, png or tiff");
            continue;
        }
        if arg == "--sharpen" {
            let name = args.next().unwrap_or_default();
            let name = name.to_string_lossy();
            let mut all = export::Sharpening::ALL.into_iter();
            options.sharpening = all
                .find(|sharpening| sharpening.name().eq_ignore_ascii_case(&name))
                .expect("--sharpen off, standard or strong");
            continue;
        }
        if arg == "--space" {
            let name = args.next().unwrap_or_default();
            let name = name.to_string_lossy();
            let mut all = space::Space::ALL.into_iter();
            options.space = all
                .find(|space| space.name().eq_ignore_ascii_case(&name))
                .expect("--space sRGB, \"Display P3\", \"Adobe RGB\" or \"ProPhoto RGB\"");
            continue;
        }
        if arg == "--size" || arg == "--max-kb" || arg == "--quality" {
            let number = args.next().and_then(|v| v.to_string_lossy().parse::<u32>().ok());
            let number = number.filter(|v| *v > 0).expect("a number after --size, --max-kb or --quality");
            match arg.to_str() {
                Some("--size") => options.long_edge = Some(number),
                Some("--max-kb") => options.max_kb = Some(number),
                _ => options.quality = number.min(100) as u8,
            }
            continue;
        }
        if arg == "--edits" {
            let json = args.next().unwrap_or_default();
            let json = json.to_string_lossy();
            chosen = serde_json::from_str(&json).expect("settings like {\"noise\": 50}");
            continue;
        }
        if arg == "--preset" {
            let path = args.next().unwrap_or_default();
            let text = std::fs::read_to_string(path).expect("an .xmp file");
            settings::apply_preset(&text, &mut chosen).expect("a Lightroom preset");
            continue;
        }
        if arg == "--settings" {
            let path = args.next().unwrap_or_default();
            let bytes = std::fs::read(&path).expect("a settings file");
            pictures = lightroom::pictures(path.as_ref());
            let orientation = args.next().and_then(|v| v.to_string_lossy().parse().ok());
            settings = Some((String::from_utf8_lossy(&bytes).into_owned(), orientation));
            continue;
        }
        if arg == "--lightroom" {
            let start = Instant::now();
            let found = Lightroom::find();
            println!("Lightroom has {} photos, {}ms", found.len(), start.elapsed().as_millis());
            catalog = Some(found);
            continue;
        }
        if arg == "--looks" {
            return check_looks();
        }
        if arg == "--time" {
            time = true;
            continue;
        }
        if arg == "--compare" {
            compare = true;
            continue;
        }
        if arg == "--lens" {
            lens = true;
            continue;
        }
        let shapes = [("--panorama", None), ("--flat", Some(Shape::Flat)), ("--cylinder", Some(Shape::Cylinder)), ("--sphere", Some(Shape::Sphere))];
        if let Some((_, shape)) = shapes.iter().find(|(name, _)| arg == *name) {
            wide = Some(shape.or(wide.flatten()));
            continue;
        }
        if arg == "--hdr" {
            hdr = true;
            continue;
        }
        if arg == "--straighten" {
            level = true;
            continue;
        }
        if arg == "--select" {
            let what = args.next().unwrap_or_default();
            let what = what.to_string_lossy();
            let numbers: Vec<f32> = what.split(',').filter_map(|v| v.parse().ok()).collect();
            let area: Option<[f32; 4]> = numbers.try_into().ok();
            assert!(what == "sky" || area.is_some(), "--select sky, or LEFT,TOP,RIGHT,BOTTOM");
            selecting = Some(area);
            continue;
        }
        if arg == "--films" {
            films = true;
            continue;
        }
        if arg == "--auto" {
            auto = true;
            continue;
        }
        let path = PathBuf::from(arg);
        match std::fs::read_dir(&path) {
            Ok(dir) => files.extend(dir.flatten().map(|e| e.path()).filter(|p| p.is_file())),
            Err(_) => files.push(path),
        }
    }
    files.sort();
    if files.is_empty() {
        eprintln!("usage: probe [--out DIR] [--export DIR [--format jpeg|png|tiff] [--size PX] [--sharpen off|standard|strong] [--quality 1-100 | --max-kb KB]] [--auto] [--edits JSON] FILE_OR_DIR...");
        return ExitCode::FAILURE;
    }
    let gpu = exports
        .as_ref()
        .map(|_| Gpu::headless().expect("a graphics card"));
    for dir in [&out, &exports].into_iter().flatten() {
        std::fs::create_dir_all(dir).expect("create output directory");
    }

    if std::env::var_os("RUST_BACKTRACE").is_none() {
        std::panic::set_hook(Box::new(|_| {})); // reported per file below
    }
    if let Some(to) = batch {
        return check_batch(&files, &to, &chosen, &options);
    }
    if hdr || wide.is_some() {
        return check_merge(&files, wide);
    }
    if level {
        return check_level(&files);
    }
    if time {
        return check_time(&files);
    }
    if lens {
        return check_lens(&files);
    }
    if compare {
        return check_colors(&files, &chosen, options.space);
    }
    if films {
        return show_films(&files, &chosen, out.as_deref().expect("--films needs --out DIR"));
    }
    if let Some(area) = selecting {
        return check_select(&files, area, out.as_deref());
    }
    println!(
        "{:<50} {:>11} {:>11} {:>7} {:>8}  camera",
        "file", "preview", "raw", "decode", "develop"
    );
    let mut failed = 0;
    for path in &files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let run = || -> anyhow::Result<String> {
            let ms = |t: Instant| t.elapsed().as_millis();
            let start = Instant::now();
            if let Some(picture) = open_picture(path) {
                let p = picture?;
                if let (Some(dir), Some(gpu)) = (&exports, &gpu) {
                    let to = dir.join(format!("{name}.{}", options.format.extensions()[0]));
                    export::export(gpu, &mut None, path, &chosen, &to, &options)?;
                }
                return Ok(format!(
                    "NOT RAW: a {}x{} picture, {}ms",
                    p.width(),
                    p.height(),
                    ms(start)
                ));
            }
            let file = RawFile::open(path)?;
            let preview = file.preview();
            let portrait = preview.as_ref().map(|p| p.height() > p.width());
            let preview = preview.map_or("none".into(), |p| {
                format!("{}px {}ms", p.width(), ms(start))
            });
            let start = Instant::now();
            let raw = file.decode()?;
            let decode = ms(start);
            let start = Instant::now();
            let frame = develop(raw)?;
            let develop = ms(start);
            let (w, h) = frame.orientation.display_size(frame.width, frame.height);
            anyhow::ensure!(
                portrait.is_none_or(|p| p == (h > w)),
                "the raw is turned differently from its preview"
            );
            let mut edits = chosen.clone();
            let mut notes = String::new();
            let import = match (&settings, &catalog) {
                (Some((text, orientation)), _) => {
                    lightroom::convert(text, *orientation, raw::shape(path)?, pictures.as_deref())
                }
                (_, Some(catalog)) => catalog.import(path)?,
                _ => None,
            };
            if let Some(import) = import {
                edits = import.edits.unwrap_or(edits);
                notes = format!("  {:?} without {:?}", import.mark, import.missing);
            }
            if auto {
                let start = Instant::now();
                let proxy = Proxy::from_raw(&frame);
                if let Some((temperature, tint)) = proxy.white_balance() {
                    (edits.temperature, edits.tint) = (temperature, tint);
                }
                edits = proxy.tone(&edits);
                notes = format!(
                    "  auto {}ms: temp {} tint {} exp {:.2} hi {} sh {} wh {} bl {}",
                    ms(start),
                    edits.temperature,
                    edits.tint,
                    edits.exposure,
                    edits.highlights,
                    edits.shadows,
                    edits.whites,
                    edits.blacks
                );
            }
            if let (Some(dir), Some(gpu)) = (&exports, &gpu) {
                let start = Instant::now();
                let to = dir.join(format!("{name}.{}", options.format.extensions()[0]));
                export::export(gpu, &mut None, path, &edits, &to, &options)?;
                notes += &format!("  exported in {}ms", ms(start));
            }
            if let Some(dir) = &out {
                frame
                    .render(1000, &edits)
                    .save(dir.join(format!("{name}.png")))?;
            }
            let size = format!("{}x{}", frame.width, frame.height);
            Ok(format!(
                "{preview:>11} {size:>11} {decode:>5}ms {develop:>6}ms  {}{notes}",
                frame.camera
            ))
        };
        match run() {
            Ok(line) => println!("{name:<50} {line}"),
            Err(e) => {
                failed += 1;
                println!("{name:<50} FAILED: {e:#}");
            }
        }
    }
    println!("{} of {} opened", files.len() - failed, files.len());
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
