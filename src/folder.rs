//! The photos next to the open one, and their thumbnails.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use image::{DynamicImage, RgbaImage};

use crate::{
    crop::Projection,
    display::Display,
    edits::{Edits, Grain, Lens, Style, Vignette},
    embedded,
    library::{self, Stamped, saved_edits},
    look::{self, Look},
    mask::Weights,
    raw::{self, ColorParams, Flips, RawFile},
    shelf,
    thumbs::{Source, Store},
    versions,
};

/// Thumbnails are mostly disk reads; more threads than this only makes a hard drive seek more.
const WORKERS: usize = 4;
const THUMBNAIL_EDGE: u32 = 256;
/// How many thumbnails stay in memory, about 0.17 MB each. More only if more are on the screen.
const KEEP: usize = 400;
/// So that it isn't necessary to look for old ones with every new one.
const SPARE: usize = 50;

/// The file name, for showing. Like `DSC1.ARW (2)` for the second version of a photo.
pub fn name(path: &Path) -> String {
    let name = |path: &Path| path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    match versions::number(path) {
        Some(number) => format!("{} ({number})", name(&versions::file(path))),
        None => name(path),
    }
}

pub fn is_photo(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["jpg", "jpeg", "png"]
            .iter()
            .any(|p| e.eq_ignore_ascii_case(p))
            || rawler::decoders::supported_extensions()
                .iter()
                .any(|r| e.eq_ignore_ascii_case(r))
    })
}

#[derive(Default, PartialEq)]
pub struct Listing {
    /// In the order people expect: `DSC9` before `DSC10`.
    pub photos: Vec<PathBuf>,
    /// Those with saved edits or a rating.
    pub saved: Vec<Stamped>,
}

/// All photos in `dir`. Asks for nothing but the list of files, which is fast in big folders too.
pub fn list(dir: &Path) -> Listing {
    let mut listing = Listing::default();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if let Some(photo) = library::photo_of(&path) {
            let changed = entry.metadata().and_then(|about| about.modified());
            if let Ok(changed) = changed
                && is_photo(&versions::file(&photo))
            {
                listing.saved.push((photo, changed));
            }
        } else if is_photo(&path)
            && entry
                .file_type()
                .is_ok_and(|kind| kind.is_file() || kind.is_symlink() && path.is_file())
        {
            listing.photos.push(path);
        }
    }
    let versions = listing.saved.iter().map(|(path, _)| path).filter(|path| versions::number(path).is_some());
    let versions: Vec<_> = versions.cloned().collect();
    if !versions.is_empty() {
        let photos: HashSet<PathBuf> = listing.photos.iter().cloned().collect();
        listing.photos.extend(versions.into_iter().filter(|path| photos.contains(&*versions::file(path))));
    }
    listing.photos.sort_by(|a, b| {
        natural_order(
            &a.file_name().unwrap_or_default().to_string_lossy(),
            &b.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
    listing
}

pub(crate) fn natural_order(a: &str, b: &str) -> Ordering {
    fn number(s: &str) -> (&str, &str) {
        let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        (s[..end].trim_start_matches('0'), &s[end..])
    }
    let (mut x, mut y) = (a, b);
    loop {
        let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) else {
            // One is a prefix of the other, or they differ only in case or leading zeros.
            return x.len().cmp(&y.len()).then_with(|| a.cmp(b));
        };
        let order = if c.is_ascii_digit() && d.is_ascii_digit() {
            let ((m, rest_x), (n, rest_y)) = (number(x), number(y));
            (x, y) = (rest_x, rest_y);
            m.len().cmp(&n.len()).then_with(|| m.cmp(n))
        } else {
            (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]);
            c.to_lowercase().cmp(d.to_lowercase())
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Loads thumbnails in the background. The window says every frame which ones it needs, so
/// scrolling quickly through a big folder never leaves a queue of thumbnails nobody looks at.
pub struct Thumbnails {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    rx: Receiver<Made>,
    loaded: HashMap<PathBuf, Thumbnail>,
    /// Counts the frames.
    now: u64,
}

struct Thumbnail {
    /// `None`: there is no preview to show for this file.
    texture: Option<TextureHandle>,
    /// What it was made with. `None` is the camera's picture.
    edits: Option<Box<Edits>>,
    /// The last frame it was wanted in.
    used: u64,
    /// It was up to date at this state of the library.
    checked: Option<u64>,
}

/// How a thumbnail should look.
pub enum Wanted {
    /// Like the camera's picture without edits.
    With(Option<Edits>),
    /// As the file of the photo says, which isn't in memory. The thread that makes the thumbnail reads it.
    AsSaved,
}

struct Order {
    path: PathBuf,
    look: Wanted,
    /// The state of the library it is for.
    changes: u64,
    /// What the thumbnail that is there was made with.
    old: Option<Option<Box<Edits>>>,
}

/// From the background: a thumbnail, or `None` if the old one is right at this state of the library.
type Made = (PathBuf, u64, Option<Thumbnail>);

#[derive(Default)]
struct Queue {
    /// Most wanted last.
    wanted: Vec<Order>,
    active: HashSet<PathBuf>,
    /// The monitor they are for.
    display: Option<Arc<Display>>,
    store: Option<Arc<Store>>,
    closed: bool,
}

impl Thumbnails {
    pub fn new(ctx: &egui::Context) -> Self {
        let shared = Arc::<(Mutex<Queue>, Condvar)>::default();
        let (tx, rx) = channel();
        for _ in 0..WORKERS {
            let (shared, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
            thread::spawn(move || work(&shared, &tx, &ctx));
        }
        Self {
            shared,
            rx,
            loaded: HashMap::new(),
            now: 0,
        }
    }

    /// Forget everything, for when another folder opens.
    pub fn clear(&mut self) {
        self.loaded.clear();
    }

    /// Make them again for this monitor.
    pub fn set_display(&mut self, display: Option<Arc<Display>>) {
        self.shared.0.lock().unwrap().display = display;
        self.loaded.clear();
    }

    /// Where those of the library are kept.
    pub fn set_store(&mut self, store: Arc<Store>) {
        self.shared.0.lock().unwrap().store = Some(store);
    }

    /// Outer `None` while loading, inner `None` if there is nothing to show.
    pub fn get(&self, path: &Path) -> Option<Option<&TextureHandle>> {
        self.loaded
            .get(path)
            .map(|thumbnail| thumbnail.texture.as_ref())
    }

    /// Replace the to-do list with whichever of `visible` are missing or show other edits than
    /// these. The old thumbnail stays until the new one is done. `edits` is only asked if they may
    /// be others than the last time, because `changes` is.
    pub fn request<'a>(
        &mut self,
        visible: impl DoubleEndedIterator<Item = &'a PathBuf>,
        changes: u64,
        mut edits: impl FnMut(&PathBuf) -> Wanted,
    ) {
        self.now += 1;
        let now = self.now;
        let shared = self.shared.clone();
        let (queue, wake) = &*shared;
        let mut queue = queue.lock().unwrap();
        // While holding the lock: a worker sends first and says then that it is done. One that finishes in
        // between would be neither here nor active, and be made again.
        for (path, changes, new) in self.rx.try_iter() {
            if let Some(new) = new {
                self.loaded.insert(path, Thumbnail { used: now, ..new });
            } else if let Some(old) = self.loaded.get_mut(&path) {
                old.checked = Some(changes);
            }
        }
        let mut wanted = Vec::new();
        for path in visible.rev() {
            let mut loaded = self.loaded.get_mut(path);
            if let Some(loaded) = &mut loaded {
                loaded.used = now;
                if loaded.checked == Some(changes) {
                    continue;
                }
            }
            let look = match edits(path) {
                Wanted::With(edits) => Wanted::With(edits.and_then(|edits| visible_edits(&edits))),
                Wanted::AsSaved => Wanted::AsSaved,
            };
            if let (Some(loaded), Wanted::With(edits)) = (&mut loaded, &look)
                && loaded.edits.as_deref() == edits.as_ref()
            {
                loaded.checked = Some(changes);
            } else if !queue.active.contains(path) {
                let old = loaded.map(|loaded| loaded.edits.clone());
                wanted.push(Order { path: path.clone(), look, changes, old });
            }
        }
        queue.wanted = wanted;
        if !queue.wanted.is_empty() {
            wake.notify_all();
        }
        drop(queue);
        self.forget_some();
    }

    /// Those that weren't seen for the longest time go first, and never one that is on the screen.
    fn forget_some(&mut self) {
        if self.loaded.len() < KEEP + SPARE {
            return;
        }
        let old = self.loaded.iter().filter(|(_, thumbnail)| thumbnail.used < self.now);
        let mut old: Vec<_> = old.map(|(path, thumbnail)| (thumbnail.used, path.clone())).collect();
        old.sort_unstable();
        for (_, path) in old.into_iter().take(self.loaded.len() - KEEP) {
            self.loaded.remove(&path);
        }
    }

    /// Everything that was requested is there.
    pub fn is_done(&self) -> bool {
        let queue = self.shared.0.lock().unwrap();
        queue.wanted.is_empty() && queue.active.is_empty()
    }
}

/// Without what can't be seen in a thumbnail or isn't worth imitating. `None` if nothing is left.
fn visible_edits(edits: &Edits) -> Option<Edits> {
    let edits = Edits {
        sharpness: 0.0,
        sharpening: Default::default(),
        noise: 0.0,
        color_noise: 0.0,
        ai_denoise: 0.0,
        plain_regions: false,
        plain_sharpness: false,
        plain_color: false,
        fixed_basics: false,
        clarity: 0.0,
        texture: 0.0,
        grain: Grain::default(),
        vignette: Vignette::default(),
        style: Style { film: edits.style.film.colors(), ..edits.style },
        defringe: Default::default(),
        // The camera has corrected its picture already.
        lens: Lens::default(),
        ..edits.clone()
    };
    (edits != Edits::default()).then_some(edits)
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap().closed = true;
        self.shared.1.notify_all();
    }
}

fn work(
    (queue, wake): &(Mutex<Queue>, Condvar),
    tx: &Sender<Made>,
    ctx: &egui::Context,
) {
    loop {
        let (Order { path, look, changes, old }, display, store) = {
            let mut queue = wake
                .wait_while(queue.lock().unwrap(), |q| q.wanted.is_empty() && !q.closed)
                .unwrap();
            if queue.closed {
                return;
            }
            let Some(order) = queue.wanted.pop() else {
                continue;
            };
            queue.active.insert(order.path.clone());
            (order, queue.display.clone(), queue.store.clone())
        };
        let is_saved = matches!(look, Wanted::AsSaved);
        let edits = match look {
            Wanted::With(edits) => edits,
            Wanted::AsSaved => saved_edits(&path).ok().and_then(|edits| visible_edits(&edits)),
        };
        let edits = edits.map(Box::new);
        if is_saved && old.as_ref() == Some(&edits) {
            let _ = tx.send((path.clone(), changes, None));
            queue.lock().unwrap().active.remove(&path);
            ctx.request_repaint();
            continue;
        }
        let texture = thumbnail(&path, edits.as_deref(), display.as_deref(), store.as_deref())
            .map(|image| ctx.load_texture(path.to_string_lossy(), image, TextureOptions::LINEAR));
        let new = Thumbnail { texture, edits, used: 0, checked: is_saved.then_some(changes) };
        let _ = tx.send((path.clone(), changes, Some(new)));
        queue.lock().unwrap().active.remove(&path);
        ctx.request_repaint();
    }
}

fn thumbnail(path: &Path, edits: Option<&Edits>, display: Option<&Display>, store: Option<&Store>) -> Option<ColorImage> {
    let source = versions::file(path).metadata().ok().map(|about| Source::new(&about, edits));
    let mut small = match store.and_then(|store| store.load(path, source)) {
        Some(kept) => DynamicImage::from(kept).into_rgba8(),
        None => {
            let new = make_thumbnail(path, edits)?;
            // Without corners that are empty, because a JPEG can't have them.
            if let (Some(store), Some(source), true) = (store, source, new.pixels().all(|pixel| pixel.0[3] == 255)) {
                store.save(path, source, &DynamicImage::from(new.clone()).into_rgb8());
            }
            new
        }
    };
    if let Some(display) = display {
        for pixel in small.pixels_mut() {
            let [r, g, b, _] = pixel.0.map(|v| v as f32 / 255.0);
            pixel.0[..3].copy_from_slice(&display.show([r, g, b]).map(|v| (v * 255.0).round() as u8));
        }
    }
    let size = [small.width() as usize, small.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, &small))
}

fn make_thumbnail(path: &Path, edits: Option<&Edits>) -> Option<RgbaImage> {
    // First, because it opens most raws only once. It knows them by their content.
    let picture = embedded::read(path);
    let ordinary = if picture.is_none() { raw::open_picture(path) } else { None };
    let (image, color) = match ordinary {
        Some(picture) => (picture.ok()?, ColorParams::PICTURE),
        None => {
            let light = edits.map(|edits| edits.light).filter(|light| light.is_known());
            let file = if picture.is_none() || light.is_some() { Some(RawFile::open(path).ok()?) } else { None };
            // The camera's picture already has its white balance.
            let shift = light.and_then(|light| {
                let color = file.as_ref()?.color().ok()?;
                let wanted = look::balance(&color, light);
                let gains: [f32; 4] = std::array::from_fn(|i| wanted[i] / color.wb[i]);
                let min = gains.into_iter().fold(f32::INFINITY, f32::min);
                Some(gains.map(|gain| gain / min))
            });
            let sensor = ColorParams {
                wb: shift.unwrap_or([1.0; 4]),
                scene_linear: true,
                ..ColorParams::PICTURE
            };
            (picture.or_else(|| file?.preview())?, sensor)
        }
    };
    Some(match edits {
        None => image.thumbnail(THUMBNAIL_EDGE, THUMBNAIL_EDGE).into_rgba8(),
        Some(edits) => edited(&image, &color, edits),
    })
}

/// A small picture of roughly what `edits` do to a photo. Developing the raw would take a hundred
/// times as long. Instead this takes the camera's picture for one with the default settings, works
/// out the light it would come from, and develops that. Exact for JPEGs, close for raws. Profiles
/// made for one camera do nothing here, because they need the colors of its sensor.
fn edited(image: &DynamicImage, color: &ColorParams, edits: &Edits) -> RgbaImage {
    let size = [image.width() as f32, image.height() as f32];
    let crop = edits.crop.fitted(size);
    let output = crop.output_size(size).map(|v| v as f32);
    let scale = (THUMBNAIL_EDGE as f32 / output[0].max(output[1])).min(1.0);
    let [width, height] = output.map(|v| ((v * scale).round() as u32).max(1));
    let shrunk = size.map(|v| ((v * scale).round() as u32).max(1));
    let photo = image.thumbnail_exact(shrunk[0], shrunk[1]).into_rgb8();

    let as_shot = ColorParams { wb: [1.0; 4], ..*color };
    let default = Look::new(&as_shot, &Edits::default());
    let lights: Vec<f32> = (0..=255)
        .map(|v| light(&default, v as f32 / 255.0))
        .collect();
    // Not through what the shelf keeps, which is for the open photo.
    // The camera has thrown away already what could be recovered. Highlights and shadows look at each pixel by
    // itself here, which is close enough for something this small.
    let edits = &Edits { clip_highlights: true, ..edits.clone() };
    let look = Look::with(color, edits, shelf::read_look, shelf::read_lut);
    let place = Projection::from_corners(|p| crop.to_photo(size, p));
    // The camera's picture is about what the default settings make of the raw.
    let masks = Weights::new(&edits.masks, shrunk, Flips::default(), || photo.clone());
    RgbaImage::from_fn(width, height, |x, y| {
        let at = place.apply([
            (x as f32 + 0.5) / width as f32,
            (y as f32 + 0.5) / height as f32,
        ]);
        let [r, g, b] = blended(&photo, at).map(|v| {
            let below = (v as usize).min(254);
            lights[below] + (lights[below + 1] - lights[below]) * (v - below as f32)
        });
        let on_grid = |i: usize| ((at[i] * shrunk[i] as f32).max(0.0) as u32).min(shrunk[i] - 1);
        let [r, g, b] = look
            .to_srgb_with([r, g, b, 0.0], &masks.at(on_grid(0), on_grid(1)))
            .map(|v| (v * 255.0).round() as u8);
        image::Rgba([r, g, b, 255])
    })
}

/// The gray light that `look` shows as `shown`.
fn light(look: &Look, shown: f32) -> f32 {
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..24 {
        let middle = (low + high) / 2.0;
        if look.to_srgb([middle, middle, middle, 0.0])[1] < shown {
            low = middle;
        } else {
            high = middle;
        }
    }
    (low + high) / 2.0
}

/// The color at a place between pixels, from 0 to 255. `at` is in units of the image.
fn blended(image: &image::RgbImage, at: [f32; 2]) -> [f32; 3] {
    let last = [image.width() - 1, image.height() - 1];
    let at: [f32; 2] =
        std::array::from_fn(|i| (at[i] * (last[i] + 1) as f32 - 0.5).clamp(0.0, last[i] as f32));
    let [x, y] = at.map(|v| v as u32);
    let [across, down] = [at[0].fract(), at[1].fract()];
    let pixel = |dx: u32, dy: u32| {
        image
            .get_pixel((x + dx).min(last[0]), (y + dy).min(last[1]))
            .0
    };
    let corners = [pixel(0, 0), pixel(1, 0), pixel(0, 1), pixel(1, 1)];
    std::array::from_fn(|c| {
        let [a, b, d, e] = corners.map(|corner| corner[c] as f32);
        let (top, bottom) = (a + (b - a) * across, d + (e - d) * across);
        top + (bottom - top) * down
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_sort_by_value_and_case_is_ignored() {
        let mut names = [
            "DSC10.ARW",
            "dsc9.arw",
            "DSC009.ARW",
            "DSC1.ARW",
            "a.jpg",
            "DSC10b.ARW",
        ];
        names.sort_by(|a, b| natural_order(a, b));
        assert_eq!(
            names,
            [
                "a.jpg",
                "DSC1.ARW",
                "DSC009.ARW",
                "dsc9.arw",
                "DSC10.ARW",
                "DSC10b.ARW"
            ]
        );
    }

    #[test]
    fn lists_photos_only() {
        let dir = std::env::temp_dir().join(format!("latent-folder-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub.arw")).unwrap();
        for name in [
            "b.ARW",
            "a.jpg",
            "a.jpg.latent",
            "notes.txt",
            "notes.txt.latent",
            "none",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let found = list(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.photos, [dir.join("a.jpg"), dir.join("b.ARW")]);
        let saved: Vec<_> = found.saved.into_iter().map(|(photo, _)| photo).collect();
        assert_eq!(saved, [dir.join("a.jpg")]);
    }

    #[test]
    fn unreadable_files_get_an_empty_thumbnail_instead_of_loading_forever() {
        let path = std::env::temp_dir().join(format!("latent-thumb-{}.arw", std::process::id()));
        std::fs::write(&path, b"not a photo").unwrap();
        let mut thumbs = Thumbnails::new(&egui::Context::default());
        let start = std::time::Instant::now();
        while thumbs.get(&path).is_none() && start.elapsed().as_secs() < 5 {
            thumbs.request([&path].into_iter(), 0, |_| Wanted::With(None));
            thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(thumbs.get(&path), Some(None)));
    }

    #[test]
    fn only_so_many_thumbnails_stay_in_memory() {
        let mut thumbs = Thumbnails::new(&egui::Context::default());
        let paths: Vec<PathBuf> = (0..KEEP * 3).map(|i| format!("no such folder/{i}.jpg").into()).collect();
        for seen in paths.chunks(100) {
            while !seen.iter().all(|path| thumbs.get(path).is_some()) {
                thumbs.request(seen.iter(), 0, |_| Wanted::With(None));
                thread::yield_now();
            }
            assert!(thumbs.loaded.len() < KEEP + SPARE + seen.len(), "{}", thumbs.loaded.len());
        }
        assert!(thumbs.get(&paths[0]).is_none());
        // What is on the screen stays, however much that is.
        while !paths.iter().all(|path| thumbs.get(path).is_some()) {
            thumbs.request(paths.iter(), 0, |_| Wanted::With(None));
            thread::yield_now();
        }
        thumbs.request(paths[..3].iter(), 0, |_| Wanted::With(None));
        assert_eq!(thumbs.loaded.len(), KEEP);
        assert!(paths[..3].iter().all(|path| thumbs.get(path).is_some()));
    }

    #[test]
    fn edits_are_only_looked_up_when_something_changed() {
        let mut thumbs = Thumbnails::new(&egui::Context::default());
        let path = PathBuf::from("no such folder/a.jpg");
        while !thumbs.loaded.get(&path).is_some_and(|loaded| loaded.checked == Some(1)) {
            thumbs.request([&path].into_iter(), 1, |_| Wanted::With(None));
            thread::yield_now();
        }
        thumbs.request([&path].into_iter(), 1, |_| panic!("nothing has changed"));
        let mut asked = 0;
        let edits = Edits { exposure: 1.0, ..Default::default() };
        thumbs.request([&path].into_iter(), 2, |_| {
            asked += 1;
            Wanted::With(Some(edits.clone()))
        });
        assert_eq!(asked, 1);
        assert!(!thumbs.is_done() || !thumbs.rx.try_iter().next().is_none());
    }

    fn sensor() -> ColorParams {
        ColorParams {
            scene_linear: true,
            ..ColorParams::PICTURE
        }
    }

    #[test]
    fn edits_that_are_not_in_memory_are_read_in_the_background() {
        let folder = std::env::temp_dir().join(format!("latent-saved-look-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("a.png");
        RgbaImage::from_pixel(30, 20, image::Rgba([90, 90, 90, 255])).save(&path).unwrap();
        let mut thumbs = Thumbnails::new(&egui::Context::default());
        let save = |exposure| {
            let mut library = crate::library::Library::default();
            library.photo(&path).edits.exposure = exposure;
            library.photo(&path).commit(&path).unwrap();
        };
        let made_with = |thumbs: &mut Thumbnails, changes| {
            let start = std::time::Instant::now();
            loop {
                thumbs.request([&path].into_iter(), changes, |_| Wanted::AsSaved);
                if let Some(loaded) = thumbs.loaded.get(&path).filter(|loaded| loaded.checked == Some(changes)) {
                    return (loaded.edits.as_ref().unwrap().exposure, loaded.texture.as_ref().unwrap().id());
                }
                assert!(start.elapsed().as_secs() < 10);
                thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        save(1.0);
        let first = made_with(&mut thumbs, 1);
        assert_eq!(first.0, 1.0);
        assert_eq!(made_with(&mut thumbs, 2), first, "nothing is made again");
        save(2.0);
        assert_eq!(made_with(&mut thumbs, 3).0, 2.0);
        drop(thumbs);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn edits_show_up_in_thumbnails() {
        // Red on the left, gray on the right.
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_fn(600, 400, |x, _| {
            image::Rgb(if x < 300 { [180, 60, 60] } else { [120; 3] })
        }));
        for color in [ColorParams::PICTURE, sensor()] {
            let same = edited(&image, &color, &Edits::default());
            assert_eq!(same.dimensions(), (256, 171));
            for (x, expected) in [(20, [180, 60, 60]), (230, [120; 3])] {
                let shown = same.get_pixel(x, 80).0;
                let close = (0..3).all(|c| shown[c].abs_diff(expected[c]) <= 1);
                assert!(close, "{shown:?} instead of {expected:?}");
            }
            let mut edits = Edits {
                exposure: 1.0,
                saturation: -100.0,
                ..Default::default()
            };
            edits.crop.rect = [0.5, 0.0, 1.0, 1.0];
            edits.crop.turns = 0;
            let changed = edited(&image, &color, &edits);
            assert_eq!(changed.dimensions(), (192, 256));
            let shown = changed.get_pixel(5, 80).0;
            assert!(shown[0] > 140 && shown[0] == shown[1], "{shown:?}");
            edits.crop = crate::crop::Crop {
                turns: 1,
                ..Default::default()
            };
            // Turned clockwise, the left side is at the top.
            let turned = edited(
                &image,
                &color,
                &Edits {
                    crop: edits.crop,
                    ..Default::default()
                },
            );
            assert_eq!(turned.dimensions(), (171, 256));
            assert!(turned.get_pixel(80, 20).0[0] > 170 && turned.get_pixel(80, 230).0[0] < 130);
        }
    }

    #[test]
    fn masks_by_brightness_show_up_in_thumbnails() {
        use crate::mask::{Brightness, How, Mask, Masks, Part, Shape};
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_fn(600, 400, |x, _| {
            image::Rgb([if x < 300 { 190 } else { 60 }; 3])
        }));
        let range = Brightness { from: 60.0, to: 100.0, soft_below: 10.0, soft_above: 0.0 };
        let part = Part { how: How::Add, inverted: false, shape: Shape::Brightness(range) };
        let mut mask = Mask { parts: vec![part], ..Default::default() };
        mask.adjust.exposure = -2.0;
        let edits = Edits { masks: Masks::new(vec![mask]), ..Default::default() };
        for color in [ColorParams::PICTURE, sensor()] {
            let shown = edited(&image, &color, &edits);
            assert!(shown.get_pixel(40, 80).0[1] < 120);
            assert!(shown.get_pixel(220, 80).0[1].abs_diff(60) <= 1);
        }
    }

    #[test]
    fn thumbnails_are_made_again_when_the_edits_change() {
        let path = std::env::temp_dir().join(format!("latent-again-{}.png", std::process::id()));
        image::RgbImage::from_pixel(90, 60, image::Rgb([90; 3]))
            .save(&path)
            .unwrap();
        let mut thumbs = Thumbnails::new(&egui::Context::default());
        let mut changes = 0;
        let mut size = |edits: Option<Edits>| {
            changes += 1;
            let start = std::time::Instant::now();
            loop {
                thumbs.request([&path].into_iter(), changes, |_| Wanted::With(edits.clone()));
                if thumbs.is_done() || start.elapsed().as_secs() > 5 {
                    thumbs.request([&path].into_iter(), changes, |_| Wanted::With(edits.clone()));
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(5));
            }
            let texture = thumbs.get(&path).unwrap().unwrap();
            (texture.resolution(), texture.id())
        };
        let (before, id) = size(None);
        assert_eq!(before, [256, 171]);
        let sharper = Edits {
            sharpness: 50.0,
            ..Default::default()
        };
        assert_eq!(
            size(Some(sharper)).1,
            id,
            "looks the same, so nothing to do"
        );
        let mut turned = Edits::default();
        turned.crop.turns = 1;
        assert_eq!(size(Some(turned)).0, [60, 90]);
        assert_eq!(size(None).0, [256, 171]);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn edits_too_small_to_see_keep_the_picture_of_the_camera() {
        assert_eq!(visible_edits(&Edits::default()), None);
        let grainy = Edits {
            noise: 50.0,
            clarity: 20.0,
            ..Default::default()
        };
        assert_eq!(visible_edits(&grainy), None);
    }
}
