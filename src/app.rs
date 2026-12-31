//! The window: opens files in the background, shows the best image so far, pans and zooms,
//! and ties the side panel, the crop screen, the filmstrip and exporting together.

use std::{
    collections::HashSet,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context as _, Result, anyhow};
use eframe::{
    egui::{self, Align2, Color32, CursorIcon, Key, Rect, Sense, Vec2, pos2, vec2},
    wgpu,
};
use rayon::prelude::*;

mod collection;
mod copying;
mod making;
mod sorting;
mod trashing;
mod window;

pub use window::window_size;

use collection::{Collection, SLICE};

use crate::{
    auto::{Histogram, Proxy},
    batch::{self, To},
    browser::{self, Browser},
    catalog::Catalog,
    compare::{self, Pinned},
    crop::{Crop, Perspective, Projection},
    controls::{self, Tool, cross},
    crash,
    crop_tool::{self, Ask, CropTool, Done},
    denoise::{Denoiser, Model},
    display::{self, Finder},
    edits::{Edits, Grain, Lens, Light, Name, PointColor, Style, Vignette},
    export::{self, Options},
    filmstrip::{self, Click, Filmstrip},
    folder,
    follow::{self, Choice, Job, News, Outcome, Seeing},
    gpu::{Gpu, GpuImage, Overlay, View},
    heal::Spots,
    heal_tool::{self, HealTool},
    icons::Icon,
    library::{self, Change, Flag, Library, Photo, Way},
    lightroom::{self, Import, Lightroom},
    look::White,
    mask::{self, Found, Mask, Masks, Picture, Pixels},
    mask_tool::{self, Follow, MaskAction, MaskTool, Placement},
    menu::{self, Command},
    merge::{self, Merged},
    models,
    newest::Newest,
    open,
    pages::{self, Answer, Page},
    panel::{self, Action, Ai, Balance},
    panorama,
    parts::{self, Difference, Part, Parts},
    preferences::{Kept, Place, Preferences},
    presets,
    raw::{self, ColorParams, Negative, RawFile},
    select_ai::{self, Seen},
    select_tool::{Names, Request, Status, Wish},
    shelf,
    sidebar,
    stitch::Shape,
    straighten::{self, Level},
    system,
    theme::{self, ACCENT, BRIGHT, CANVAS, LINE, MUTED, PANEL, RED},
    versions,
};

const STATUS_HEIGHT: f32 = 32.0;
/// Below the side panel, for what finishes a tool.
const FOOTER_HEIGHT: f32 = 48.0;
/// Around a photo that is shown as a whole.
const MARGIN: f32 = 14.0;
const NOTICE_TIME: Duration = Duration::from_secs(8);
/// Between looks at what is in the folder now.
const LIST_PAUSE: Duration = Duration::from_secs(3);
/// How long a photo has to be the current one in the grid before it is loaded.
const REST: Duration = Duration::from_millis(400);
/// Between attempts to save what couldn't be saved.
const SAVE_PAUSE: Duration = Duration::from_secs(15);

pub struct App {
    gpu: Gpu,
    tx: Sender<Message>,
    rx: Receiver<Message>,
    /// Number of the most recent open request. Loaders compare against it and quit when outdated.
    latest: Arc<AtomicU64>,
    loader: Newest,
    /// See [`Early`].
    early: Option<(PathBuf, Receiver<LoadEvent>)>,
    document: Option<Document>,
    /// The open photo isn't being loaded yet, because the user is still looking through the grid.
    /// Since when.
    unloaded: Option<Instant>,
    /// Photos in the folder of the open one.
    strip: Filmstrip,
    /// Shows all of them instead of the open one.
    grid: bool,
    collection: Collection,
    /// From a camera's card.
    copying: copying::Copying,
    /// When the folder was listed, and whether that is happening now.
    listed: Instant,
    listing: bool,
    sorting: sorting::Sorting,
    trashing: trashing::Trashing,
    /// The shape of the next panorama. `None` is what fits best.
    shape: Option<Shape>,
    library: Library,
    /// Photos that Paste, Export and ratings apply to. Empty means just the open one.
    selected: HashSet<PathBuf>,
    /// Where the keys started to select. The open photo is at the other end.
    anchor: Option<PathBuf>,
    /// Whether changes to the open one go to all selected photos.
    together: bool,
    /// All settings. What of them is pasted depends on `parts`.
    copied: Option<Edits>,
    /// A single mask, and the photo it is from.
    copied_mask: Option<(PathBuf, Mask)>,
    /// Something was pasted since the V key was pressed.
    pasted: bool,
    /// Chosen the last time.
    parts: Parts,
    options: Options,
    exports: Vec<export::Preset>,
    /// Where the last one went.
    export_folder: Option<PathBuf>,
    kept: Kept,
    /// Of the window.
    place: Place,
    /// Whether the user went to all photos or to one the last time.
    prefers_grid: Option<bool>,
    /// Of the side panel, as `controls` had them in the last frame.
    sections: controls::Sections,
    /// Finds the profile of the monitor. `None` where that isn't possible.
    monitor: Option<Finder>,
    match_monitor: bool,
    /// That were open lately.
    folders: Vec<PathBuf>,
    /// A dialog on top of everything.
    page: Option<Page>,
    /// Shows nothing but the photo.
    full_screen: bool,
    /// Whether the panels at the sides and the thumbnails are there.
    panels: bool,
    /// The graphics card and its driver, for bug reports.
    graphics: String,
    /// While cropping.
    crop_tool: Option<CropTool>,
    /// While working on masks.
    mask_tool: Option<MaskTool>,
    /// While healing.
    heal_tool: Option<HealTool>,
    /// The tool that was open with the photo before, until this one is ready for it.
    reopen: Option<Reopen>,
    hand: Option<Hand>,
    /// Spots are being replaced in the background.
    healing: bool,
    /// What could not be done for the photo with this request number, so that it isn't tried forever.
    not_healed: Option<(u64, Spots)>,
    selecting: Status,
    /// Stop the downloads of the models for noise reduction and for selecting.
    stops: [Arc<AtomicBool>; 2],
    /// What the AI saw in the photo with this request number. Kept while working on masks.
    seen: Option<(u64, Seen)>,
    browser: Browser,
    /// The dialog about a preset, and the group the last one was put into.
    preset: Option<presets::Dialog>,
    preset_group: String,
    /// Where the user's own presets are.
    looks: Option<PathBuf>,
    ai: Ai,
    /// The next click in the photo sets the white balance.
    picking_white: bool,
    /// The open photo is one, or while it is loading the one before it was.
    is_raw: bool,
    /// The next click in the photo adds its color to the point colors.
    picking_color: bool,
    /// Mark what is blown out or black.
    clipping: bool,
    /// Where the photo without adjustments ends and the finished one begins, as a share of the
    /// canvas. `None` shows only the finished one.
    split: Option<f32>,
    /// Stays on the left while the open photo is on the right.
    pinned: Option<Pinned>,
    /// The last one, and what it was made from.
    histogram: Option<(u64, Edits, Box<Histogram>)>,
    export: Option<batch::Progress>,
    /// How the last one went, if something failed and the user hasn't seen it yet.
    exported: Option<batch::Summary>,
    /// Looking for a mask in other photos.
    following: Option<Following>,
    /// How that went, until the user has seen it.
    followed: Option<follow::Outcome>,
    /// The user goes through the masks Latent isn't sure about. True if that of the open photo still has
    /// to be shown.
    checking: Option<bool>,
    leveling: Option<Leveling>,
    /// The user closed the window during an export; quit when that is done.
    closing: bool,
    /// The user has been told that closing the window now loses edits.
    warned: bool,
    notice: Option<Notice>,
    picking: bool,
    /// Looking for edits in Lightroom: the share that is done.
    importing: Option<f32>,
    /// Tied to the window, so that file dialogs open in front of it.
    dialog: rfd::FileDialog,
    screenshot: Option<Screenshot>,
}

/// Once for each card.
const CARD_NOTICE: &str = "Photos on a camera’s card can’t keep edits, stars or flags: Latent never writes onto it, so they are \
                           gone when you close it. Copy the photos first, with “Copy from a camera card…”";

/// Shown in the status bar for a while.
struct Notice {
    text: String,
    is_error: bool,
    since: Instant,
}

/// Straightening several photos in the background.
struct Leveling {
    done: usize,
    total: usize,
    changed: usize,
}

/// What goes on with the next photo.
enum Reopen {
    Crop,
    Heal(HealTool),
    Masks(MaskTool),
}

impl Reopen {
    fn tool(&self) -> Tool {
        match self {
            Self::Crop => Tool::Crop,
            Self::Heal(_) => Tool::Heal,
            Self::Masks(_) => Tool::Masks,
        }
    }
}

/// The zoom of the photo before. It says how large a pixel is, so it has to fit photos of another size.
#[derive(Clone, Copy)]
struct Carried {
    zoom: f32,
    /// The long side of the photo this was the zoom of.
    long: f32,
    /// That photo was finished and not a preview, so the next one gets exactly the same zoom: 100% stays 100%.
    exact: bool,
    /// What it became for the preview. If the zoom is another one now, the user has changed it.
    set: Option<f32>,
}

struct Document {
    request: u64,
    path: PathBuf,
    name: String,
    image: Option<Arc<GpuImage>>,
    /// Comes with the finished photo, not with its preview.
    proxy: Option<Proxy>,
    denoised: Denoised,
    /// The photo to show without adjustments next to `image`, and the `image` it was made from.
    twin: Option<(Arc<GpuImage>, Arc<GpuImage>)>,
    state: State,
    /// Physical screen pixels per image pixel; `None` fits the window.
    zoom: Option<f32>,
    /// The scale it was shown at the last time, also if it fits the window.
    shown: f32,
    /// Where the zoom comes from, until the photo is finished.
    carried: Option<Carried>,
    /// The image point in the middle of the window, in units of the cropped image.
    center: Vec2,
}

/// Whether the image has a version without noise from the AI.
#[derive(Clone, Copy, PartialEq)]
enum Denoised {
    /// Not a raw with red, green and blue, or not loaded yet.
    Unsuitable,
    /// The network for it has to be downloaded first.
    NeedsModel(Model),
    No,
    Yes,
    /// Don't try again by itself.
    Failed,
}

enum State {
    Loading,
    Raw { camera: String },
    Picture,
    Failed(String),
}

enum Message {
    /// Something is wrong with the graphics card.
    Trouble(String),
    /// What is in a folder now, and the state of the library before looking.
    Listed(PathBuf, u64, folder::Listing),
    /// When these photos were taken.
    Dated(Vec<(PathBuf, i64)>),
    Load {
        request: u64,
        event: Box<LoadEvent>,
    },
    Picked(Option<PathBuf>),
    /// A profile or LUT was added, or the user changed their mind.
    Imported(Result<bool>),
    /// The share of the folder that was looked up in Lightroom.
    Importing(f32),
    /// What was found, and why some couldn't be looked up.
    FromLightroom(Vec<(PathBuf, Import)>, Vec<String>),
    /// The share of the model that has arrived.
    Downloading(f32),
    /// For the photo with this request number.
    Downloaded(u64, Model, Result<()>),
    Denoising(f32),
    /// Nothing if the user moved on to another photo.
    Denoised {
        request: u64,
        result: Result<Option<Arc<GpuImage>>>,
    },
    /// The spots of the photo are replaced, or couldn't be.
    Healed {
        request: u64,
        spots: Spots,
        result: Result<()>,
    },
    /// The share of a model for selecting that has arrived.
    SelectDownloading(f32),
    SelectDownloaded(select_ai::Model, Result<()>),
    SelectDownloadCanceled,
    /// Nothing if there is no such thing in the photo.
    Selected {
        request: u64,
        asked: Request,
        result: Result<Option<Picture>>,
        seen: Seen,
    },
    /// The user chose where to.
    ExportStarted,
    /// One more photo is done.
    Exported(Result<(), batch::Failure>),
    /// About a mask that is looked for in other photos.
    Follow(News),
    Library(collection::Event),
    Copying(copying::Event),
    /// How to make a photo level, and its size. Unless its lines don't say.
    Leveled {
        path: PathBuf,
        turns: u8,
        found: Option<(Level, [f32; 2])>,
        ask: Ask,
    },
    /// To where, or none if the user changed their mind.
    ExportFinished(Option<PathBuf>),
    /// The share of the work that is done.
    Merging(f32),
    /// These photos. Nothing if the user stopped it.
    Merged(Vec<PathBuf>, Result<Option<Merged>>),
    /// Of these, what is gone.
    Trashed(HashSet<PathBuf>, crate::trash::Outcome),
}

/// A mask that is being looked for in other photos.
struct Following {
    /// The share of the AI model that has arrived, before it can start.
    getting: Option<f32>,
    progress: batch::Progress,
    /// The one of the photo it started from, for its settings.
    mask: Mask,
    /// The settings of that photo, if the others get them as well.
    edits: Option<Edits>,
    outcome: Outcome,
}

impl Following {
    /// Change one photo after it was looked at.
    fn put(&mut self, path: &Path, answer: Result<Seeing, batch::Failure>, photo: &mut Photo) -> Result<(), batch::Failure> {
        let answer = answer?;
        let failure = |why: String| batch::Failure { name: folder::name(path), why };
        let there = photo.edits.masks.of(self.outcome.of);
        if there.is_none() && matches!(answer, Seeing::Found(..)) && photo.edits.masks.len() >= mask::MAX_MASKS {
            return Err(failure(format!("it has {} masks already", mask::MAX_MASKS)));
        }
        let before = photo.committed().clone();
        if let Some(edits) = &self.edits {
            Parts::default().put(edits, &mut photo.edits);
        }
        match (answer, there) {
            (Seeing::Nothing, _) => self.outcome.missing += 1,
            (Seeing::Known, None) => {} // deleted in the meantime
            (answer, Some(i)) => {
                let mask = &mut photo.edits.masks.edit()[i];
                (mask.on, mask.amount, mask.adjust) = (self.mask.on, self.mask.amount, self.mask.adjust);
                // Unless the user was faster.
                if let (Seeing::Found(part, sure), Some(found)) = (answer, &mut mask.found)
                    && found.sure < 1.0
                {
                    found.sure = sure;
                    mask.parts = vec![part];
                }
                self.outcome.found += 1;
            }
            (Seeing::Found(part, sure), None) => {
                let found = Some(Found { of: self.outcome.of, sure });
                let parts = vec![part];
                photo.edits.masks.edit().push(Mask { parts, found, ..self.mask.clone() });
                self.outcome.found += 1;
            }
        }
        photo.commit(path).map_err(|e| failure(format!("{e:#}")))?;
        if *photo.committed() != before {
            let before = serde_json::to_vec(&before).map_err(|e| failure(e.to_string()))?;
            self.outcome.changed.push((path.to_owned(), before));
        }
        Ok(())
    }
}

enum LoadEvent {
    Preview(GpuImage),
    Raw {
        image: GpuImage,
        proxy: Proxy,
        camera: String,
        /// What AI noise reduction needs for it.
        model: Option<Model>,
    },
    Picture(GpuImage, Proxy),
    Failed(String),
}

/// `--screenshot`: save the first finished frame and quit. Used by the smoke test.
struct Screenshot {
    path: PathBuf,
    requested: bool,
}

/// The graphics card and a photo on its way, from before there is a window. eframe needs a few tenths of a second
/// for that.
pub struct Early {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    gpu: Gpu,
    /// A photo that is loading, and what came of it so far.
    photo: Option<(PathBuf, Receiver<LoadEvent>)>,
}

impl Early {
    /// What windows usually have. If this one is different, everything starts over.
    const SCREEN: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

    /// `None` leaves it to eframe, which also says why it doesn't work.
    pub fn start(backends: wgpu::Backends, file: Option<&Path>) -> Option<Self> {
        // The same as eframe's.
        let power = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle().power_preference;
        let wanted = wgpu::InstanceDescriptor { backends, ..wgpu::InstanceDescriptor::new_without_display_handle_from_env() };
        let instance = wgpu::Instance::new(wanted);
        let options = wgpu::RequestAdapterOptions { power_preference: power, ..Default::default() };
        let adapter = pollster::block_on(instance.request_adapter(&options)).ok()?;
        let (device, queue) = pollster::block_on(adapter.request_device(&crate::gpu::device_needs(&adapter))).ok()?;
        let gpu = Gpu::new(&device, &queue, Self::SCREEN);
        let photo = file.filter(|file| file.is_file()).map(|file| (file.to_owned(), Self::load(&gpu, file.to_owned())));
        Some(Self { instance, adapter, gpu, photo })
    }

    fn load(gpu: &Gpu, path: PathBuf) -> Receiver<LoadEvent> {
        let (tell, told) = channel();
        let gpu = gpu.clone();
        // Nobody listens anymore once another photo is open.
        thread::spawn(move || load_guarded(&path, &gpu, &|event| tell.send(event).is_ok(), &|| true));
        told
    }

    pub fn device(&self) -> (&wgpu::Device, &wgpu::Queue) {
        (&self.gpu.device, &self.gpu.queue)
    }
}

impl App {
    /// `early` has to belong to the window's graphics card.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        file: Option<PathBuf>,
        screenshot: Option<PathBuf>,
        early: Option<Early>,
    ) -> Self {
        crash::install();
        system::started(&cc.egui_ctx);
        let state = cc
            .wgpu_render_state
            .as_ref()
            .expect("Latent always runs on wgpu");
        let early = early.filter(|_| state.target_format == Early::SCREEN);
        let (gpu, photo) = match early {
            Some(early) => (early.gpu, early.photo),
            None => (Gpu::new(&state.device, &state.queue, state.target_format), None),
        };
        let dialog = rfd::FileDialog::new().set_parent(cc);
        let mut app = Self::with(&cc.egui_ctx, gpu, dialog);
        let (tx, wake) = (app.tx.clone(), cc.egui_ctx.clone());
        app.gpu.keep_going(move |why| {
            let _ = tx.send(Message::Trouble(why));
            wake.request_repaint();
        });
        app.early = photo;
        app.restore(&cc.egui_ctx, Kept::load());
        if screenshot.is_none() {
            window::put_back(cc, &app.place);
        }
        let about = state.adapter.get_info();
        app.graphics = format!("{}, {}, {}", about.name, about.backend, about.driver_info);
        if crash::news().is_some_and(|crash| crash.starts_with(pages::VERSION)) {
            app.say("Latent stopped by itself last time. Help, About has the details", true);
        }
        app.monitor = Finder::new(cc);
        app.screenshot = screenshot.map(|path| Screenshot {
            path,
            requested: false,
        });
        app.start_library(&cc.egui_ctx, models::folder().ok());
        app.start(&cc.egui_ctx, file);
        app
    }

    fn with(ctx: &egui::Context, gpu: Gpu, dialog: rfd::FileDialog) -> Self {
        theme::apply(ctx);
        let (tx, rx) = channel();
        let names = Names::on(&gpu.device);
        Self {
            gpu,
            tx,
            rx,
            latest: Arc::default(),
            loader: Newest::new(),
            early: None,
            document: None,
            unloaded: None,
            strip: Filmstrip::new(ctx),
            grid: false,
            collection: Collection::new(Catalog::default()),
            copying: Default::default(),
            listed: Instant::now(),
            listing: false,
            sorting: sorting::Sorting::default(),
            trashing: Default::default(),
            shape: None,
            library: Library::default(),
            selected: HashSet::new(),
            anchor: None,
            copied: None,
            copied_mask: None,
            pasted: false,
            parts: Parts::default(),
            options: Options::default(),
            exports: export::Preset::usual(),
            export_folder: None,
            kept: Kept::default(),
            place: Place::default(),
            prefers_grid: None,
            sections: Default::default(),
            monitor: None,
            match_monitor: true,
            together: true,
            folders: Vec::new(),
            page: None,
            full_screen: false,
            panels: true,
            graphics: String::new(),
            crop_tool: None,
            mask_tool: None,
            heal_tool: None,
            reopen: None,
            hand: None,
            healing: false,
            not_healed: None,
            selecting: Status { names, ..Default::default() },
            stops: Default::default(),
            seen: None,
            browser: Browser::new(),
            preset: None,
            preset_group: presets::GROUP.into(),
            // Tests keep away from the real ones.
            looks: shelf::own_folder().filter(|_| !cfg!(test)),
            ai: Ai::Ready,
            picking_white: false,
            is_raw: false,
            picking_color: false,
            clipping: false,
            split: None,
            pinned: None,
            histogram: None,
            export: None,
            exported: None,
            following: None,
            followed: None,
            checking: None,
            leveling: None,
            closing: false,
            warned: false,
            notice: None,
            picking: false,
            importing: None,
            dialog,
            screenshot: None,
        }
    }

    /// Open a photo, or the first one in a folder.
    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.commit();
        let saved_again = self.library.save_again(Duration::ZERO);
        self.report(saved_again);
        let is_folder = path.is_dir();
        let folder = if is_folder {
            Some(path.as_path())
        } else {
            path.parent()
        };
        let folder::Listing { mut photos, saved } = folder.map(folder::list).unwrap_or_default();
        let path = match (is_folder, photos.first()) {
            (false, _) => path,
            (true, Some(first)) => first.clone(),
            (true, None) => {
                self.say(format!("There are no photos in {}", folder::name(&path)), true);
                return;
            }
        };
        if !photos.contains(&path) {
            photos.insert(0, path.clone()); // opened by hand despite an unknown extension
        }
        if !is_folder && self.document.is_none() && !self.collection.is_shown() {
            self.grid = false; // it's this photo that somebody wants to see
        }
        self.collection.leave();
        self.strip.set_photos(photos);
        self.sorting.start(is_folder.then(|| path.clone()));
        let wake = ctx.clone();
        let folder = path.parent().unwrap_or(Path::new(""));
        if self.folders.first().is_none_or(|last| last != folder) {
            pages::remember(&mut self.folders, folder);
            self.keep_preferences();
        }
        self.library
            .list(folder, saved, move || wake.request_repaint());
        self.listed = Instant::now();
        self.pinned = None;
        self.go_to(ctx, path);
    }

    /// Open another photo of the same folder.
    fn turn_to(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.commit();
        let saved_again = self.library.save_again(Duration::ZERO);
        self.report(saved_again);
        // Whoever compares details in several photos wants to see the same part of all.
        let place = self.document.as_ref().filter(|_| !self.grid && self.crop_tool.is_none() && self.checking.is_none());
        let place = place.and_then(|document| Some((document.zoom?, document.center, document.carry()?)));
        let tool = match (&self.crop_tool, self.heal_tool.take(), self.mask_tool.take()) {
            _ if self.checking.is_some() => None, // it opens the mask to check
            (Some(_), ..) => Some(Reopen::Crop),
            (_, Some(tool), _) => Some(Reopen::Heal(tool)),
            (.., Some(tool)) => Some(Reopen::Masks(tool)),
            // The photo wasn't there yet.
            _ => self.reopen.take(),
        };
        self.go_to(ctx, path);
        self.reopen = tool;
        if let (Some((zoom, center, carried)), Some(document)) = (place, &mut self.document) {
            (document.zoom, document.center, document.carried) = (Some(zoom), center, Some(carried));
        }
        self.list_again(ctx);
    }

    /// Look in the background for photos that came or went, and what other windows saved.
    fn list_again(&mut self, ctx: &egui::Context) {
        if self.collection.is_shown() {
            return self.rescan(ctx);
        }
        if !self.listing && self.listed.elapsed() >= LIST_PAUSE {
            self.list_now(ctx);
        }
    }

    fn list_now(&mut self, ctx: &egui::Context) {
        let folder = self.document.as_ref().and_then(|document| document.path.parent());
        let Some(folder) = folder.map(Path::to_owned) else { return };
        self.listing = true;
        let (tx, ctx, changes) = (self.tx.clone(), ctx.clone(), self.library.changes());
        thread::spawn(move || {
            let listing = catch_unwind(|| folder::list(&folder)).unwrap_or_default();
            let _ = tx.send(Message::Listed(folder, changes, listing));
            ctx.request_repaint();
        });
    }

    fn listed(&mut self, ctx: &egui::Context, folder: &Path, changes: u64, listing: folder::Listing) {
        (self.listing, self.listed) = (false, Instant::now());
        if self.collection.is_shown() || !self.trashing.allows(changes) {
            return;
        }
        let Some(document) = self.document.as_ref().filter(|d| d.path.parent() == Some(folder)) else {
            return;
        };
        // A folder that can't be read is no reason to forget what was in there.
        if listing.photos.is_empty() {
            return;
        }
        let current = document.path.clone();
        self.refresh_folder(listing.photos, &current);
        // It doesn't know what was saved after it was made. The next one does.
        if self.library.changes() == changes {
            let wake = ctx.clone();
            self.library.list(folder, listing.saved, move || wake.request_repaint());
        }
    }

    /// Make `path` the open photo and start to load it.
    fn go_to(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.strip.reveal();
        if !self.collection.is_away(&path) {
            let refreshed = self.library.refresh(&path);
            self.report(refreshed);
        } else if !self.grid {
            self.say("This photo is on a drive that isn’t connected", true);
        }
        self.select_none();
        self.crop_tool = None;
        self.mask_tool = None;
        self.heal_tool = None;
        self.reopen = None;
        self.checking = self.checking.map(|_| true);
        self.stop_picking();

        let request = self.latest.fetch_add(1, Ordering::Relaxed) + 1;
        let name = folder::name(&path);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("{name} – Latent")));
        self.document = Some(Document {
            request,
            path: path.clone(),
            name,
            image: None,
            proxy: None,
            denoised: Denoised::Unsuitable,
            twin: None,
            state: State::Loading,
            zoom: None,
            shown: 1.0,
            carried: None,
            center: Vec2::splat(0.5),
        });
        self.unloaded = Some(Instant::now());
        if !self.grid {
            self.load(ctx);
        }
    }

    /// Load the open photo in the background, unless that has started already.
    fn load(&mut self, ctx: &egui::Context) {
        let Some(Document { path, request, .. }) = &self.document else { return };
        if self.unloaded.take().is_none() {
            return;
        }
        let (path, request) = (path.clone(), *request);
        // Only for the first one.
        let early = self.early.take().filter(|(early, _)| *early == path);
        let (gpu, tx, latest, ctx) = (
            self.gpu.clone(),
            self.tx.clone(),
            self.latest.clone(),
            ctx.clone(),
        );
        self.loader.run(move || {
            // Returns false once the user has moved on to another file.
            let wanted = || latest.load(Ordering::Relaxed) == request;
            let send = |event| {
                let current = wanted();
                let event = Box::new(event);
                if current && tx.send(Message::Load { request, event }).is_ok() {
                    ctx.request_repaint();
                }
                current
            };
            match early {
                Some((_, events)) => events.into_iter().all(send),
                None => load_guarded(&path, &gpu, &send, &wanted),
            };
        });
    }

    /// Go `by` photos forward or back in the folder.
    fn step(&mut self, ctx: &egui::Context, by: isize) {
        let Some(document) = &self.document else {
            return;
        };
        let mut path = self.strip.step(&document.path, by);
        if let (Some(next), Some(pinned)) = (path, &self.pinned)
            && *next == pinned.path
        {
            path = self.strip.step(&document.path, by + by.signum()); // it's there already
        }
        if let Some(path) = path.cloned() {
            self.turn_to(ctx, path);
        }
    }

    /// Keep the open photo on the left and go on to the next one. `false` goes back to one photo.
    fn compare(&mut self, ctx: &egui::Context, on: bool) {
        self.pinned = None;
        let Some(document) = self.document.as_ref().filter(|_| on) else { return };
        let Some(image) = document.image.clone().filter(|_| document.is_ready()) else {
            return;
        };
        let pinned = Pinned {
            path: document.path.clone(),
            name: document.name.clone(),
            image,
            zoom: document.zoom,
            center: document.center,
            led: document.request,
        };
        let next = self.strip.step(&pinned.path, 1).or_else(|| self.strip.step(&pinned.path, -1));
        let Some(next) = next.cloned() else {
            self.say("There is no other photo to compare this one with", false);
            return;
        };
        self.switch(ctx, Tool::Edit);
        self.stop_picking();
        self.split = None;
        self.turn_to(ctx, next);
        self.pinned = Some(pinned);
    }

    /// The photo on the right is better: it stays, and the next one comes.
    fn keep(&mut self, ctx: &egui::Context) {
        let Some(path) = self.ready_path().filter(|_| self.pinned.is_some()) else { return };
        if self.strip.step(&path, 1).is_some() {
            self.compare(ctx, true);
        } else {
            self.pinned = None;
            self.say("That was the last photo. This is the one you kept", false);
        }
    }

    /// Between all photos and the open one.
    fn show_grid(&mut self, ctx: &egui::Context, on: bool) {
        if on {
            self.switch(ctx, Tool::Edit);
            self.stop_picking();
            self.pinned = None;
            self.list_again(ctx);
        } else {
            self.load(ctx);
        }
        self.grid = on;
        self.prefers_grid = Some(on);
    }

    fn pick_folder(&mut self, ctx: &egui::Context) {
        if self.picking {
            return;
        }
        self.picking = true;
        let (tx, ctx, dialog) = (self.tx.clone(), ctx.clone(), self.dialog.clone());
        thread::spawn(move || {
            let _ = tx.send(Message::Picked(dialog.pick_folder()));
            ctx.request_repaint();
        });
    }

    fn pick_file(&mut self, ctx: &egui::Context) {
        if self.picking {
            return;
        }
        self.picking = true;
        let (tx, ctx, dialog) = (self.tx.clone(), ctx.clone(), self.dialog.clone());
        thread::spawn(move || {
            let mut extensions: Vec<&str> = rawler::decoders::supported_extensions().to_vec();
            extensions.extend(["jpg", "jpeg", "png"]);
            let picked = dialog
                .add_filter("Photos", &extensions)
                .add_filter("All files", &["*"])
                .pick_file();
            let _ = tx.send(Message::Picked(picked));
            ctx.request_repaint();
        });
    }

    /// Ask for a profile or LUT to add.
    fn import(&mut self, ctx: &egui::Context) {
        if self.picking {
            return;
        }
        self.picking = true;
        let (tx, ctx, dialog) = (self.tx.clone(), ctx.clone(), self.dialog.clone());
        thread::spawn(move || {
            let picked = dialog
                .add_filter("Profiles, presets and LUTs", &["xmp", "dcp", "cube", "3dl", presets::EXTENSION])
                .pick_files();
            let result = picked.iter().flatten().try_for_each(|path| shelf::import(path));
            shelf::items();
            let _ = tx.send(Message::Imported(result.map(|()| picked.is_some())));
            ctx.request_repaint();
        });
    }

    fn say(&mut self, text: impl Into<String>, is_error: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            is_error,
            since: Instant::now(),
        });
    }

    fn report(&mut self, result: Result<()>) {
        if let Err(e) = result {
            self.say(format!("{e:#}"), true);
        }
    }

    /// Save what was changed on the open photo, as one undo step.
    fn commit(&mut self) {
        let Some(path) = self.document.as_ref().map(|document| document.path.clone()) else { return };
        let photo = self.library.photo(&path);
        if photo.edits == *photo.committed() {
            return;
        }
        let difference = Difference::between(photo.committed(), &photo.edits);
        let others = if difference.is_some() { self.others() } else { Vec::new() };
        let result = match difference {
            Some(difference) if !others.is_empty() => {
                let what = self.library.photo(&path).called();
                match self.browser.chosen(&self.library.photo(&path).edits) {
                    // More or less of a preset: the others have started from something else.
                    Some(preset) => self.with_others(others, what, move |path, edits| preset.apply_to(path, edits)),
                    None => self.with_others(others, what, move |_, edits| difference.apply(edits)),
                }
            }
            _ => self.library.photo(&path).commit(&path),
        };
        self.report(result);
    }

    /// The other photos that are changed with the open one.
    fn others(&self) -> Vec<PathBuf> {
        let Some(open) = self.document.as_ref().map(|document| &document.path) else { return Vec::new() };
        if !self.together || !self.selected.contains(open) {
            return Vec::new();
        }
        self.targets().into_iter().filter(|path| path != open).collect()
    }

    /// One step with what was done to the open photo already, and `change` for `others`.
    fn with_others(
        &mut self,
        mut others: Vec<PathBuf>,
        what: Option<String>,
        change: impl Fn(&Path, &mut Edits) + Send + Sync + 'static,
    ) -> Result<()> {
        let Some(open) = self.document.as_ref().map(|document| document.path.clone()) else { return Ok(()) };
        others.push(open.clone());
        self.library.change_together(others, what, move |path, edits| {
            if path != open {
                change(path, edits);
            }
        })
    }

    fn go(&mut self, path: &Path, way: Way) {
        self.commit();
        match self.library.go(path, way) {
            Ok(0 | 1) => {}
            Ok(count) => {
                let what = if way == Way::Undo { "Undone" } else { "Done again" };
                self.say(format!("{what} in {count} photos"), false);
            }
            Err(e) => self.report(Err(e)),
        }
    }

    fn stop_picking(&mut self) {
        (self.picking_white, self.picking_color) = (false, false);
    }

    fn keep_preferences(&mut self) {
        let result = self.kept.keep(Preferences {
            export: self.options.clone(),
            exports: self.exports.clone(),
            match_monitor: self.match_monitor,
            folders: self.folders.clone(),
            paste: self.parts,
            together: self.together,
            order: self.collection.order,
            folder_order: self.sorting.order,
            card: self.copying.card.options.clone(),
            export_folder: self.export_folder.clone(),
            window: self.place,
            grid: self.prefers_grid,
            grid_size: self.strip.grid_size,
            filter: self.strip.usual_filter(),
            sections: self.sections.clone(),
        });
        self.report(result.context("The settings of Latent couldn't be remembered"));
    }

    /// Follow the window to another monitor, and changes in Windows' settings.
    fn update_monitor(&mut self, ctx: &egui::Context) {
        let back = ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(true)));
        if self.monitor.as_mut().is_some_and(|monitor| monitor.update(back)) {
            self.show_for_monitor(ctx);
        }
    }

    fn show_for_monitor(&mut self, ctx: &egui::Context) {
        let display = self.monitor.as_ref().and_then(|monitor| monitor.found.clone());
        let display = display.filter(|_| self.match_monitor);
        if let Some(monitor) = &self.monitor {
            monitor.follow(display.is_some());
        }
        display::choose(ctx, display.clone());
        self.gpu.set_display(display.clone());
        self.strip.set_display(display);
        ctx.request_repaint();
    }

    /// The window is about to close. Keep it open once if that would lose edits.
    fn close(&mut self, ctx: &egui::Context) {
        self.commit();
        self.library.finish();
        if let Err(e) = self.library.save_again(Duration::ZERO)
            && !self.warned
        {
            self.warned = true;
            self.closing = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.say(format!("{e:#}. Close again to quit without them"), true);
        }
    }

    /// The photos to paste to, export or rate, in filmstrip order.
    fn targets(&self) -> Vec<PathBuf> {
        if self.selected.is_empty() {
            return self.document.iter().map(|d| d.path.clone()).collect();
        }
        let selected = |p: &&PathBuf| self.selected.contains(*p);
        self.strip.shown().filter(selected).cloned().collect()
    }

    /// Rate or flag what is open or selected.
    fn mark_shown(&mut self, change: Change) {
        self.mark(&self.targets(), change);
        if self.full_screen {
            // There are no stars to see.
            self.say(
                match change {
                    Change::Rating(0) => "No stars".to_owned(),
                    Change::Rating(1) => "1 star".to_owned(),
                    Change::Rating(stars) => format!("{stars} stars"),
                    Change::Flag(Flag::Pick) => "Picked".to_owned(),
                    Change::Flag(Flag::Reject) => "Rejected".to_owned(),
                    Change::Flag(Flag::None) => "No flag".to_owned(),
                },
                false,
            );
        }
    }

    fn mark(&mut self, photos: &[PathBuf], change: Change) {
        let result = self.library.mark(photos, change);
        self.report(result);
    }

    fn perform(&mut self, ctx: &egui::Context, action: Action) {
        let Some(document) = &self.document else {
            return;
        };
        let path = document.path.clone();
        let ready = document.is_ready();
        let edits = self.library.photo(&path).edits.clone();
        if matches!(action, Action::Crop | Action::Masks | Action::Heal | Action::PickWhite | Action::Browse(_)) {
            self.reopen = None;
            self.panels |= !matches!(action, Action::PickWhite); // that is where the tools are
        }
        match action {
            Action::AutoTone => {
                if let Some(proxy) = &document.proxy {
                    let photo = self.library.photo(&path);
                    photo.edits = proxy.tone(&edits);
                    photo.call_it("Auto light");
                }
            }
            Action::AutoWhite => match document.proxy.as_ref().and_then(Proxy::white_balance) {
                Some(found) => {
                    let color = document.proxy.as_ref().map(Proxy::color);
                    set_white(&mut self.library.photo(&path).edits, color, found);
                }
                None => self.say("This photo is too dark to find a white balance", false),
            },
            Action::PickWhite => {
                self.browser.close();
                self.mask_tool = None;
                self.heal_tool = None;
                self.picking_white = ready && !self.picking_white;
                self.picking_color = false;
            }
            Action::Clipping => self.clipping = !self.clipping,
            Action::Crop => {
                if ready {
                    self.stop_picking();
                    self.browser.close();
                    self.mask_tool = None;
                    self.heal_tool = None;
                    self.crop_tool = Some(CropTool::new(edits.crop));
                }
            }
            Action::Masks => {
                if ready {
                    self.stop_picking();
                    self.browser.close();
                    self.heal_tool = None;
                    self.mask_tool = match self.mask_tool {
                        Some(_) => None,
                        None => Some(MaskTool::new(&edits.masks)),
                    };
                }
            }
            Action::Heal => {
                if ready {
                    self.stop_picking();
                    self.browser.close();
                    self.mask_tool = None;
                    self.heal_tool = match self.heal_tool {
                        Some(_) => None,
                        None => Some(HealTool::new()),
                    };
                }
            }
            Action::Undo => {
                self.go(&path, Way::Undo);
            }
            Action::Redo => {
                self.go(&path, Way::Redo);
            }
            Action::Copy => {
                let image = self.document.as_ref().and_then(|document| document.image.as_ref());
                // Then the ones it is pasted to don't say it either, and may well be from the same.
                let nameless = image.is_some_and(|image| image.lenses.shot.lens.is_empty());
                let profile = if nameless { edits.lens.profile } else { Name::EMPTY };
                self.copied = Some(Edits {
                    // Others may be taken with another lens.
                    lens: Lens { profile, ..edits.lens },
                    ..edits
                });
                // egui only reports Ctrl+V if there is some text to paste.
                ctx.copy_text("Latent photo settings".into());
                self.say("Copied the settings of this photo", false);
            }
            Action::Paste => self.paste(),
            Action::ResetAll if !ready => {}
            Action::ResetAll => {
                self.finish_crop(Done::Keep);
                self.commit();
                self.library.photo(&path).edits = Edits::default();
                // The others keep their crop, healing and masks.
                let result = self.with_others(self.others(), Some("Reset".into()), |_, edits| Parts::default().put(&Edits::default(), edits));
                self.report(result);
            }
            Action::GetAi(model) => self.download_ai(ctx, model),
            Action::StopGettingAi => self.stops[0].store(true, Ordering::Relaxed),
            Action::Lightroom => self.import_edits(ctx),
            Action::PickColor => {
                self.picking_color = ready && !self.picking_color;
                self.picking_white = false;
            }
            Action::PeekColor(_) => {} // shown already
            Action::MatchMonitor => {
                self.match_monitor = !self.match_monitor;
                self.show_for_monitor(ctx);
                self.keep_preferences();
            }
            Action::PeekSnapshot(_) => {} // shown already
            Action::PeekWithout(_) => {} // shown already
            Action::UseSnapshot(i) => {
                let photo = self.library.photo(&path);
                if let Some(snapshot) = photo.snapshots().get(i).cloned() {
                    photo.edits = snapshot.edits;
                    photo.call_it(snapshot.name);
                }
            }
            Action::PeekStep(_) => {} // shown already
            Action::GoToStep(done) => {
                self.commit();
                let result = self.library.photo(&path).go_to(&path, done);
                self.report(result);
            }
            Action::SaveSnapshot(name) => {
                self.commit();
                let result = self.library.photo(&path).save_snapshot(&path, &name);
                self.report(result);
            }
            Action::RemoveSnapshot(name) => {
                let result = self.library.photo(&path).remove_snapshot(&path, &name);
                self.report(result);
            }
            Action::Browse(kind) => {
                if self.browser.is_open() {
                    self.browser.close();
                } else if ready {
                    self.stop_picking();
                    self.mask_tool = None;
                    self.heal_tool = None;
                    self.browser.open(ctx, kind);
                }
            }
        }
    }

    /// The open photo, once it can be changed.
    fn ready_path(&self) -> Option<PathBuf> {
        self.document.as_ref().filter(|document| document.is_ready()).map(|document| document.path.clone())
    }

    /// The one that the side panel shows, or will show in a moment.
    fn shown_tool(&self) -> Tool {
        self.reopen.as_ref().map_or_else(|| self.tool(), Reopen::tool)
    }

    /// The one that is open.
    fn tool(&self) -> Tool {
        if self.crop_tool.is_some() {
            Tool::Crop
        } else if self.mask_tool.is_some() {
            Tool::Masks
        } else if self.heal_tool.is_some() {
            Tool::Heal
        } else if self.browser.is_open() {
            Tool::Presets
        } else {
            Tool::Edit
        }
    }

    /// Finish what is open and go to another tool. The same one again goes back to all settings.
    fn switch(&mut self, ctx: &egui::Context, tool: Tool) {
        let now = self.tool();
        self.finish_crop(Done::Keep);
        (self.mask_tool, self.heal_tool, self.reopen) = (None, None, None);
        self.browser.close();
        match tool {
            _ if tool == now => {}
            Tool::Edit => {}
            Tool::Crop => self.perform(ctx, Action::Crop),
            Tool::Heal => self.perform(ctx, Action::Heal),
            Tool::Masks => self.perform(ctx, Action::Masks),
            Tool::Presets => self.perform(ctx, Action::Browse(None)),
        }
    }

    /// What was chosen in a menu, or with its shortcut.
    fn command(&mut self, ctx: &egui::Context, command: Command) {
        match command {
            Command::OpenPhoto => self.pick_file(ctx),
            Command::OpenFolder => self.pick_folder(ctx),
            Command::Library => self.show_library(ctx),
            Command::Search => self.search_library(ctx),
            Command::Open(folder) if !folder.is_dir() => {
                let name = folder.display();
                self.say(format!("{name} isn't there. Is it on a disk that isn't connected?"), true);
            }
            Command::Open(folder) => self.open(ctx, folder),
            Command::ForgetFolders => {
                self.folders.clear();
                self.keep_preferences();
            }
            Command::AddLooks => self.import(ctx),
            Command::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Command::SelectAll => {
                self.selected = self.strip.shown().cloned().collect();
                self.anchor = None;
            }
            Command::SelectNone => self.select_none(),
            Command::PasteSome if self.document.is_none() => {}
            Command::PasteSome if self.copied.is_none() => {
                self.say(system::keys("Copy the settings of a photo first (Ctrl+C)"), false);
            }
            Command::PasteSome => self.page = Some(Page::Paste(self.parts)),
            Command::NewVersion => self.new_version(ctx),
            Command::MergeHdr => self.merge_hdr(ctx),
            Command::Trash { .. } if self.document.is_none() => {}
            Command::Trash { rejected } => self.open_trash(rejected),
            Command::ShowFile => {
                if let Some(document) = &self.document {
                    let result = system::show_file(&versions::file(&document.path));
                    self.report(result);
                }
            }
            Command::ResetAll => self.perform(ctx, Action::ResetAll),
            Command::Level(ask) => {
                // The crop screen shows what it did, and Esc takes it back.
                if self.crop_tool.is_none() {
                    self.switch(ctx, Tool::Crop);
                }
                if let Some(tool) = &mut self.crop_tool {
                    tool.ask = Some(ask);
                }
            }
            Command::Turn { clockwise } => {
                if let Some(path) = self.ready_path() {
                    let crop = &mut self.library.photo(&path).edits.crop;
                    match &mut self.crop_tool {
                        Some(tool) => tool.turn(crop, clockwise),
                        None => *crop = crop.turned(clockwise),
                    }
                }
            }
            Command::Step(by) => self.step(ctx, by),
            Command::Extend(by) if self.pinned.is_some() => self.step(ctx, by),
            Command::Extend(by) => {
                let open = self.document.as_ref().map(|document| &document.path);
                if let Some(path) = open.and_then(|open| self.strip.step(open, by)).cloned() {
                    self.extend_to(ctx, path);
                }
            }
            // An empty album has no photo to go to.
            Command::Grid if self.document.is_none() => {}
            Command::Grid => self.show_grid(ctx, !self.grid),
            Command::Mark(change) => self.mark_shown(change),
            Command::MarkAndGo(change) => {
                self.mark_shown(change);
                self.step(ctx, 1);
            }
            Command::Panels => self.panels = !self.panels,
            Command::Fit | Command::FullSize => {
                if let Some(document) = &mut self.document {
                    document.zoom = (command == Command::FullSize).then_some(1.0);
                }
            }
            Command::Zoom { closer } => {
                if let Some(document) = self.document.as_mut().filter(|_| !self.grid && self.crop_tool.is_none()) {
                    document.zoom = Some(next_scale(document.shown, closer));
                }
            }
            Command::Split if self.crop_tool.is_some() || self.mask_tool.is_some() || self.heal_tool.is_some() => {} // it can't be seen
            Command::Split => {
                self.split = self.split.is_none().then_some(0.5);
                self.pinned = None;
            }
            Command::Compare => self.compare(ctx, self.pinned.is_none()),
            Command::Keep => self.keep(ctx),
            Command::FullScreen => {
                self.full_screen = !self.full_screen && self.document.is_some();
                if self.full_screen {
                    self.show_grid(ctx, false);
                    self.switch(ctx, Tool::Edit);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.full_screen));
            }
            Command::Show(Page::Labels) if self.document.is_none() => {}
            Command::Show(Page::Card) => self.open_card(ctx),
            Command::Show(Page::Export) if self.document.is_none() || self.export.is_some() => {}
            Command::Show(Page::Preset) => self.open_preset(None),
            Command::Show(Page::Version(_)) => self.open_version(),
            Command::Show(Page::Panorama) => self.open_panorama(),
            Command::Show(page) => self.page = Some(page),
            Command::Do(action) => self.perform(ctx, action),
            Command::Tool(tool) => {
                if self.ready_path().is_some() {
                    self.switch(ctx, tool);
                }
            }
            Command::Mask(action) => self.change_mask(ctx, None, action),
            Command::Marks | Command::Brush { .. } | Command::DeleteShape => {
                let Some(path) = self.ready_path() else { return };
                let edits = &mut self.library.photo(&path).edits;
                let steps = if command == (Command::Brush { larger: true }) { 1.0 } else { -1.0 };
                match (&mut self.mask_tool, &mut self.heal_tool) {
                    (Some(tool), _) => match command {
                        Command::Marks => tool.toggle_overlay(),
                        Command::DeleteShape => tool.delete(&mut edits.masks),
                        _ => tool.resize_brush(steps),
                    },
                    (_, Some(tool)) => match command {
                        Command::Marks => tool.toggle_marks(),
                        Command::DeleteShape => tool.delete(&mut edits.spots),
                        _ => tool.resize(steps, &mut edits.spots),
                    },
                    _ => {}
                }
            }
        }
    }

    /// The dialog on top of the window, if there is one.
    fn show_page(&mut self, ctx: &egui::Context) {
        let Some(page) = self.page else { return };
        if let Page::Paste(parts) = page {
            return self.choose_parts(ctx, parts);
        }
        if let Page::Follow(choice) = page {
            return self.ask_where(ctx, choice);
        }
        if page == Page::Labels {
            return self.show_labels(ctx);
        }
        if page == Page::Card {
            return self.show_card(ctx);
        }
        if let Page::Version(stamp) = page {
            return self.ask_about_version(ctx, stamp);
        }
        if page == Page::Trash {
            return self.ask_about_trash(ctx);
        }
        if page == Page::Panorama {
            return self.ask_about_panorama(ctx);
        }
        if page == Page::Preset {
            return self.show_preset(ctx);
        }
        let camera = self.document.as_ref().and_then(|document| match &document.state {
            State::Raw { camera } => Some(camera.as_str()),
            _ => None,
        });
        let details = match page {
            Page::About => pages::details(&self.graphics, camera),
            _ => String::new(),
        };
        let targets = self.selected.len().max(1);
        match pages::show(ctx, page, &mut self.options, &mut self.exports, targets, &details) {
            None => return,
            Some(Answer::Close) => {}
            Some(Answer::Export) => self.start_export(ctx),
            Some(Answer::CopyDetails) => {
                ctx.copy_text(details);
                self.say("Copied. Paste it into a message", false);
                return;
            }
            Some(Answer::License) => {
                self.page = Some(Page::License);
                return;
            }
            Some(Answer::Source) => {
                if let Err(error) = system::show_page(pages::SOURCE) {
                    self.say(format!("The browser didn’t open: {error:#}"), true);
                }
                return;
            }
        }
        self.page = None;
        self.keep_preferences();
    }

    fn import_edits(&mut self, ctx: &egui::Context) {
        if self.importing.is_some() {
            return;
        }
        self.commit();
        self.importing = Some(0.0);
        let photos = self.strip.photos().to_vec();
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let send = |message| {
                let _ = tx.send(message);
                ctx.request_repaint();
            };
            let mut found = Vec::new();
            let mut failed = Vec::new();
            let find = || {
                let lightroom = Lightroom::find();
                failed.extend(lightroom.problem.as_ref().map(|why| format!("Lightroom's catalog: {why}")));
                // Not all at once: they may be on a slow disk.
                for (i, some) in photos.chunks(8).enumerate() {
                    let import = |path: &PathBuf| {
                        catch_unwind(AssertUnwindSafe(|| lightroom.import(path)))
                            .unwrap_or_else(|_| Err(anyhow!("unexpected error")))
                    };
                    let imports: Vec<_> = some.par_iter().map(import).collect();
                    for (path, import) in some.iter().zip(imports) {
                        match import {
                            Ok(import) => found.extend(import.map(|import| (path.clone(), import))),
                            Err(e) => failed.push(format!("{}: {e:#}", folder::name(path))),
                        }
                    }
                    send(Message::Importing((i * 8) as f32 / photos.len() as f32));
                }
            };
            // The window has to hear that it is over.
            if catch_unwind(AssertUnwindSafe(find)).is_err() {
                failed.push("Lightroom's catalog: unexpected error".into());
            }
            send(Message::FromLightroom(found, failed));
        });
    }

    fn edits_imported(&mut self, found: Vec<(PathBuf, Import)>, mut failed: Vec<String>) {
        self.importing = None;
        self.commit();
        let library::Adopted { adopted, kept, labeled, failed: unsaved } = self.library.adopt(&found);
        failed.extend(unsaved.iter().map(|e| format!("{e:#}")));
        let mut text = match adopted {
            0 if !failed.is_empty() => "Took over no edits from Lightroom".to_owned(),
            0 => "No new edits from Lightroom for this folder".to_owned(),
            1 => "Took over the edits of 1 photo".to_owned(),
            n => format!("Took over the edits of {n} photos"),
        };
        if labeled > 0 {
            let what = if labeled == 1 { "the keywords of 1 photo".to_owned() } else { format!("the keywords of {labeled} photos") };
            text = if adopted > 0 { format!("{text}, and {what}") } else { format!("Took over {what}") };
        }
        if kept > 0 {
            text += &format!(". {kept} already edited here");
        }
        let missing = lightroom::count_missing(found.iter().map(|(_, import)| import));
        if adopted > 0 && !missing.is_empty() {
            text += &format!(". Left out: {missing}");
        }
        if let Some(why) = failed.first() {
            text = format!("{} failed. {why}. {text}", failed.len());
        }
        self.say(text, !failed.is_empty());
    }

    fn download_ai(&mut self, ctx: &egui::Context, model: Model) {
        self.ai = Ai::Downloading(0.0);
        let request = self.latest.load(Ordering::Relaxed);
        self.stops[0] = Arc::default();
        let (tx, ctx, stop) = (self.tx.clone(), ctx.clone(), self.stops[0].clone());
        thread::spawn(move || {
            let send = |message| {
                let _ = tx.send(message);
                ctx.request_repaint();
            };
            let result = model.download(&stop, |done| send(Message::Downloading(done)));
            send(Message::Downloaded(request, model, result));
        });
    }

    /// Start removing the noise of the open photo if its settings ask for that.
    fn update_denoised(&mut self, ctx: &egui::Context, edits: &Edits) {
        let Some(document) = &mut self.document else {
            return;
        };
        let Some(image) = &document.image else {
            return;
        };
        if edits.ai_denoise == 0.0 && document.denoised == Denoised::Failed {
            document.denoised = Denoised::No; // turning it off and on tries again
        }
        let needed = edits.ai_denoise > 0.0 && document.denoised == Denoised::No;
        if !needed || self.ai != Ai::Ready {
            return;
        }
        self.ai = Ai::Working(0.0);
        let (request, path, image) = (document.request, document.path.clone(), image.clone());
        let (gpu, tx, latest) = (self.gpu.clone(), self.tx.clone(), self.latest.clone());
        let ctx = ctx.clone();
        thread::spawn(move || {
            let send = |message| {
                let _ = tx.send(message);
                ctx.request_repaint();
            };
            let progress = |done| {
                send(Message::Denoising(done));
                latest.load(Ordering::Relaxed) == request
            };
            // Reads the file again, because keeping the sensor data would take a lot of memory.
            let work = || -> Result<Option<Arc<GpuImage>>> {
                let negative = Negative::new(RawFile::open(&path)?.decode()?)?;
                let model = Model::for_photo(&negative).context("Not a suitable photo")?;
                let clean = Denoiser::load(&gpu, model)?.run(&negative, &progress)?;
                let clean = clean.map(|clean| gpu.with_denoised(&image, clean)).transpose()?;
                Ok(clean.map(Arc::new))
            };
            let result = catch_unwind(AssertUnwindSafe(|| gpu.checked(work)))
                .unwrap_or_else(|_| Err(anyhow!("unexpected error")))
                .map_err(|e| e.context("AI noise reduction failed"));
            send(Message::Denoised { request, result });
        });
    }

    /// Replace the spots of the open photo that its settings ask for, and no others.
    fn update_healing(&mut self, ctx: &egui::Context, edits: &Edits) {
        let Some(document) = self.document.as_ref().filter(|document| document.is_ready()) else {
            return;
        };
        let Some(image) = document.image.as_ref().filter(|_| !self.healing) else {
            return;
        };
        let request = document.request;
        let spots = edits.spots.clone();
        let has_failed = self.not_healed.as_ref().is_some_and(|(of, not)| *of == request && *not == spots);
        if has_failed || image.healed().spots == spots {
            return;
        }
        self.healing = true;
        let (gpu, tx, ctx, image) = (self.gpu.clone(), self.tx.clone(), ctx.clone(), image.clone());
        thread::spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| image.heal(&gpu, &spots)))
                .unwrap_or_else(|_| Err(anyhow!("unexpected error")))
                .map_err(|e| e.context("Healing failed"));
            let _ = tx.send(Message::Healed { request, spots, result });
            ctx.request_repaint();
        });
    }

    /// Download or look for what the mask screen asks for.
    fn update_selecting(&mut self, ctx: &egui::Context, edits: &Edits) {
        let (Some(tool), Some(document)) = (&mut self.mask_tool, &self.document) else {
            self.seen = None;
            return;
        };
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        let send = move |message| {
            let _ = tx.send(message);
            ctx.request_repaint();
        };
        if std::mem::take(&mut tool.select.unwanted) {
            self.stops[1].store(true, Ordering::Relaxed);
        }
        if self.selecting.downloading.is_none()
            && let Some((model, has_file)) = tool.select.wanted.take()
        {
            self.selecting.downloading = Some(0.0);
            self.stops[1] = Arc::default();
            let (send, dialog, stop) = (send.clone(), self.dialog.clone(), self.stops[1].clone());
            thread::spawn(move || {
                let progress = |done| send(Message::SelectDownloading(done));
                let file = match has_file {
                    true => dialog.add_filter("AI models", &["safetensors"]).pick_file(),
                    false => None,
                };
                let result = match file {
                    Some(file) => model.take(&file, progress).and_then(|()| model.download(&stop, progress)),
                    None if has_file => {
                        return send(Message::SelectDownloadCanceled);
                    }
                    None => model.download(&stop, progress),
                };
                send(Message::SelectDownloaded(model, result));
            });
        }
        let Some(image) = document.image.as_ref().filter(|_| !self.selecting.working) else {
            return;
        };
        let Some(asked) = tool.select.request.take() else {
            return;
        };
        self.selecting.working = true;
        let request = document.request;
        let mut seen = self.seen.take().filter(|(of, _)| *of == request).map(|(_, seen)| seen).unwrap_or_default();
        // Nobody recognizes anything in a photo that is too dark.
        let look = Edits { exposure: edits.exposure, ..Edits::as_recorded() };
        let photo = self.gpu.render_small(image, &look, select_ai::EDGE);
        let gpu = self.gpu.clone();
        thread::spawn(move || {
            let work = || -> Result<Option<Picture>> {
                let photo = photo?;
                let found = select_ai::answer(&gpu, &photo, &asked.question, asked.method, &mut seen)?;
                let Some(mut weights) = found else {
                    return Ok(None);
                };
                if asked.wish == Wish::Background {
                    weights.iter_mut().for_each(|v| *v = 255 - *v);
                }
                Ok(Some(Picture {
                    name: asked.name().into(),
                    place: [0.0, 0.0, 1.0, 1.0],
                    pixels: Arc::new(Pixels::new([photo.width(), photo.height()], &weights)?),
                }))
            };
            let result = catch_unwind(AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err(anyhow!("unexpected error")))
                .map_err(|e| e.context("Selecting failed"));
            send(Message::Selected { request, asked, result, seen });
        });
    }

    fn selected(&mut self, asked: &Request, result: Result<Option<Picture>>) {
        let (Some(tool), Some(document)) = (&mut self.mask_tool, &self.document) else {
            return;
        };
        match result {
            Ok(Some(picture)) => {
                let masks = &mut self.library.photo(&document.path).edits.masks;
                let before = masks.clone();
                tool.found(asked, picture, masks);
                masks.trust_changes(&before);
            }
            Ok(None) => {
                let answer = tool.select.nothing_found(asked);
                self.say(answer, false);
            }
            Err(e) => self.report(Err(e)),
        }
    }

    /// The dialog for what to paste. The choice counts from when it is used.
    fn choose_parts(&mut self, ctx: &egui::Context, mut parts: Parts) {
        let targets = self.selected.len().max(1);
        let answer = self.copied.as_ref().map(|copied| parts::show(ctx, &mut parts, copied, targets));
        self.page = match answer {
            Some(None) => Some(Page::Paste(parts)),
            _ => None,
        };
        if let Some(Some(parts::Answer::Paste)) = answer {
            self.parts = parts;
            self.keep_preferences();
            self.paste();
        }
    }

    /// Put the chosen parts of the copied settings into the selected photos.
    fn paste(&mut self) {
        let Some(copied) = self.copied.clone() else {
            return;
        };
        if self.parts.has(Part::Crop) {
            self.finish_crop(Done::Keep); // or Esc would bring back the old one
        }
        self.commit();
        let targets = self.targets();
        let (parts, count) = (self.parts, targets.len());
        let result = self.library.change_together(targets, Some("Pasted settings".into()), move |_, edits| parts.put(&copied, edits));
        if let Some(notice) = parts.notice(count) {
            self.say(notice, false);
        }
        self.report(result);
    }

    /// Asks about a new preset with the settings of the open photo, or about one that is there.
    fn open_preset(&mut self, change: Option<(Name, presets::Task)>) {
        let (Some(path), Some(folder)) = (self.ready_path(), self.looks.clone()) else { return };
        self.finish_crop(Done::Keep);
        let edits = self.library.photo(&path).edits.clone();
        let dialog = match change {
            None => Ok(presets::Dialog::save(&folder, &edits, &self.preset_group)),
            Some((key, task)) => presets::Dialog::change(&folder, key, task, &edits),
        };
        match dialog {
            Ok(dialog) => (self.preset, self.page) = (Some(dialog), Some(Page::Preset)),
            Err(e) => self.report(Err(e)),
        }
    }

    fn show_preset(&mut self, ctx: &egui::Context) {
        let answer = self.preset.as_mut().map(|dialog| dialog.show(ctx));
        if let Some(None) = answer {
            return;
        }
        self.page = None;
        let dialog = self.preset.take().filter(|_| answer == Some(Some(presets::Answer::Finish)));
        let (Some(dialog), Some(folder)) = (dialog, &self.looks) else { return };
        match dialog.finish(folder) {
            Ok((said, group)) => {
                shelf::update_own(folder);
                self.browser.own_changed(&group);
                self.preset_group = group;
                self.say(said, false);
            }
            // With everything that was typed.
            Err(e) => {
                (self.preset, self.page) = (Some(dialog), Some(Page::Preset));
                self.report(Err(e));
            }
        }
    }

    /// Do something with a mask of the open photo, or with the one that is being changed.
    fn change_mask(&mut self, ctx: &egui::Context, mask: Option<usize>, action: MaskAction) {
        // Without the mask screen nobody would see it.
        let Some(path) = self.ready_path().filter(|_| !self.grid && !self.full_screen) else { return };
        if matches!(action, MaskAction::Paste { .. }) && self.copied_mask.is_some() && self.mask_tool.is_none() {
            self.switch(ctx, Tool::Masks);
        }
        self.commit(); // what was done before is a step of its own
        let Some(tool) = &mut self.mask_tool else { return };
        let photo = self.library.photo(&path);
        let mask = mask.unwrap_or(tool.current());
        let before = photo.edits.masks.clone();
        let copied = self.copied_mask.as_ref().map(|(_, mask)| mask);
        let mut notice = None;
        match tool.act(mask, action.clone(), copied, &mut photo.edits.masks) {
            Ok(what) => {
                photo.edits.masks.trust_changes(&before);
                if photo.edits.masks != before {
                    photo.call_it(what); // or the next change would be called that
                }
                if action == MaskAction::Copy {
                    self.copied_mask = before.get(mask).map(|mask| (path.clone(), mask.clone()));
                    notice = Some("Copied the mask".to_owned());
                }
                let from_other = self.copied_mask.as_ref().is_some_and(|(from, mask)| *from != path && mask.has_place());
                if matches!(action, MaskAction::Paste { .. }) && from_other {
                    notice = Some("The mask is at the same place as in the other photo. Check whether it fits".into());
                }
            }
            Err(why) => notice = Some(why),
        }
        self.commit();
        if let Some(notice) = notice {
            self.say(notice, false);
        }
    }

    fn follow(&mut self, ctx: &egui::Context, follow: Follow) {
        let Some(path) = self.document.as_ref().map(|document| document.path.clone()) else { return };
        match follow {
            // Together they could fill the memory.
            Follow::Ask(_) | Follow::Again(_) if self.export.is_some() => self.say("Wait until the photos are saved", false),
            Follow::Ask(_) if self.following.is_some() => self.say("Latent is still looking for another mask", false),
            Follow::Ask(mask) => {
                self.page = Some(Page::Follow(Choice { mask, all: false, settings: false }));
            }
            Follow::Right(mask) => {
                let edits = &mut self.library.photo(&path).edits;
                if let Some(found) = edits.masks.edit().get_mut(mask).and_then(|mask| mask.found.as_mut()) {
                    found.sure = 1.0;
                }
                self.check_next(ctx);
            }
            Follow::Next => self.check_next(ctx),
            Follow::Again(mask) => {
                let unsure = |path: &&PathBuf| self.library.summary(path).unsure;
                let targets = self.strip.photos().iter().filter(unsure).cloned().collect();
                self.stop_checking();
                self.start_following(ctx, mask, targets, false, true);
            }
        }
    }

    /// The dialog for where to look for a mask.
    fn ask_where(&mut self, ctx: &egui::Context, mut choice: Choice) {
        let Some(open) = self.document.as_ref().map(|document| document.path.clone()) else {
            self.page = None;
            return;
        };
        let others = |all: bool| -> Vec<PathBuf> {
            let wanted = |path: &&PathBuf| **path != open && (all || self.selected.contains(*path));
            self.strip.shown().filter(wanted).cloned().collect()
        };
        let answer = follow::ask(ctx, &mut choice, others(false).len(), others(true).len());
        if answer == Some(true) {
            let targets = others(choice.all);
            self.start_following(ctx, choice.mask, targets, choice.settings, false);
        }
        self.page = answer.is_none().then_some(Page::Follow(choice));
    }

    /// Look in the background for what a mask of the open photo shows. With `again`, also where it was
    /// found before.
    fn start_following(&mut self, ctx: &egui::Context, mask: usize, targets: Vec<PathBuf>, settings: bool, again: bool) {
        let Some(job) = self.prepare_following(mask, targets, settings, again) else { return };
        let Some(following) = &self.following else { return };
        let stop = following.progress.stop.clone();
        let (gpu, tx, ctx) = (self.gpu.clone(), self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let tell = |news| {
                let _ = tx.send(Message::Follow(news));
                ctx.request_repaint();
            };
            let work = || follow::run(&gpu, &job, &stop, &tell);
            let result = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("unexpected error")));
            tell(News::Done(result));
        });
    }

    fn prepare_following(&mut self, mask: usize, targets: Vec<PathBuf>, settings: bool, again: bool) -> Option<Job> {
        let path = self.document.as_ref()?.path.clone();
        let photo = self.library.photo(&path);
        if self.following.is_some() || targets.is_empty() || mask >= photo.edits.masks.len() {
            return None;
        }
        let since_1970 = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        let new = since_1970.as_micros() as u64;
        let mask = &mut photo.edits.masks.edit()[mask];
        // Whoever starts from it says that it is right.
        let of = mask.found.map_or(new, |found| found.of);
        mask.found = Some(Found { of, sure: 1.0 });
        let mask = mask.clone();
        let edits = photo.edits.clone();
        self.commit();
        self.library.finish();

        let edited = |path: &&PathBuf| self.library.summary(path).edited;
        let others = self.strip.photos().iter().filter(edited).filter(|other| **other != path);
        let others = others.map(|path| (path.clone(), self.library.edits(path)));
        let examples = std::iter::once((path.clone(), Some(edits.clone()))).chain(others).collect();
        let progress = batch::Progress::saying(["Looking…", "Looked at"], targets.len());
        self.followed = None;
        let outcome = Outcome { of, total: targets.len(), ..Default::default() };
        self.following = Some(Following { getting: None, progress, mask, edits: settings.then_some(edits), outcome });
        Some(Job { of, examples, targets, again })
    }

    fn follow_news(&mut self, news: News) {
        let Some(following) = &mut self.following else { return };
        match news {
            News::Getting(done) => following.getting = Some(done),
            News::Started => {
                following.getting = None;
                following.progress.start(Instant::now());
            }
            News::Looked(path, answer) => {
                following.progress.one_done(Ok(()), Instant::now());
                let photo = self.library.photo(&path);
                match following.put(&path, answer, photo) {
                    Ok(()) => {}
                    Err(failure) => following.outcome.failed.push(failure),
                }
                following.outcome.changes = self.library.changes();
            }
            News::Done(result) => {
                let Some(Following { progress, mut outcome, .. }) = self.following.take() else { return };
                outcome.stopped = progress.is_stopping() && progress.done < outcome.total;
                match result {
                    Ok(()) => self.followed = Some(outcome),
                    Err(e) => self.report(Err(e.context("Looking for it failed"))),
                }
            }
        }
    }

    /// How far looking for a mask is, or how it went. Returns the room that is left above.
    fn show_followed(&mut self, ctx: &egui::Context, canvas: Rect) -> Rect {
        if let Some(following) = &self.following {
            let Some(done) = following.getting else {
                return batch::show_progress(ctx, "found", canvas, &following.progress, false);
            };
            let stop = &following.progress.stop;
            let (area, _) = batch::bar(ctx, "found", canvas, "Getting the AI model…", 30.0, Some(done), |ui| {
                if !stop.load(Ordering::Relaxed) && cross(ui, "Stop").clicked() {
                    stop.store(true, Ordering::Relaxed);
                }
            });
            return area;
        }
        let Some(followed) = &self.followed else { return canvas };
        let unsure = self.strip.unsure(&self.library);
        let can_undo = !followed.changed.is_empty() && followed.changes == self.library.changes();
        let (area, (check, undo, close)) = batch::bar(ctx, "found", canvas, &followed.text(unsure), 170.0, None, |ui| {
            let check = unsure > 0 && ui.add(controls::primary("Check")).on_hover_text("Go through them").clicked();
            let hint = "Take back what this did in all these photos";
            let undo = can_undo && ui.button("Undo").on_hover_text(hint).clicked();
            (check, undo, cross(ui, "Close").clicked())
        });
        if undo && let Some(followed) = self.followed.take() {
            self.undo_following(&followed);
        } else if close || check {
            self.followed = None;
        }
        if check {
            self.checking = Some(false);
            self.strip.show_unsure(true);
            self.check_next(ctx);
        }
        area
    }

    fn undo_following(&mut self, followed: &Outcome) {
        let mut result = Ok(());
        for (path, before) in &followed.changed {
            let photo = self.library.photo(path);
            result = result.and(if photo.can_undo() {
                photo.undo(path)
            } else {
                // Its steps are forgotten by now.
                serde_json::from_slice(before).map_err(Into::into).and_then(|before| {
                    photo.edits = before;
                    photo.commit(path)
                })
            });
        }
        self.report(result);
    }

    /// Open the next photo with a mask that Latent isn't sure about.
    fn check_next(&mut self, ctx: &egui::Context) {
        self.commit();
        self.strip.update(&mut self.library, &mut self.selected);
        let Some(open) = self.document.as_ref().map(|document| document.path.clone()) else { return };
        let photos = self.strip.photos();
        let here = photos.iter().position(|path| *path == open).unwrap_or(0);
        let order = photos[here..].iter().skip(1).chain(&photos[..here]).chain([&open]);
        let next = order.into_iter().find(|path| self.library.summary(path).unsure).cloned();
        match next {
            Some(next) => {
                self.checking = Some(true);
                if self.grid {
                    self.show_grid(ctx, false);
                }
                if next != open {
                    self.turn_to(ctx, next);
                }
            }
            None => {
                self.stop_checking();
                self.say("All masks are checked", false);
            }
        }
    }

    fn stop_checking(&mut self) {
        if self.checking.take().is_some() {
            self.strip.show_unsure(false);
        }
    }

    /// Turn photos so that their lines are level. Looks at them in the background.
    fn straighten(&mut self, ctx: &egui::Context, ask: Ask) {
        if self.leveling.is_some() {
            return;
        }
        let photos = match ask {
            Ask::This | Ask::Upright => self.document.iter().map(|d| d.path.clone()).collect(),
            Ask::All => self.targets(),
        };
        self.library.finish();
        let jobs: Vec<(PathBuf, u8)> = photos
            .into_iter()
            .map(|path| {
                let edits = self.library.edits(&path);
                let edits = edits.or_else(|| library::saved_edits(&path).ok());
                (path, edits.unwrap_or_default().crop.turns)
            })
            .collect();
        self.leveling = Some(Leveling {
            done: 0,
            total: jobs.len(),
            changed: 0,
        });
        let (gpu, tx, ctx) = (self.gpu.clone(), self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            for (path, turns) in jobs {
                let work = || straighten::of_file(&gpu, &path, turns).ok();
                let level = catch_unwind(AssertUnwindSafe(work)).ok().flatten();
                let found = level.filter(|(level, _)| match ask {
                    Ask::Upright => level.upright().is_some(),
                    _ => level.answer().is_some(),
                });
                let _ = tx.send(Message::Leveled { path, turns, found, ask });
                ctx.request_repaint();
            }
        });
    }

    fn leveled(&mut self, path: &Path, turns: u8, found: Option<(Level, [f32; 2])>, ask: Ask) {
        let Some(mut leveling) = self.leveling.take() else {
            return;
        };
        let alone = leveling.total == 1;
        let open = self.document.as_ref().filter(|d| d.path == path);
        let image = open.and_then(|d| d.image.as_ref());
        let photo = self.library.photo(path);
        let mut result = Ok(());
        // Unless the user turned it on its side in the meantime.
        let found = found.filter(|_| photo.edits.crop.turns == turns);
        let mut only_level = false;
        if let Some((level, size)) = found {
            let angle = level.angle;
            leveling.changed += 1;
            match (&mut self.crop_tool, image) {
                (Some(tool), Some(image)) => {
                    let crop = &mut photo.edits.crop;
                    let perspective = if ask == Ask::Upright {
                        let lean = level.upright().map_or(0.0, |(_, lean)| lean);
                        only_level = lean == 0.0;
                        let [w, h] = image.size();
                        let lean = lean * w.hypot(h) / 2.0 / w.max(h);
                        // Half the diagonal of 36 x 24 mm.
                        let focal = image.lenses.shot.focal_35 / 21.63;
                        Perspective::upright(lean, if focal.is_finite() { focal } else { 0.0 })
                    } else {
                        crop.perspective
                    };
                    tool.adjust(crop, angle, perspective, image.size());
                }
                _ if alone => return, // the crop screen was closed before this was ready
                _ => {
                    result = photo.commit(path);
                    photo.edits.crop = photo.edits.crop.straightened(angle, size);
                    result = result.and(photo.commit(path));
                }
            }
        }
        leveling.done += 1;
        let Leveling { done, total, changed } = leveling;
        if done < total {
            self.leveling = Some(leveling);
        } else if alone && changed == 0 {
            self.say("No clear lines to straighten this photo by", false);
        } else if only_level {
            self.say("The upright lines aren't clear enough. Only leveled the photo", false);
        } else if !alone {
            let rest = if changed < total { ". The others have no clear lines" } else { "" };
            self.say(format!("Straightened {changed} of {total} photos{rest}"), false);
        }
        self.report(result);
    }

    /// Ask where to, then export in the background.
    fn start_export(&mut self, ctx: &egui::Context) {
        if self.export.is_some() {
            return;
        }
        if self.following.is_some() {
            return self.say("Wait until Latent has looked at all photos", false);
        }
        // Those that aren't in memory are read when it is their turn.
        self.library.finish();
        let jobs: Vec<(PathBuf, Option<Edits>)> = self
            .targets()
            .into_iter()
            .map(|path| {
                let edits = self.library.edits(&path);
                (path, edits)
            })
            .collect();
        let Some(first) = jobs.first().map(|(path, _)| path.clone()) else {
            return;
        };
        self.keep_preferences();
        let progress = batch::Progress::new(jobs.len());
        let stop = progress.stop.clone();
        (self.export, self.exported) = (Some(progress), None);
        let (gpu, tx, ctx, options) =
            (self.gpu.clone(), self.tx.clone(), ctx.clone(), self.options.clone());
        // The AI needs seconds for each photo, and has done the open one. With several photos that would be
        // in memory until its turn comes.
        let open = self.document.as_ref().filter(|document| document.path == first && document.denoised == Denoised::Yes);
        let is_wanted = matches!(&jobs[..], [(_, Some(edits))] if edits.ai_denoise > 0.0);
        let clean = open.filter(|_| is_wanted).and_then(|document| document.image.clone());
        let (dialog, last) = (self.dialog.clone(), self.export_folder.clone());
        thread::spawn(move || {
            let send = |message| {
                let _ = tx.send(message);
                ctx.request_repaint();
            };
            let folder = &first_folder_for(&first, last);
            let dialog = dialog.set_directory(folder);
            let to = if jobs.len() == 1 {
                let name = export::free_path(&options.path(folder, &first, 1), options.format);
                dialog
                    .add_filter(options.format.name(), options.format.extensions())
                    .set_file_name(name.file_name().unwrap_or_default().to_string_lossy())
                    .save_file()
                    .map(|to| To::File(export::typed_path(to, options.format)))
            } else {
                dialog.pick_folder().map(To::Folder)
            };
            if let Some(to) = &to {
                send(Message::ExportStarted);
                let done = |result| send(Message::Exported(result));
                // If there is no room for it, it's made again.
                let clean = clean.and_then(|image| image.clean_copy(&gpu).ok().flatten());
                batch::export_with(&gpu, &jobs, clean, to, &options, &stop, &done);
            }
            send(Message::ExportFinished(to.map(|to| to.path().to_owned())));
        });
    }

    /// The next export starts where this one went.
    fn remember_export(&mut self, to: &Path) {
        self.export_folder = if to.is_dir() { Some(to.to_owned()) } else { to.parent().map(Path::to_owned) };
        self.keep_preferences();
    }

    fn export_finished(&mut self, ctx: &egui::Context, to: Option<PathBuf>) {
        let Some(export) = self.export.take() else {
            return;
        };
        let summary = to.map(|to| export.finished(to));
        // Don't leave without a word about photos that are missing.
        let must_see = |summary: &batch::Summary| !summary.failed.is_empty() && !summary.stopped;
        if std::mem::take(&mut self.closing) && !summary.as_ref().is_some_and(must_see) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        match summary {
            Some(summary) if summary.has_list() => self.exported = Some(summary),
            Some(summary) => self.say(summary.text(), !summary.failed.is_empty()),
            None => {}
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Trouble(why) => self.say(why, true),
                Message::Dated(dates) => self.sorting.dated(dates),
                Message::Trashed(going, outcome) => self.trashed(ctx, &going, outcome),
                Message::Listed(folder, changes, listing) => self.listed(ctx, &folder, changes, listing),
                Message::Picked(path) => {
                    self.picking = false;
                    if let Some(path) = path {
                        self.open(ctx, path);
                    }
                }
                Message::Imported(result) => {
                    self.picking = false;
                    match result {
                        Ok(true) => self.say("Added to the list", false),
                        Ok(false) => {}
                        Err(e) => self.report(Err(e)),
                    }
                }
                Message::Importing(done) => self.importing = Some(done),
                Message::FromLightroom(found, failed) => self.edits_imported(found, failed),
                Message::Downloading(done) => self.ai = Ai::Downloading(done),
                Message::Downloaded(request, model, result) => {
                    self.ai = Ai::Ready;
                    if let (Ok(()), Some(document)) = (&result, &mut self.document)
                        && document.denoised == Denoised::NeedsModel(model)
                    {
                        document.denoised = Denoised::No;
                        // That is what it was downloaded for. Nobody asked for it in another photo.
                        if document.request == request {
                            self.library.photo(&document.path).edits.ai_denoise = 100.0;
                        }
                    }
                    if !self.stops[0].load(Ordering::Relaxed) {
                        self.report(result);
                    }
                }
                Message::Denoising(done) => self.ai = Ai::Working(done),
                Message::Denoised { request, result } => {
                    self.ai = Ai::Ready;
                    let current = self.document.as_mut().filter(|d| d.request == request);
                    match (current, result) {
                        (Some(document), Ok(Some(image))) => {
                            document.image = Some(image);
                            document.denoised = Denoised::Yes;
                        }
                        (Some(document), Err(e)) => {
                            document.denoised = Denoised::Failed;
                            self.report(Err(e));
                        }
                        _ => {}
                    }
                }
                Message::Healed { request, spots, result } => {
                    self.healing = false;
                    if result.is_err() {
                        self.not_healed = Some((request, spots));
                    }
                    self.report(result);
                }
                Message::SelectDownloadCanceled => self.selecting.downloading = None,
                Message::SelectDownloading(done) => self.selecting.downloading = Some(done),
                Message::SelectDownloaded(model, result) => {
                    self.selecting.downloading = None;
                    if let (Ok(()), Some(tool)) = (&result, &mut self.mask_tool) {
                        tool.downloaded(model);
                    }
                    if !self.stops[1].load(Ordering::Relaxed) {
                        self.report(result);
                    }
                }
                Message::Selected { request, asked, result, seen } => {
                    self.selecting.working = false;
                    if self.document.as_ref().is_some_and(|d| d.request == request) {
                        self.seen = Some((request, seen));
                        self.selected(&asked, result);
                    }
                }
                Message::Follow(news) => self.follow_news(news),
                Message::Leveled { path, turns, found, ask } => self.leveled(&path, turns, found, ask),
                Message::ExportStarted => {
                    if let Some(export) = &mut self.export {
                        export.start(Instant::now());
                    }
                }
                Message::Exported(result) => {
                    if let Some(export) = &mut self.export {
                        export.one_done(result, Instant::now());
                    }
                }
                Message::ExportFinished(to) => {
                    if let Some(to) = &to {
                        self.remember_export(to);
                    }
                    self.export_finished(ctx, to);
                }
                Message::Merging(done) => {
                    if let Some(export) = &mut self.export {
                        export.share = Some(done);
                    }
                }
                Message::Merged(photos, result) => self.merged(ctx, &photos, result),
                Message::Library(event) => self.library_event(ctx, event),
                Message::Copying(event) => self.copying_event(ctx, event),
                Message::Load { request, event } => {
                    if request == self.latest.load(Ordering::Relaxed)
                        && let Some(document) = &mut self.document
                    {
                        document.apply(*event);
                    }
                }
            }
        }
    }

    fn save_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.screenshot else {
            return;
        };
        let Some(document) = &self.document else {
            return;
        };
        let busy = matches!(document.state, State::Loading)
            || matches!(self.ai, Ai::Working(_))
            || self.healing
            || !self.strip.is_done(&self.library);
        if busy || shot.requested {
            return;
        }
        shot.requested = true;
        let (path, ctx2) = (shot.path.clone(), ctx.clone());
        ctx.request_screenshot(move |shot| {
            let [w, h] = shot.resolution();
            let rgba = shot.pixels().iter().flat_map(|c| c.to_array()).collect();
            let saved = image::RgbaImage::from_raw(w as u32, h as u32, rgba)
                .is_some_and(|img| img.save(&path).is_ok());
            if !saved {
                std::process::exit(1);
            }
            ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx2.request_repaint();
        });
    }
}

/// The folder that the dialog for an export of this photo starts in: where the last one went, or that of the
/// photo if there is no such folder anymore.
fn first_folder_for(photo: &Path, last: Option<PathBuf>) -> PathBuf {
    last.filter(|folder| folder.is_dir()).unwrap_or_else(|| photo.parent().unwrap_or(Path::new("")).to_owned())
}

/// Like [`load`], whatever happens in there. Returns whether the result is still wanted.
fn load_guarded(path: &Path, gpu: &Gpu, send: &(dyn Fn(LoadEvent) -> bool + Sync), wanted: &(dyn Fn() -> bool + Sync)) -> bool {
    let work = || gpu.checked(|| load(path, gpu, send, wanted));
    let result = catch_unwind(AssertUnwindSafe(work));
    let Err(e) = result.unwrap_or_else(|_| Err(anyhow!("unexpected error"))) else {
        return true;
    };
    // The small picture was only for the first moments. Now nothing better follows.
    if wanted() {
        let large = || gpu.checked(|| open::large_preview(gpu, path));
        if let Ok(Ok(image)) = catch_unwind(AssertUnwindSafe(large)) {
            send(LoadEvent::Preview(image));
        }
    }
    send(LoadEvent::Failed(format!("{e:#}")))
}

/// Runs on a loader thread. `send` returns false when the result is no longer wanted.
fn load(
    path: &Path,
    gpu: &Gpu,
    send: &(dyn Fn(LoadEvent) -> bool + Sync),
    wanted: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    if !wanted() {
        return Ok(());
    }
    if let Some(picture) = raw::open_picture(path) {
        let picture = picture?.into_rgba8();
        if !wanted() {
            return Ok(());
        }
        let proxy = Proxy::from_picture(&picture);
        send(LoadEvent::Picture(
            gpu.upload_picture(picture.into())?,
            proxy,
        ));
        return Ok(());
    }
    thread::scope(|scope| {
        let preview = scope.spawn(|| {
            let file = RawFile::open(path).ok()?;
            open::preview(gpu, path, &file, |image| {
                send(LoadEvent::Preview(image));
            });
            // The first photo of a camera loads what is known about its colors. The window shouldn't
            // wait for that.
            file.color().ok().and_then(|color| White::of(&color, &Edits::default()))
        });
        let Some((negative, image)) = open::develop(gpu, path, wanted)? else {
            return Ok(());
        };
        let raw = LoadEvent::Raw {
            proxy: gpu.proxy(&image)?,
            image,
            model: Model::for_photo(&negative),
            camera: negative.camera,
        };
        // Or it would replace the finished photo.
        let _ = preview.join();
        send(raw);
        Ok(())
    })
}

/// Uses what [`Proxy::white_balance`] found, as light if this is a raw.
fn set_white(edits: &mut Edits, color: Option<ColorParams>, (temperature, tint): (f32, f32)) {
    (edits.light, edits.temperature, edits.tint) = (Light::default(), temperature, tint);
    if let Some(mut white) = color.and_then(|color| White::of(&color, edits)) {
        let Light { kelvin, tint } = white.now;
        white.now = Light { kelvin: (kelvin / 10.0).round() * 10.0, tint: tint.round() + 0.0 };
        white.put(edits);
    }
}

fn long_side(image: &GpuImage) -> f32 {
    image.size().into_iter().fold(1.0, f32::max)
}

impl Document {
    fn apply(&mut self, event: LoadEvent) {
        match event {
            LoadEvent::Preview(image) => self.show(image),
            LoadEvent::Raw {
                image,
                proxy,
                camera,
                model,
            } => {
                self.finish(image);
                self.denoised = match model {
                    None => Denoised::Unsuitable,
                    Some(model) if model.is_here() => Denoised::No,
                    Some(model) => Denoised::NeedsModel(model),
                };
                self.proxy = Some(proxy);
                self.state = State::Raw { camera };
            }
            LoadEvent::Picture(image, proxy) => {
                self.finish(image);
                self.proxy = Some(proxy);
                self.state = State::Picture;
            }
            LoadEvent::Failed(why) => self.state = State::Failed(why),
        }
    }

    /// Previews are often smaller than the raw: keep the same area on screen when swapping.
    fn show(&mut self, image: GpuImage) {
        let width = image.width as f32;
        if let (Some(zoom), Some(old)) = (&mut self.zoom, &self.image) {
            *zoom *= old.width as f32 / width;
        } else if let (Some(zoom), Some(carried)) = (&mut self.zoom, &mut self.carried) {
            *zoom = carried.zoom * carried.long / long_side(&image);
            carried.set = Some(*zoom);
        }
        self.image = Some(Arc::new(image));
    }

    /// The finished photo instead of its preview.
    fn finish(&mut self, image: GpuImage) {
        let is_new = self.image.is_none();
        let before = self.zoom;
        self.show(image);
        if let Some(carried) = self.carried.take()
            && carried.exact
            && before.is_some()
            && (is_new || before == carried.set)
        {
            self.zoom = Some(carried.zoom);
        }
    }

    /// The zoom for the next photo.
    fn carry(&self) -> Option<Carried> {
        let zoom = self.zoom?;
        // Nobody has seen this one, or changed its zoom.
        if let Some(carried) = self.carried.filter(|carried| self.image.is_none() || carried.set == Some(zoom)) {
            return Some(Carried { set: None, ..carried });
        }
        let long = long_side(self.image.as_ref()?);
        Some(Carried { zoom, long, exact: self.is_ready(), set: None })
    }

    fn is_ready(&self) -> bool {
        matches!(self.state, State::Raw { .. } | State::Picture)
    }

    fn status(&self, crop: &Crop) -> String {
        let mut parts = Vec::new();
        if let Some(image) = &self.image {
            let [w, h] = crop.output_size(image.size());
            parts.push(format!("{w} × {h}"));
        }
        match &self.state {
            State::Loading if self.image.is_some() => parts.push("Developing…".into()),
            State::Loading => parts.push("Opening…".into()),
            State::Raw { camera, .. } => parts.push(camera.clone()),
            State::Picture => {}
            State::Failed(_) if self.image.is_some() => {
                parts.push("Only the camera's preview: the raw data couldn't be decoded".into());
            }
            State::Failed(_) => {}
        }
        parts.join("    ")
    }
}

/// The line between the photo without adjustments and the finished one.
fn paint_split(painter: &egui::Painter, canvas: Rect, at: f32) {
    let shade = egui::Stroke::new(3.0, Color32::from_black_alpha(90));
    painter.vline(at, canvas.y_range(), shade);
    painter.vline(at, canvas.y_range(), egui::Stroke::new(1.0, Color32::WHITE));
    painter.circle(pos2(at, canvas.center().y), 6.0, Color32::WHITE, shade);
    for (text, x, align) in [("Before", at - 12.0, Align2::RIGHT_TOP), ("After", at + 12.0, Align2::LEFT_TOP)] {
        let place = pos2(x, canvas.top() + 12.0);
        let font = theme::font(13.0);
        painter.text(place + vec2(1.0, 1.0), align, text, font.clone(), Color32::from_black_alpha(200));
        painter.text(place, align, text, font, Color32::WHITE);
    }
}

/// How far two fingers on a trackpad moved, or `None` if the wheel of a mouse was used last. Fingers
/// move the photo and pinching zooms, while a wheel zooms. Only Macs tell the two apart.
fn swiped(ctx: &egui::Context) -> Option<Vec2> {
    use egui::MouseWheelSource::{Momentum, Trackpad};
    // egui spreads a large step over the next frames, so this has to be known then, too.
    let id = egui::Id::unique("trackpad");
    let mut by_fingers = ctx.data(|data| data.get_temp(id)).unwrap_or(false);
    let mut moved = Vec2::ZERO;
    ctx.input(|i| {
        for event in &i.events {
            if let egui::Event::MouseWheel { delta, source, modifiers, .. } = event {
                by_fingers = matches!(source, Trackpad | Momentum);
                if by_fingers && !modifiers.command {
                    moved += *delta;
                }
            }
        }
    });
    ctx.data_mut(|data| data.insert_temp(id, by_fingers));
    by_fingers.then_some(moved)
}

/// What the keys say about the zoom.
#[derive(Clone, Copy, Default)]
struct Asked {
    fit: bool,
    /// Between all of the photo and 100%.
    switch: bool,
}

/// The Space key is held to move the photo while a tool wants the mouse.
struct Hand {
    since: f64,
    moved: bool,
}

/// What the Space key does. Held for longer than this, it isn't meant to switch the zoom.
const TAP: f64 = 0.3;

fn asked(ctx: &egui::Context, hand: &mut Option<Hand>, keys: bool, covered: bool) -> Asked {
    ctx.input(|i| {
        // Not again and again while it is held.
        let is_press = |event: &egui::Event| {
            matches!(event, egui::Event::Key { key: Key::Space, pressed: true, repeat: false, .. })
        };
        let is_pressed = keys && i.events.iter().any(is_press);
        let mut switch = is_pressed && !covered;
        // Not in the middle of a stroke.
        if is_pressed && covered && !i.pointer.primary_down() {
            *hand = Some(Hand { since: i.time, moved: false });
        }
        if !i.key_down(Key::Space) || !keys {
            switch |= hand.take().is_some_and(|hand| keys && !hand.moved && i.time - hand.since < TAP);
        }
        Asked { fit: keys && i.key_pressed(Key::F) && !i.modifiers.command, switch }
    })
}

/// The next larger or smaller of the usual scales. What is smaller than the window fits it instead.
fn next_scale(now: f32, closer: bool) -> f32 {
    const SCALES: [f32; 17] =
        [0.05, 0.1, 0.17, 0.25, 0.33, 0.5, 0.67, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 32.0];
    // One that is only a rounding error away isn't the next.
    let next = match closer {
        true => SCALES.into_iter().find(|scale| *scale > now * 1.01),
        false => SCALES.into_iter().rev().find(|scale| *scale < now * 0.99),
    };
    next.unwrap_or(now)
}

/// Handle mouse and keys for an image of `size` pixels, then return the visible part of the image and
/// the scale it is shown at. If it is `covered` by something else that wants the left mouse button,
/// the others move the image. There is a `margin` around it as long as all of it is shown.
///
/// `asked` is what the keys say. Nothing for the photo that is only there to compare.
fn navigate(
    ui: &egui::Ui,
    rect: Rect,
    (kept_zoom, center): (&mut Option<f32>, &mut Vec2),
    asked: Asked,
    size: Vec2,
    margin: f32,
    covered: bool,
) -> (View, f32, egui::Response) {
    let ppp = ui.ctx().pixels_per_point();
    let window = rect.size() * ppp;
    // Never enlarge small images just to fill the window.
    let room = (window - Vec2::splat(2.0 * margin * ppp)).max(Vec2::splat(1.0));
    let fit = (room.x / size.x).min(room.y / size.y).min(1.0);

    let response = ui.interact(rect, ui.scope_id().with(("image", rect.min.x as i32)), Sense::click_and_drag());
    let mut zoom = kept_zoom.unwrap_or(fit);
    let mut target = *kept_zoom;
    let mut anchor = rect.center();
    let swipe = swiped(ui.ctx());
    let (scroll, pinch) =
        ui.input(|i| (if swipe.is_some() { 0.0 } else { i.smooth_scroll_delta.y }, i.zoom_delta()));
    let hover = match ui.rect_contains_pointer(rect) {
        true if covered => ui.ctx().pointer_hover_pos(),
        _ => response.hover_pos(),
    };
    if let Some(pointer) = hover {
        let factor = pinch * (scroll * 0.004).exp();
        if factor != 1.0 {
            target = Some((zoom * factor).clamp(fit.min(0.05), 32.0));
            anchor = pointer;
        }
    }
    if response.double_clicked() {
        target = if kept_zoom.is_none() {
            Some(1.0)
        } else {
            None
        };
        anchor = response.interact_pointer_pos().unwrap_or(anchor);
    }
    if asked.switch {
        target = kept_zoom.is_none().then_some(1.0);
    }
    if asked.fit || target.is_some_and(|z| z <= fit) {
        target = None;
    }

    // Keep the image point under the pointer where it is while the scale changes.
    let from_center = (anchor - rect.center()) * ppp;
    let new_zoom = target.unwrap_or(fit);
    *center += from_center / (size * zoom) - from_center / (size * new_zoom);
    *kept_zoom = target;
    zoom = new_zoom;
    let drag = ui.input(|i| {
        let other = i.pointer.secondary_down() || i.pointer.middle_down();
        let is_here = i.pointer.press_origin().is_some_and(|at| rect.contains(at));
        if covered && other && is_here { i.pointer.delta() } else { Vec2::ZERO }
    });
    let swipe = swipe.filter(|_| hover.is_some()).unwrap_or_default();
    *center -= (response.drag_delta() + drag + swipe) * ppp / (size * zoom);

    // Don't let the image be dragged out of sight; center it on an axis where all of it fits.
    let shown = window / (size * zoom);
    let clamp = |center: f32, shown: f32| {
        if shown >= 1.0 {
            0.5
        } else {
            center.clamp(shown / 2.0, 1.0 - shown / 2.0)
        }
    };
    *center = vec2(
        clamp(center.x, shown.x),
        clamp(center.y, shown.y),
    );
    let min = *center - shown / 2.0;
    (
        View {
            min: min.into(),
            size: shown.into(),
        },
        zoom,
        response,
    )
}

impl App {
    /// Whether keys are shortcuts now: nobody is typing, and nothing is on top of the window.
    fn takes_keys(&self, ctx: &egui::Context) -> bool {
        let is_listing = self.exported.as_ref().is_some_and(|summary| summary.listed);
        !ctx.text_edit_focused() && self.page.is_none() && !is_listing && !egui::Popup::is_any_open(ctx)
    }

    fn keys(&mut self, ctx: &egui::Context) {
        const STARS: [Key; 6] = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5];
        if self.checking.is_some() && self.mask_tool.is_none() && self.checking != Some(true) {
            self.stop_checking(); // left with a key
        }
        if !self.takes_keys(ctx) {
            return;
        }
        // The Tab key would go from one button to the next, and the arrows on from there. Nothing shows where
        // that is, and they are shortcuts.
        ctx.memory_mut(|memory| {
            if let Some(focused) = memory.focused() {
                memory.surrender_focus(focused);
            }
            memory.move_focus(egui::FocusDirection::None);
        });
        let (mut actions, mut commands) = (Vec::new(), Vec::new());
        let (mut enter, mut escape) = (false, false);
        // Where to in the grid.
        let mut goal = None;
        ctx.input(|i| {
            for event in &i.events {
                match event {
                    egui::Event::Copy => actions.push(Action::Copy),
                    egui::Event::Paste(_) | egui::Event::PasteImage(_) => {
                        actions.push(Action::Paste);
                        self.pasted = true;
                    }
                    // egui says nothing of Ctrl+V if there is neither text nor a picture to paste, like after
                    // copying a file. Only that the key was let go.
                    egui::Event::Key { key: Key::V, pressed: false, modifiers, .. } => {
                        if !std::mem::take(&mut self.pasted) && system::is_ctrl(*modifiers) && !modifiers.shift {
                            actions.push(Action::Paste);
                        }
                    }
                    // AltGr types signs.
                    egui::Event::Key { modifiers, .. } if modifiers.command && !system::is_ctrl(*modifiers) => {}
                    egui::Event::Key { key, physical_key, pressed: true, modifiers, .. } => {
                        let ctrl = modifiers.command;
                        // With Shift, on to the next photo.
                        let mark = |change| match modifiers.shift {
                            true => Command::MarkAndGo(change),
                            false => Command::Mark(change),
                        };
                        // Shift and a digit type another sign, and on some keyboards the digits need Shift.
                        let stars = [Some(*key), *physical_key].into_iter().flatten().find_map(|key| {
                            STARS.iter().position(|star| *star == key)
                        });
                        match key {
                        Key::ArrowRight if modifiers.shift => commands.push(Command::Extend(1)),
                        Key::ArrowLeft if modifiers.shift => commands.push(Command::Extend(-1)),
                        Key::ArrowRight => commands.push(Command::Step(1)),
                        Key::ArrowLeft => commands.push(Command::Step(-1)),
                        Key::ArrowDown | Key::ArrowUp | Key::Home | Key::End if self.grid => {
                            goal = Some((*key, modifiers.shift));
                        }
                        Key::G if !ctrl => commands.push(Command::Grid),
                        Key::N if ctrl && modifiers.shift => commands.push(Command::Show(Page::Preset)),
                        Key::N if !ctrl => commands.push(Command::Compare),
                        Key::L if !ctrl => commands.push(Command::Library),
                        Key::F if ctrl && !modifiers.ctrl | !system::MAC => commands.push(Command::Search),
                        Key::D if ctrl => commands.push(Command::NewVersion),
                        Key::Plus | Key::Equals if ctrl => commands.push(Command::Zoom { closer: true }),
                        Key::Minus if ctrl => commands.push(Command::Zoom { closer: false }),
                        Key::Num0 if ctrl => commands.push(Command::Fit),
                        Key::I if ctrl && !modifiers.shift => commands.push(Command::Mask(MaskAction::Invert)),
                        Key::J if ctrl && !modifiers.shift => {
                            commands.push(Command::Mask(MaskAction::Duplicate { inverted: false }));
                        }
                        Key::K if ctrl => commands.push(Command::Show(Page::Labels)),
                        Key::K if !ctrl => commands.push(Command::Keep),
                        Key::O if ctrl && modifiers.shift => commands.push(Command::OpenFolder),
                        Key::O if ctrl => commands.push(Command::OpenPhoto),
                        Key::V if ctrl && modifiers.shift => commands.push(Command::PasteSome),
                        Key::A if ctrl && modifiers.shift => commands.push(Command::SelectNone),
                        Key::A if ctrl => commands.push(Command::SelectAll),
                        Key::A if !modifiers.shift => commands.push(Command::Level(Ask::This)),
                        Key::A => commands.push(Command::Level(Ask::Upright)),
                        Key::R if ctrl && modifiers.shift => commands.push(Command::ResetAll),
                        Key::OpenBracket if ctrl => commands.push(Command::Turn { clockwise: false }),
                        Key::CloseBracket if ctrl => commands.push(Command::Turn { clockwise: true }),
                        Key::F11 => commands.push(Command::FullScreen),
                        // What these are on a Mac.
                        Key::F if system::MAC && ctrl && modifiers.ctrl => commands.push(Command::FullScreen),
                        Key::W if system::MAC && ctrl => commands.push(Command::Quit),
                        Key::F1 => commands.push(Command::Show(Page::Shortcuts)),
                        Key::Y if !ctrl => commands.push(Command::Split),
                        Key::E if ctrl => commands.push(Command::Show(Page::Export)),
                        Key::J if !ctrl => actions.push(Action::Clipping),
                        Key::Z if ctrl && modifiers.shift => actions.push(Action::Redo),
                        Key::Z if ctrl => actions.push(Action::Undo),
                        Key::Y => actions.push(Action::Redo),
                        Key::C if !ctrl => actions.push(Action::Crop),
                        Key::M if !ctrl => actions.push(Action::Masks),
                        Key::H if !ctrl => actions.push(Action::Heal),
                        Key::W if !ctrl => actions.push(Action::PickWhite),
                        Key::P if !ctrl => actions.push(Action::Browse(None)),
                        Key::Z => commands.push(mark(Change::Flag(Flag::Pick))),
                        Key::X if !ctrl => commands.push(mark(Change::Flag(Flag::Reject))),
                        Key::U if !ctrl => commands.push(mark(Change::Flag(Flag::None))),
                        Key::Tab if !ctrl && !modifiers.shift && !self.full_screen => commands.push(Command::Panels),
                        _ if !ctrl && let Some(stars) = stars => {
                            commands.push(mark(Change::Rating(stars as u8)));
                        }
                        Key::Enter => enter = true,
                        Key::Escape => escape = true,
                        _ => {}
                        }
                    }
                    _ => {}
                }
            }
        });
        // In a tool it deletes the mask or spot.
        let has_tool = self.crop_tool.is_some() || self.mask_tool.is_some() || self.heal_tool.is_some();
        if (self.grid || !has_tool) && system::delete_pressed(ctx) {
            commands.push(Command::Trash { rejected: false });
        }
        if self.full_screen || self.grid {
            // No tool can be seen.
            let hidden = [Action::Crop, Action::Masks, Action::Heal, Action::PickWhite, Action::Browse(None)];
            actions.retain(|a| !hidden.contains(a));
            commands.retain(|c| !matches!(c, Command::Level(_)));
        }
        if self.full_screen {
            commands.retain(|c| *c != Command::Grid);
            if std::mem::take(&mut escape) {
                commands.push(Command::FullScreen);
            }
        }
        if self.grid {
            // Not for the photo that is shown then.
            enter |= ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Space));
            // Of the photos that aren't shown, nothing else can be seen.
            commands.retain(|c| !matches!(c, Command::ResetAll | Command::Turn { .. } | Command::Split | Command::Compare));
            actions.retain(|a| *a != Action::Clipping);
            if let (Some((goal, extends)), Some(document)) = (goal, &self.document) {
                let path = match goal {
                    Key::ArrowDown | Key::ArrowUp => self.strip.row(&document.path, goal == Key::ArrowDown),
                    _ => self.strip.end(goal == Key::End),
                };
                if let Some(path) = path.filter(|path| **path != document.path).cloned() {
                    if extends {
                        self.extend_to(ctx, path);
                    } else {
                        self.turn_to(ctx, path);
                    }
                }
            }
            if enter || escape && self.selected.is_empty() {
                commands.push(Command::Grid);
            } else if escape {
                self.select_none();
            }
        } else if self.crop_tool.is_some() {
            let done = match (enter || actions.contains(&Action::Crop), escape) {
                (_, true) => Some(Done::Cancel),
                (true, _) => Some(Done::Keep),
                _ => None,
            };
            let other = [Action::Crop, Action::Masks, Action::Heal, Action::PickWhite];
            actions.retain(|a| !other.contains(a));
            // X turns the frame here. Nobody wants to reject a photo while cropping it.
            let count = commands.len();
            let reject = Change::Flag(Flag::Reject);
            commands.retain(|c| *c != Command::Mark(reject) && *c != Command::MarkAndGo(reject));
            let image = self.document.as_ref().and_then(|document| document.image.as_ref());
            if let (true, Some(tool), Some(document), Some(image)) = (commands.len() < count, &mut self.crop_tool, &self.document, image) {
                tool.turn_frame(&mut self.library.photo(&document.path).edits.crop, image.size());
            }
            if let Some(done) = done {
                self.finish_crop(done);
            }
        } else if let (Some(tool), Some(document)) = (&mut self.mask_tool, &self.document) {
            let masks = &mut self.library.photo(&document.path).edits.masks;
            mask_tool::keys(tool, ctx, masks);
            if enter || escape && !tool.cancel(masks) {
                self.mask_tool = None;
            }
        } else if let (Some(tool), Some(document)) = (&mut self.heal_tool, &self.document) {
            heal_tool::keys(tool, ctx, &mut self.library.photo(&document.path).edits.spots);
            if enter || escape && !tool.cancel() {
                self.heal_tool = None;
            }
        } else if escape && self.browser.is_open() {
            self.browser.close();
        } else if escape && self.pinned.is_some() && !self.picking_white && !self.picking_color {
            self.pinned = None;
        } else if escape && self.reopen.take().is_some() {
            // It was about to open.
        } else if escape {
            self.stop_picking();
            self.select_none();
        }
        for action in actions {
            self.perform(ctx, action);
        }
        for command in commands {
            self.command(ctx, command);
        }
    }

    fn finish_crop(&mut self, done: Done) {
        if let (Some(tool), Some(document)) = (self.crop_tool.take(), &mut self.document) {
            if let Done::Cancel = done {
                self.library.photo(&document.path).edits.crop = tool.before();
            }
            document.zoom = None;
        }
    }

    fn click(&mut self, ctx: &egui::Context, click: Click) {
        let Some(current) = self.document.as_ref().map(|d| d.path.clone()) else {
            return;
        };
        match click {
            Click::Open(path) if path == current && self.grid => self.select_none(),
            Click::Open(path) => {
                self.turn_to(ctx, path);
                if self.grid {
                    self.strip.stay(); // or a second click would hit another photo
                }
            }
            Click::Enlarge(path) => {
                if path != current {
                    self.turn_to(ctx, path);
                }
                self.show_grid(ctx, false);
            }
            Click::Toggle(path) => {
                self.anchor = None;
                if self.selected.is_empty() {
                    self.selected.insert(current.clone());
                }
                if !self.selected.remove(&path) {
                    self.selected.insert(path);
                } else if path == current && !self.selected.is_empty() {
                    // What happens to the selected ones should be seen, so one of them has to be open.
                    self.open_nearest(ctx, &path);
                }
            }
            Click::Extend(path) => {
                let from = self.anchor.as_ref().unwrap_or(&current);
                self.selected = self.strip.between(from, &path).cloned().collect();
            }
            Click::Do(path, command) => {
                if path != current {
                    let selected = std::mem::take(&mut self.selected);
                    self.turn_to(ctx, path.clone());
                    self.strip.stay();
                    self.selected = selected;
                }
                // It is about this photo, and the others only if it is one of the selected.
                if !self.selected.contains(&path) {
                    self.select_none();
                }
                self.command(ctx, command);
            }
            Click::Mark(path, change) => {
                if self.selected.contains(&path) {
                    self.mark(&self.targets(), change);
                } else {
                    self.mark(&[path], change);
                }
            }
        }
    }

    fn select_none(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    /// Go to a photo, and select everything from where that started up to it.
    fn extend_to(&mut self, ctx: &egui::Context, path: PathBuf) {
        let Some(open) = self.document.as_ref().map(|document| document.path.clone()) else { return };
        let from = self.anchor.take().unwrap_or(open);
        self.turn_to(ctx, path.clone());
        self.selected = self.strip.between(&from, &path).cloned().collect();
        if self.selected.len() < 2 {
            self.selected.clear(); // back where it started
        }
        self.anchor = Some(from);
    }

    /// Open the first of these, and select all of them that are in the same folder.
    fn open_dropped(&mut self, ctx: &egui::Context, paths: &[PathBuf]) {
        let Some(first) = paths.first() else { return };
        self.open(ctx, first.clone());
        let dropped: HashSet<&PathBuf> = paths.iter().collect();
        self.selected = self.strip.photos().iter().filter(|path| dropped.contains(path)).cloned().collect();
        if self.selected.len() < 2 {
            self.selected.clear();
        }
        if paths.len() > self.selected.len().max(1) {
            self.say("Opened only the photos of the first folder", false);
        }
    }

    /// Go to the selected photo that is the nearest to this one. They stay selected.
    fn open_nearest(&mut self, ctx: &egui::Context, path: &Path) {
        let shown: Vec<_> = self.strip.shown().collect();
        let here = shown.iter().position(|shown| *shown == path).unwrap_or(0);
        let selected = shown.iter().enumerate().filter(|(_, path)| self.selected.contains(**path));
        let Some(next) = selected.min_by_key(|(i, _)| i.abs_diff(here)).map(|(_, path)| (*path).clone()) else { return };
        let selected = std::mem::take(&mut self.selected);
        self.turn_to(ctx, next);
        self.selected = selected;
        self.strip.stay();
    }

    /// The histogram of the open photo with `edits`. Made again only when something changed.
    fn update_histogram(&mut self, edits: Edits) {
        let edits = Edits {
            crop: Crop::default(),
            sharpness: 0.0,
            sharpening: Default::default(),
            noise: 0.0,
            color_noise: 0.0,
            ai_denoise: 0.0,
            plain_sharpness: false,
            plain_color: false,
            fixed_basics: false,
            clarity: 0.0,
            texture: 0.0,
            grain: Grain::default(),
            vignette: Vignette::default(),
            style: Style { film: edits.style.film.colors(), ..edits.style },
            lens: Lens::default(),
            defringe: Default::default(),
            spots: Spots::default(),
            ..edits
        };
        let Some(document) = &self.document else {
            return;
        };
        self.histogram = match (self.histogram.take(), &document.proxy) {
            (Some(old), _) if old.0 == document.request && old.1 == edits => Some(old),
            (_, Some(proxy)) => {
                let bins = Box::new(proxy.histogram(&edits));
                Some((document.request, edits, bins))
            }
            _ => None,
        };
    }

    /// Where everything is, from the size of the window.
    fn areas(&self, full: Rect) -> Areas {
        if self.full_screen {
            return Areas { canvas: full, ..Areas::NOTHING };
        }
        let (bar, rest) = full.split_top_bottom_at_y(full.top() + menu::HEIGHT);
        let (height, width) = if self.panels { (filmstrip::HEIGHT, controls::WIDTH) } else { (0.0, 0.0) };
        let (rest, strip) = rest.split_top_bottom_at_y(rest.bottom() - height);
        let (rest, status) = rest.split_top_bottom_at_y(rest.bottom() - STATUS_HEIGHT);
        let (canvas, side) = rest.split_left_right_at_x(rest.right() - width);
        Areas { bar, canvas, side, status, strip }
    }

    /// For the menu of a thumbnail.
    fn about_photos(&self) -> menu::About {
        menu::About {
            selected: self.selected.len(),
            can_paste: self.copied.is_some(),
            exporting: self.export.is_some(),
        }
    }

    /// The bar along the top. Returns whether to show the photo without adjustments.
    fn menu(&mut self, ui: &mut egui::Ui, bar: Rect) -> bool {
        let document = self.document.as_ref();
        let ready = !self.grid && document.is_some_and(Document::is_ready);
        let path = document.map(|document| document.path.clone());
        let mark = path.as_ref().map(|path| self.library.summary(path).mark).unwrap_or_default();
        let photo = path.as_ref().map(|path| self.library.photo(path));
        let has_masks = photo.as_ref().is_some_and(|photo| !photo.edits.masks.is_empty());
        let state = menu::State {
            has_photo: photo.is_some(),
            is_version: path.as_ref().is_some_and(|path| versions::number(path).is_some()),
            ready,
            can_undo: photo.as_ref().is_some_and(|photo| photo.can_undo()),
            can_redo: photo.as_ref().is_some_and(|photo| photo.can_redo()),
            changed: ready && photo.is_some_and(|photo| photo.edits != Edits::default()),
            mark,
            tool: self.shown_tool(),
            targets: self.selected.len().max(1),
            can_paste: self.copied.is_some() && (ready || self.grid),
            has_mask: ready && self.mask_tool.is_some() && has_masks,
            can_paste_mask: self.copied_mask.is_some(),
            grid: self.grid,
            panels: self.panels,
            exporting: self.export.is_some(),
            importing: self.importing.is_some(),
            split: self.split.is_some(),
            comparing: self.pinned.is_some(),
            clipping: self.clipping,
            marks: match (&self.mask_tool, &self.heal_tool) {
                (Some(tool), _) => tool.shows_overlay(),
                (_, tool) => tool.as_ref().is_some_and(|tool| tool.shows_marks()),
            },
            matches_monitor: self
                .monitor
                .as_ref()
                .filter(|monitor| monitor.found.is_some())
                .map(|_| self.match_monitor),
            folders: &self.folders,
        };
        let (command, before) = menu::show(ui, bar, &state);
        if let Some(command) = command {
            let ctx = ui.ctx().clone();
            self.command(&ctx, command);
        }
        before
    }

    /// All photos of the folder.
    fn grid_screen(&mut self, ui: &mut egui::Ui, full: Rect) {
        let ctx = ui.ctx().clone();
        let (bar, rest) = full.split_top_bottom_at_y(full.top() + menu::HEIGHT);
        let (rest, status) = rest.split_top_bottom_at_y(rest.bottom() - STATUS_HEIGHT);
        ui.painter().rect_filled(status, 0.0, PANEL);
        self.menu(ui, bar);
        let mut rest = rest;
        if self.collection.has_sidebar() && self.panels {
            let (side, grid) = rest.split_left_right_at_x(rest.left() + sidebar::WIDTH);
            rest = grid;
            self.show_sidebar(ui, side);
        }
        self.show_first_steps(ui, rest);
        self.strip.about = self.about_photos();
        let path = self.document.as_ref().map(|document| document.path.clone()).unwrap_or_default();
        let inside = Rect::from_min_max(rest.min + vec2(12.0, 0.0), rest.max - vec2(2.0, 0.0));
        let inside = egui::UiBuilder::new().max_rect(inside);
        let shown = ui.scope_builder(inside, |ui| {
            self.strip.show_grid(ui, &path, &self.selected, &mut self.library)
        });
        self.status_bar(ui, status, &Crop::default(), String::new());
        self.show_notice(ui, rest);
        if let Some(click) = shown.inner {
            self.click(&ctx, click);
        }
        if let Some(since) = self.unloaded {
            match REST.checked_sub(since.elapsed()) {
                Some(left) => ctx.request_repaint_after(left),
                None => self.load(&ctx),
            }
        }
    }

    /// Everything around and including the open photo.
    fn photo_screen(&mut self, ui: &mut egui::Ui, full: Rect) {
        let ctx = ui.ctx().clone();
        let Areas { bar, canvas, side, status, strip } = self.areas(full);
        let shows_bars = !self.full_screen;
        let shows_panels = shows_bars && self.panels;
        let keys = self.takes_keys(&ctx);
        let mut before = keys && ctx.input(|i| i.key_down(Key::B) || i.key_down(Key::Backslash));
        if shows_bars {
            for area in [strip, status, side] {
                ui.painter().rect_filled(area, 0.0, PANEL);
            }
            before |= self.menu(ui, bar);
        }

        let Some(document) = &self.document else {
            return;
        };
        let path = document.path.clone();
        let ready = document.is_ready();
        let has_failed = matches!(document.state, State::Failed(_));
        let denoised = document.denoised;
        let size = document.image.as_ref().map(|image| image.size());
        let camera = document.image.as_ref().map_or(Name::EMPTY, |image| image.camera());
        let mut edits = self.library.photo(&path).edits.clone();
        if ready && self.checking == Some(true) {
            self.checking = Some(false);
            let unsure = edits.masks.iter().position(Mask::is_unsure);
            self.mask_tool = unsure.map(|mask| MaskTool::checking(&edits.masks, mask));
        }
        match self.reopen.take() {
            Some(Reopen::Crop) if ready => self.crop_tool = Some(CropTool::new(edits.crop)),
            Some(Reopen::Heal(tool)) if ready => self.heal_tool = Some(tool.for_next()),
            Some(Reopen::Masks(tool)) if ready => self.mask_tool = Some(tool.for_next(&edits.masks)),
            _ if has_failed => {} // it would wait forever
            pending => self.reopen = pending,
        }
        let masks_before = edits.masks.clone();
        if let Some(tool) = &mut self.mask_tool {
            tool.unsure = self.strip.unsure(&self.library);
            tool.can_paste = self.copied_mask.is_some();
        }
        if let (true, Some(size)) = (ready, size) {
            edits.crop = edits.crop.fitted(size); // in case the file next to it was wrong
        }
        // Shows the same things at the same places.
        let original = Edits { crop: edits.crop, lens: edits.lens, ..Default::default() };
        self.update_histogram(if before { original.clone() } else { edits.clone() });

        let profile = browser::describe(&edits.style, camera);
        let image = self.document.as_ref().and_then(|document| document.image.as_ref());
        let image_lens = image.map(|image| panel::LensInfo::new(&image.lenses, edits.lens.profile));
        let photo = self.library.photo(&path);
        let (can_undo, can_redo) = (photo.can_undo(), photo.can_redo());
        let snapshots = photo.snapshots().to_vec(); // cheap, like all edits
        let history = controls::is_open(&ctx, "History", false).then(|| photo.history());
        if ready {
            self.is_raw = matches!(self.document.as_ref().map(|document| &document.state), Some(State::Raw { .. }));
        }
        let color = self.document.as_ref().and_then(|document| document.proxy.as_ref()).map(Proxy::color);
        let balance = match color.filter(|_| ready).and_then(|color| White::of(&color, &edits)) {
            Some(white) => Balance::Light(white),
            None if !ready && self.is_raw => Balance::Loading,
            None => Balance::Relative,
        };
        let info = panel::Info {
            balance,
            is_raw: self.is_raw,
            histogram: self.histogram.as_ref().map(|(_, _, bins)| &**bins),
            ready,
            picking_white: self.picking_white,
            picking_color: self.picking_color,
            clipping: self.clipping,
            can_undo,
            can_redo,
            can_paste: self.copied.is_some(),
            targets: self.selected.len().max(1),
            ai: match (self.ai, denoised) {
                (Ai::Ready, Denoised::Unsuitable) => Ai::Unsuitable,
                (Ai::Ready, Denoised::NeedsModel(model)) => Ai::NoModel(model),
                (ai, _) => ai,
            },
            profile: &profile,
            lens: image_lens.as_ref(),
            snapshots: &snapshots,
            history: history.as_ref(),
        };
        let (mut action, mut event, mut wanted, mut done) = (None, None, None, None);
        let mut switched = false;
        let tool = self.shown_tool();
        let is_pending = self.reopen.is_some();
        let counts = [edits.spots.len(), edits.masks.len()];
        let image = self.document.as_ref().and_then(|document| document.image.as_ref());
        let healed = image.filter(|_| self.heal_tool.is_some()).map(|image| image.healed()).unwrap_or_default();
        if shows_panels {
            // The upper part and the lower one stay, and what is between them scrolls.
            let inner = side.shrink2(vec2(controls::PADDING, 0.0));
            let (upper, footer) = inner.split_top_bottom_at_y(inner.bottom() - FOOTER_HEIGHT);
            let head = egui::UiBuilder::new().max_rect(upper.with_min_y(upper.top() + 12.0));
            let head = ui.scope_builder(head, |ui| {
                action = panel::head(ui, &info);
                ui.add_space(6.0);
                ui.add_enabled_ui(ready, |ui| wanted = controls::tools(ui, tool, counts));
                if matches!(tool, Tool::Edit | Tool::Presets) && self.selected.len() > 1 && self.selected.contains(&path) {
                    ui.add_space(8.0);
                    let text = format!("Change all {} selected photos", self.selected.len());
                    let about = "What you change here changes in all of them. Crop, healing and masks stay with this photo";
                    switched = ui.checkbox(&mut self.together, text).on_hover_text(about).changed();
                }
            });
            let top = head.response.rect.bottom() + 8.0;
            for y in [top, footer.top()] {
                ui.painter().hline(side.x_range(), y, egui::Stroke::new(1.0, LINE));
            }
            let middle = Rect::from_x_y_ranges(side.x_range(), top + 1.0..=footer.top());
            let inside = egui::UiBuilder::new().max_rect(middle).id_salt(("tool", tool as u8));
            ui.scope_builder(inside, |ui| {
                let margin = controls::PADDING as i8;
                let margin = egui::Margin { left: margin, right: margin, top: 10, bottom: 10 };
                let photo = self.document.as_ref().and_then(|document| {
                    let image = document.image.as_ref()?;
                    Some(browser::Photo {
                        path: &path,
                        camera,
                        proxy: document.proxy.as_ref()?,
                        to_stored: image.to_texture(&edits),
                        size: edits.crop.output_size(image.size()),
                    })
                });
                if let (Tool::Presets, true, Some(photo)) = (tool, ready, &photo) {
                    // It scrolls by itself, below its search field.
                    let frame = egui::Frame::new().inner_margin(egui::Margin { top: 2, bottom: 0, ..margin });
                    event = frame.show(ui, |ui| self.browser.panel(ui, &mut edits, photo)).inner;
                    return;
                }
                let area = egui::ScrollArea::vertical().id_salt("panel").auto_shrink(false);
                area.content_margin(margin).show(ui, |ui| match (&mut self.crop_tool, size) {
                    _ if is_pending => {} // in a moment
                    (Some(tool), Some(size)) => tool.panel(ui, &mut edits.crop, size, self.selected.len()),
                    _ if let Some(tool) = &mut self.mask_tool => {
                        tool.panel(ui, &mut edits.masks, self.selecting);
                    }
                    _ if let Some(tool) = &mut self.heal_tool => {
                        tool.panel(ui, &mut edits.spots, &healed, self.healing);
                    }
                    _ => action = action.take().or(panel::show(ui, &mut edits, &info)),
                });
            });
            let place = egui::UiBuilder::new().max_rect(footer.shrink2(vec2(0.0, 10.0)));
            ui.scope_builder(place.layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                if is_pending {
                } else if tool == Tool::Edit {
                    action = action.take().or(panel::footer(ui, &edits, &info));
                } else {
                    done = tool_footer(ui, tool, &mut edits, self.crop_tool.as_mut(), &self.browser);
                }
            });
        }

        let Some(document) = &mut self.document else {
            return;
        };
        let mut zoom_text = String::new();
        let mut picked = None;
        let whole = canvas;
        let mut canvas = canvas;
        let mut compared = None;
        let has_tool = self.crop_tool.is_some() || self.mask_tool.is_some() || self.heal_tool.is_some();
        let pinned = self.pinned.as_mut().filter(|_| !has_tool);
        let comparing = pinned.is_some();
        if let Some(pinned) = pinned {
            let (left, right) = whole.split_left_right_at_x(whole.center().x);
            canvas = right.with_min_x(right.left() + 1.0);
            let left = left.with_max_x(left.right() - 1.0);
            let scale = document.image.as_ref().map(|image| pinned.scale(image));
            if let Some(scale) = scale {
                if pinned.led == document.request {
                    (pinned.zoom, pinned.center) = (document.zoom.map(|zoom| zoom / scale), document.center);
                } else {
                    // The next photo shows the same part as the one before.
                    (document.zoom, document.center) = (pinned.zoom.map(|zoom| zoom * scale), pinned.center);
                    document.carried = None;
                    pinned.led = document.request;
                }
            }
            let kept = self.library.photo(&pinned.path).edits.clone();
            let kept = Edits { crop: kept.crop.fitted(pinned.image.size()), ..kept };
            let [w, h] = kept.crop.output_size(pinned.image.size());
            let place = (&mut pinned.zoom, &mut pinned.center);
            let (view, ..) = navigate(ui, left, place, Asked::default(), vec2(w as f32, h as f32), MARGIN, false);
            if let Some(scale) = scale
                && ui.rect_contains_pointer(left)
            {
                (document.zoom, document.center) = (pinned.zoom.map(|zoom| zoom * scale), pinned.center);
            }
            let painter = ui.painter().with_clip_rect(left);
            self.gpu.paint(&painter, left, &pinned.image, view, kept, Overlay::Nothing);
            let mark = self.library.summary(&pinned.path).mark;
            let click = compare::label(ui, left, &pinned.name, mark, false);
            compared = click.map(|click| (pinned.path.clone(), click));
            if document.image.is_none() {
                compare::wait(ui, canvas);
            }
        }
        if let Some(image) = document.image.clone() {
            let shown = if before {
                original.clone()
            } else {
                // What the pointer is on in the list of profiles.
                let peek = match action {
                    Some(Action::PeekSnapshot(i)) => snapshots.get(i).map(|one| one.edits.clone()),
                    Some(Action::PeekWithout(section)) => {
                        let mut without = edits.clone();
                        section.reset(&mut without);
                        Some(without)
                    }
                    Some(Action::PeekStep(done)) => Some(self.library.photo(&path).after(done)),
                    _ => None,
                };
                let preview = peek.or_else(|| self.browser.preview());
                preview.filter(|_| !has_tool).unwrap_or_else(|| edits.clone())
            };
            if let Some(tool) = &mut self.crop_tool {
                let (view, frame) = tool.canvas(ui, canvas, &mut edits.crop, image.size());
                let whole = Edits {
                    crop: edits.crop.overview(image.size()),
                    ..shown
                };
                self.gpu.paint(ui.painter(), canvas, &image, view, whole, Overlay::Nothing);
                crop_tool::paint(&ui.painter().with_clip_rect(canvas), canvas, frame);
            } else {
                let [w, h] = edits.crop.output_size(image.size());
                let tool = self.mask_tool.as_mut().filter(|_| !before);
                let heal_tool = self.heal_tool.as_mut().filter(|_| !before);
                let covered = heal_tool.is_some()
                    || tool.as_ref().is_some_and(|tool| tool.takes_mouse(&edits.masks));
                let margin = if shows_bars { MARGIN } else { 0.0 };
                let asked = asked(&ctx, &mut self.hand, keys, covered);
                let place = (&mut document.zoom, &mut document.center);
                let was = (*place.0, *place.1);
                let (view, zoom, photo) = navigate(ui, canvas, place, asked, vec2(w as f32, h as f32), margin, covered);
                if let Some(hand) = &mut self.hand {
                    hand.moved |= photo.dragged();
                    if photo.hovered() || photo.dragged() {
                        ctx.set_cursor_icon(if photo.dragged() { CursorIcon::Grabbing } else { CursorIcon::Grab });
                    }
                }
                let hand = self.hand.is_some();
                if comparing && was != (document.zoom, document.center) {
                    ctx.request_repaint(); // the other photo has been drawn already
                }
                let split = self.split.as_mut().filter(|_| ready && !before && tool.is_none() && heal_tool.is_none());
                // The line between both halves can be dragged. It comes after the photo to be on top.
                let split = split.map(|split| {
                    let at = canvas.left() + canvas.width() * *split;
                    let line = Rect::from_x_y_ranges(at - 6.0..=at + 6.0, canvas.y_range());
                    let grip = ui.interact(line, ui.scope_id().with("split"), Sense::drag());
                    if let Some(pointer) = grip.interact_pointer_pos() {
                        *split = ((pointer.x - canvas.left()) / canvas.width()).clamp(0.05, 0.95);
                    }
                    if grip.hovered() || grip.dragged() {
                        ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    canvas.left() + canvas.width() * *split
                });
                let mask = tool.as_ref().and_then(|tool| tool.overlay(&edits.masks));
                let clipping = if self.clipping && !before { Overlay::Clipping } else { Overlay::Nothing };
                let overlay = match (mask, &action) {
                    (Some(mask), _) => Overlay::Mask(mask),
                    (None, Some(Action::PeekColor(i))) => Overlay::PointColor(*i),
                    _ => clipping,
                };
                if let Some(at) = split {
                    let known = document.twin.take().filter(|(_, of)| Arc::ptr_eq(of, &image));
                    let twin = known.unwrap_or_else(|| (Arc::new(self.gpu.twin(&image)), image.clone()));
                    let (left, right) = canvas.split_left_right_at_x(at);
                    let halves = [(left, &twin.0, original, Overlay::Nothing), (right, &image, shown, overlay)];
                    for (half, image, edits, overlay) in halves {
                        self.gpu.paint(&ui.painter().with_clip_rect(half), canvas, image, view, edits, overlay);
                    }
                    paint_split(ui.painter(), canvas, at);
                    document.twin = Some(twin);
                } else {
                    document.twin = None;
                    self.gpu.paint(&ui.painter().with_clip_rect(canvas), canvas, &image, view, shown, overlay);
                }
                if let Some(tool) = tool {
                    let size = image.size();
                    let to_photo = Projection::from_corners(|p| edits.crop.to_photo(size, p));
                    let lens = image.upright_lens(&edits);
                    let mut place = Placement { canvas, view, to_photo, lens, size, brightness: None, hand };
                    let pointer = ctx.pointer_hover_pos().map(|at| place.photo(at));
                    let on_photo = pointer.filter(|at| at.iter().all(|v| (0.0..=1.0).contains(v)));
                    let brightness = document.proxy.as_ref().zip(on_photo);
                    place.brightness = brightness.map(|(proxy, at)| proxy.brightness_at(at));
                    let masks_before = edits.masks.clone();
                    tool.canvas(ui, place, &mut edits.masks);
                    if edits.masks != masks_before {
                        ctx.request_repaint(); // this frame still shows the old ones
                    }
                }
                if let Some(tool) = heal_tool {
                    let size = image.size();
                    let to_photo = Projection::from_corners(|p| edits.crop.to_photo(size, p));
                    let lens = image.upright_lens(&edits);
                    let place = Placement { canvas, view, to_photo, lens, size, brightness: None, hand };
                    tool.canvas(ui, place, &mut edits.spots, &healed);
                }
                document.shown = zoom;
                zoom_text = format!("{:.0}%", zoom * 100.0);
                if self.picking_white || self.picking_color {
                    if photo.hovered() {
                        ctx.set_cursor_icon(CursorIcon::Crosshair);
                    }
                    // Not through a menu or anything else that is on top of the photo.
                    let at = photo.interact_pointer_pos().filter(|_| photo.clicked());
                    picked = at.map(|at| view.at(canvas, at));
                }
            }
            if let Some(at) = picked {
                let spot = image.to_texture(&edits).apply(at);
                let spot = image.lens(&edits).map_or(spot, |lens| lens.recorded(spot));
                let on_photo = at.iter().all(|v| (0.0..=1.0).contains(v));
                let proxy = document.proxy.as_ref().filter(|_| on_photo);
                let found = proxy.and_then(|proxy| proxy.white_balance_at(spot));
                if self.picking_color {
                    if let Some(proxy) = proxy {
                        let color = proxy.color_at(spot, &edits);
                        edits.point_colors.push(PointColor { color, ..Default::default() });
                        self.stop_picking();
                    }
                } else if let Some(found) = found {
                    set_white(&mut edits, proxy.map(Proxy::color), found);
                    self.stop_picking();
                } else if on_photo {
                    self.say(
                        "That spot is too dark or too bright. Try another one",
                        false,
                    );
                }
            }
        } else if let State::Failed(why) = &document.state {
            let text = format!("Can't open {}\n\n{why}", document.name);
            let size = vec2(canvas.width().min(560.0), 200.0);
            let area = Rect::from_center_size(canvas.center(), size);
            ui.put(area, egui::Label::new(text).wrap());
        }
        edits.masks.trust_changes(&masks_before);
        self.library.photo(&path).edits = edits.clone();
        if comparing {
            let name = self.document.as_ref().map(|document| document.name.clone()).unwrap_or_default();
            let click = compare::label(ui, canvas, &name, self.library.summary(&path).mark, true);
            compared = compared.or(click.map(|click| (path.clone(), click)));
        }
        let ask = self.crop_tool.as_mut().and_then(|tool| tool.ask.take());
        if let Some(ask) = ask {
            self.straighten(&ctx, ask);
        }
        self.update_denoised(&ctx, &edits);
        self.update_healing(&ctx, &edits);
        self.update_selecting(&ctx, &edits);

        let mut click = None;
        if shows_bars {
            self.status_bar(ui, status, &edits.crop, zoom_text);
        }
        if shows_panels {
            self.strip.about = self.about_photos();
            let inside = egui::UiBuilder::new().max_rect(strip.shrink2(vec2(10.0, 4.0)));
            let shown = ui.scope_builder(inside, |ui| {
                self.strip
                    .show(ui, &path, &self.selected, &mut self.library)
            });
            click = shown.inner;
        }
        self.show_notice(ui, whole);

        if let Some((path, click)) = compared {
            match click {
                compare::Click::Mark(change) => self.mark(&[path], change),
                compare::Click::Keep => self.keep(&ctx),
            }
        }
        if switched {
            self.keep_preferences();
        }
        if let Some(action) = action {
            self.perform(&ctx, action);
        }
        if let Some(follow) = self.mask_tool.as_mut().and_then(|tool| tool.follow.take()) {
            self.follow(&ctx, follow);
        }
        if let Some((mask, action)) = self.mask_tool.as_mut().and_then(|tool| tool.asked.take()) {
            self.change_mask(&ctx, Some(mask), action);
        }
        if let Some(done) = done {
            self.finish_crop(done);
            (self.mask_tool, self.heal_tool) = (None, None);
            self.stop_checking();
            self.browser.close();
        }
        if let Some(tool) = wanted {
            self.switch(&ctx, tool);
        }
        match event {
            Some(browser::Event::Import) => self.import(&ctx),
            Some(browser::Event::Applied(key)) => {
                let what = Some(format!("Preset: {}", shelf::title(key)));
                if let Some(preset) = self.browser.chosen(&edits) {
                    let result = self.with_others(self.others(), what, move |path, edits| preset.apply_to(path, edits));
                    self.report(result);
                }
            }
            Some(browser::Event::Save) => self.open_preset(None),
            Some(browser::Event::Change(key, task)) => self.open_preset(Some((key, task))),
            None => {}
        }
        // A slider that is still moving isn't a finished change.
        if !ctx.input(|i| i.pointer.any_down()) {
            match controls::is_open_for(&ctx) {
                Some(left) => ctx.request_repaint_after(left),
                None => self.commit(),
            }
        }
        if let Some(click) = click {
            self.click(&ctx, click);
        }
    }

    /// What is going on, or was a moment ago, on the lower end of the photo.
    fn show_notice(&mut self, ui: &egui::Ui, canvas: Rect) {
        let canvas = match &self.export {
            Some(export) => batch::show_progress(ui.ctx(), "export", canvas, export, self.closing),
            None => batch::show_summary(ui.ctx(), canvas, &mut self.exported),
        };
        let canvas = self.show_followed(ui.ctx(), canvas);
        self.notice.take_if(|n| n.since.elapsed() > NOTICE_TIME);
        let mut share = None;
        let (text, color) = if let Some(Leveling { done, total: total @ 2.., .. }) = self.leveling {
            share = Some(done as f32 / total as f32);
            (format!("Straightening {} of {total}", done + 1), BRIGHT)
        } else if let Some(done) = self.importing {
            share = Some(done);
            ("Reading the edits from Lightroom".to_owned(), BRIGHT)
        } else if let Some(notice) = &self.notice {
            ui.ctx().request_repaint_after(NOTICE_TIME.saturating_sub(notice.since.elapsed()));
            (notice.text.clone(), if notice.is_error { RED } else { BRIGHT })
        } else {
            return;
        };
        // Its own layer, so that it is above everything the tools draw. The mouse goes through it.
        let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("notice"));
        let painter = ui.ctx().layer_painter(layer);
        let room = (canvas.width() - 80.0).clamp(80.0, 560.0);
        let text = painter.layout(text, theme::font(13.5), color, room);
        let size = text.size() + vec2(32.0, 20.0);
        let middle = pos2(canvas.center().x, canvas.bottom() - 22.0 - size.y / 2.0);
        let area = Rect::from_center_size(middle, size);
        painter.rect(
            area,
            9.0,
            theme::RAISED,
            egui::Stroke::new(1.0, theme::EDGE),
            egui::StrokeKind::Inside,
        );
        painter.galley(area.min + vec2(16.0, 10.0), text, color);
        if let Some(share) = share {
            let line = Rect::from_min_max(area.left_bottom() + vec2(16.0, -5.0), area.right_bottom() + vec2(-16.0, -3.0));
            painter.rect_filled(line, 1.0, theme::CHOSEN);
            painter.rect_filled(line.with_max_x(line.left() + line.width() * share.min(1.0)), 1.0, ACCENT);
        }
    }

    /// Below the photo: what it is on the left; stars, filter and zoom on the right.
    fn status_bar(&mut self, ui: &mut egui::Ui, bar: Rect, crop: &Crop, zoom: String) {
        ui.painter().hline(bar.x_range(), bar.top() + 0.5, egui::Stroke::new(1.0, LINE));
        let inner = bar.shrink2(vec2(12.0, 5.0));
        let scale = inner.with_min_x(inner.right() - 60.0);
        let hint = "Switch between the whole photo and 100% (Space)";
        let ctx = ui.ctx().clone();
        if self.grid {
            let (sizes, usual) = (filmstrip::GRID_SIZES, filmstrip::USUAL_GRID_SIZE);
            controls::small_slider(ui, scale, &mut self.strip.grid_size, sizes, usual, "Size of the photos");
        } else {
            // While cropping, all of the photo is shown.
            let shown = if zoom.is_empty() { "Fit" } else { &zoom };
            let button = ui.add_enabled_ui(!zoom.is_empty(), |ui| ui.put(scale, egui::Button::new(shown))).inner;
            if button.on_hover_text(hint).clicked() {
                let is_fit = self.document.as_ref().is_some_and(|document| document.zoom.is_none());
                self.command(&ctx, if is_fit { Command::FullSize } else { Command::Fit });
            }
        }
        let grid = inner.with_max_x(scale.left() - 8.0);
        let grid = egui::UiBuilder::new().max_rect(grid.with_min_x(grid.right() - 26.0));
        let hint = if self.grid { "Back to one photo (G)" } else { "All photos (G)" };
        let grid = ui.scope_builder(grid, |ui| controls::icon_button(ui, Icon::Grid, self.grid, hint)).inner;
        if grid.clicked() {
            self.command(&ctx, Command::Grid);
        }
        let filter = inner.with_max_x(grid.rect.left() - 6.0);
        let filter = filter.with_min_x(filter.right() - self.strip.filter_width(ui));
        let before = self.strip.usual_filter();
        self.strip.filter_button(ui, filter);
        if self.strip.usual_filter() != before {
            self.keep_preferences();
        }
        let order = inner.with_max_x(filter.left() - 6.0);
        let order = order.with_min_x(order.right() - 26.0);
        let place = egui::UiBuilder::new().max_rect(order);
        if let Some(chosen) = ui.scope_builder(place, |ui| sorting::order_button(ui, self.order())).inner {
            self.sort(chosen);
        }
        let marks = inner.with_max_x(order.left() - 10.0);
        let marks = marks.with_min_x(marks.right() - filmstrip::MARK_WIDTH);
        if let Some(path) = self.document.as_ref().map(|d| d.path.clone()) {
            let mark = self.library.summary(&path).mark;
            if let Some(change) = filmstrip::show_mark(ui, marks, mark) {
                self.mark(&self.targets(), change);
            }
        }
        let Some(document) = &self.document else { return };
        let painter = ui.painter().with_clip_rect(bar.with_max_x(marks.left() - 10.0));
        let left = pos2(inner.left(), bar.center().y);
        let name = painter.text(left, Align2::LEFT_CENTER, &document.name, theme::strong(13.0), theme::TEXT);
        let left = pos2(name.right() + 14.0, bar.center().y);
        let mut text = document.status(crop);
        if self.grid {
            text = match self.strip.count(&document.path) {
                (Some(place), count) => format!("{place} of {count}"),
                (None, _) => "Hidden by the filter".to_owned(),
            };
        }
        if self.selected.len() > 1 {
            text = format!("{} photos selected", self.selected.len());
        }
        painter.text(left, Align2::LEFT_CENTER, text, theme::font(13.0), MUTED);
    }
}

/// The buttons below every tool. Returns how the user is done with it.
fn tool_footer(
    ui: &mut egui::Ui,
    tool: Tool,
    edits: &mut Edits,
    crop_tool: Option<&mut CropTool>,
    browser: &Browser,
) -> Option<Done> {
    let mut answer = None;
    let gap = ui.spacing().item_spacing.x;
    let width = (ui.available_width() - 2.0 * gap) / 3.0;
    let button = |ui: &mut egui::Ui, enabled, text: &str, hint: &str| {
        let button = egui::Button::new(text).min_size(vec2(width, 28.0));
        ui.add_enabled(enabled, button).on_hover_text(hint).on_disabled_hover_text(hint).clicked()
    };
    match (tool, crop_tool) {
        (Tool::Crop, Some(crop)) => {
            if button(ui, edits.crop != Crop::default(), "Reset", "Back to the whole photo") {
                crop.reset(&mut edits.crop);
            }
            if button(ui, true, "Cancel", "Leave the photo as it was (Esc)") {
                answer = Some(Done::Cancel);
            }
        }
        (Tool::Heal, _) => {
            if button(ui, !edits.spots.is_empty(), "Delete all", "Delete all spots of this photo") {
                edits.spots = Spots::default();
            }
        }
        (Tool::Masks, _) => {
            if button(ui, !edits.masks.is_empty(), "Delete all", "Delete all masks of this photo") {
                edits.masks = Masks::default();
            }
        }
        _ => {
            let before = browser.before(edits);
            let hint = "Go back to how the photo was before opening this list";
            if button(ui, before.is_some(), "Cancel", hint)
                && let Some(before) = before
            {
                *edits = before;
                answer = Some(Done::Keep);
            }
        }
    }
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let done = controls::primary("Done").min_size(vec2(width, 28.0));
        if ui.add(done).on_hover_text("Keep the changes and go back to all settings (Enter)").clicked() {
            answer = Some(Done::Keep);
        }
    });
    answer
}

/// Where the parts of the window are.
struct Areas {
    bar: Rect,
    canvas: Rect,
    side: Rect,
    status: Rect,
    strip: Rect,
}

impl Areas {
    const NOTHING: Self =
        Self { bar: Rect::ZERO, canvas: Rect::ZERO, side: Rect::ZERO, status: Rect::ZERO, strip: Rect::ZERO };
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.update_monitor(&ctx);
        self.update_place(&ctx);
        self.sections = controls::sections(&ctx);
        if self.export.is_some() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.closing = true;
        } else if ctx.input(|i| i.viewport().close_requested()) {
            self.close(&ctx);
        }
        if self.library.is_working() {
            let result = self.library.work(SLICE);
            self.report(result);
            ctx.request_repaint();
        }
        if self.library.has_unsaved() {
            // Not in the middle of a change.
            if !ctx.input(|i| i.pointer.any_down()) {
                let result = self.library.save_again(SAVE_PAUSE);
                self.report(result);
            }
            ctx.request_repaint_after(SAVE_PAUSE);
        } else {
            self.warned = false;
        }
        let dropped: Vec<_> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.open_dropped(&ctx, &dropped);
        } else if let Some(path) = system::opened() {
            self.open(&ctx, path);
        }
        if system::wants_to_quit() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(true))) {
            self.list_again(&ctx);
        }
        self.update_library(&ctx);
        self.sort_folder(&ctx);
        self.strip.update(&mut self.library, &mut self.selected);
        self.keys(&ctx);
        self.update_library(&ctx);
        self.strip.update(&mut self.library, &mut self.selected);

        let full = ctx.content_rect();
        ui.painter().rect_filled(full, 0.0, CANVAS);
        if self.grid && (self.document.is_some() || self.collection.is_shown()) {
            self.grid_screen(ui, full);
        } else if self.document.is_some() {
            self.photo_screen(ui, full);
        } else {
            let (bar, rest) = full.split_top_bottom_at_y(full.top() + menu::HEIGHT);
            if let Some(command) = pages::welcome(ui, rest, &self.folders) {
                self.command(&ctx, command);
            }
            self.menu(ui, bar);
            self.show_notice(ui, rest);
        }
        self.show_page(&ctx);
        if !ctx.input(|i| i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("drop")));
            painter.rect_filled(full, 0.0, Color32::from_black_alpha(170));
            let line = egui::Stroke::new(2.0, ACCENT);
            painter.rect_stroke(full.shrink(16.0), 12.0, line, egui::StrokeKind::Inside);
            painter.text(full.center(), Align2::CENTER_CENTER, "Drop to open", theme::strong(24.0), BRIGHT);
        }
        self.save_screenshot(&ctx);
        if self.library.has_new_card() {
            self.say(CARD_NOTICE, true);
            ctx.request_repaint();
        }
        system::set_busy(self.export.is_some() || self.trashing.is_running() || self.library.has_unsaved()); // something may have started
    }

    fn on_exit(&mut self) {
        self.finish_trash();
        self.finish_renaming();
        self.commit();
        self.library.finish();
        self.keep_preferences();
        let _ = self.library.save_again(Duration::ZERO); // has been reported by now
        self.save_index();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lensfun;
    use crate::mask::Shape;
    use eframe::egui_wgpu;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput};

    mod interface;

    /// All windows of a program show the same own presets, so only one test at a time can have some.
    static OWN_PRESETS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const WINDOW: Vec2 = vec2(1000.0, 800.0);
    const IMAGE: Vec2 = vec2(6000.0, 4000.0);

    struct Harness {
        ctx: egui::Context,
        document: Document,
        time: f64,
    }

    impl Harness {
        fn new() -> Self {
            let document = Document {
                request: 0,
                path: PathBuf::new(),
                name: String::new(),
                image: None,
                proxy: None,
                denoised: Denoised::Unsuitable,
            twin: None,
                state: State::Loading,
                zoom: None,
                shown: 1.0,
                carried: None,
                center: Vec2::splat(0.5),
            };
            let mut harness = Self {
                ctx: egui::Context::default(),
                document,
                time: 0.0,
            };
            harness.frame(vec![]);
            harness
        }

        fn frame(&mut self, events: Vec<Event>) -> (View, f32) {
            self.time += 1.0 / 60.0;
            let rect = Rect::from_min_size(Pos2::ZERO, WINDOW);
            let input = RawInput {
                screen_rect: Some(rect),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut result = None;
            let document = &mut self.document;
            let _ = self.ctx.run_ui(input, |ui| {
                let asked = asked(ui.ctx(), &mut None, true, false);
                result = Some(navigate(ui, rect, (&mut document.zoom, &mut document.center), asked, IMAGE, 0.0, false));
            });
            let (view, zoom, _) = result.unwrap();
            (view, zoom)
        }

        fn key(&mut self, key: Key) -> (View, f32) {
            let event = |pressed| Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![event(true), event(false)])
        }
    }

    /// The image point shown at a window position.
    fn under(view: View, at: Pos2) -> Vec2 {
        vec2(
            view.min[0] + view.size[0] * at.x / WINDOW.x,
            view.min[1] + view.size[1] * at.y / WINDOW.y,
        )
    }

    #[test]
    fn starts_with_the_whole_image_visible() {
        let (view, zoom) = Harness::new().frame(vec![]);
        assert!((zoom - 1000.0 / 6000.0).abs() < 1e-5);
        assert!(view.min.iter().all(|&v| v <= 1e-5) && view.size.iter().all(|&v| v >= 0.999));
    }

    #[test]
    fn scrolling_zooms_around_the_pointer() {
        let mut h = Harness::new();
        h.key(Key::Space);
        let pointer = pos2(300.0, 250.0);
        h.frame(vec![Event::PointerMoved(pointer)]);
        let (before, zoom_before) = h.frame(vec![]);
        h.frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 120.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
        let (after, zoom_after) = (0..30).map(|_| h.frame(vec![])).last().unwrap();
        assert!(
            zoom_after > zoom_before * 1.2,
            "{zoom_before} -> {zoom_after}"
        );
        assert!((under(before, pointer) - under(after, pointer)).length() < 1e-3);
    }

    #[test]
    fn two_fingers_on_a_trackpad_move_the_photo_and_pinching_zooms() {
        let mut h = Harness::new();
        h.key(Key::Space);
        let pointer = pos2(300.0, 250.0);
        h.frame(vec![Event::PointerMoved(pointer)]);
        let (before, zoom_before) = h.frame(vec![]);
        let swipe = |delta, source| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            source,
            modifiers: Modifiers::NONE,
        };
        use egui::MouseWheelSource::{Momentum, Trackpad};
        h.frame(vec![swipe(vec2(-30.0, 20.0), Trackpad), swipe(vec2(-10.0, 0.0), Momentum)]);
        let (after, zoom_after) = (0..30).map(|_| h.frame(vec![])).last().unwrap();
        assert_eq!(zoom_before, zoom_after);
        assert!((under(before, pointer) - under(after, pointer + vec2(-40.0, 20.0))).length() < 1e-3);

        h.frame(vec![Event::Zoom(1.5)]);
        let (pinched, zoom) = h.frame(vec![]);
        assert!((zoom / zoom_after - 1.5).abs() < 1e-3);
        assert!((under(after, pointer) - under(pinched, pointer)).length() < 1e-3);
    }

    #[test]
    fn dragging_moves_the_image_with_the_pointer_and_stops_at_the_edge() {
        let mut h = Harness::new();
        h.key(Key::Space);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let (from, to) = (pos2(500.0, 400.0), pos2(600.0, 430.0));
        h.frame(vec![Event::PointerMoved(from)]);
        let (before, _) = h.frame(vec![button(from, true)]);
        h.frame(vec![Event::PointerMoved(to)]);
        let (after, _) = h.frame(vec![]);
        assert!((under(before, from) - under(after, to)).length() < 1e-3);

        h.frame(vec![Event::PointerMoved(pos2(90_000.0, 90_000.0))]);
        let (edge, _) = h.frame(vec![]);
        assert!(edge.min[0].abs() < 1e-5 && edge.min[1].abs() < 1e-5);
    }

    #[test]
    fn keys_switch_between_fit_and_full_size() {
        let mut h = Harness::new();
        assert_eq!(h.key(Key::Space).1, 1.0);
        assert!(h.key(Key::Space).1 < 0.2);
        assert_eq!(h.key(Key::Space).1, 1.0);
        assert!(h.key(Key::F).1 < 0.2);
    }

    /// The whole window without a screen.
    struct Window {
        app: App,
        ctx: egui::Context,
        size: Vec2,
        time: f64,
        folder: PathBuf,
        /// For [`Window::picture`]. Has to hear about every frame.
        renderer: egui_wgpu::Renderer,
        output: egui::FullOutput,
    }

    impl Window {
        const SIZE: Vec2 = vec2(1400.0, 900.0);

        /// With a folder of `count` small pictures. If that is 0, put some there and open it.
        /// `None` without a graphics card.
        fn new(name: &str, count: usize) -> Option<Self> {
            let folder = format!("latent-app-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            for i in 0..count {
                image::RgbImage::new(30, 20).save(folder.join(format!("{i}.png"))).unwrap();
            }
            let ctx = egui::Context::default();
            let gpu = Gpu::headless().ok()?;
            let format = eframe::wgpu::TextureFormat::Rgba8Unorm;
            let renderer = egui_wgpu::Renderer::new(&gpu.device, format, Default::default());
            let app = App::with(&ctx, gpu, rfd::FileDialog::new());
            let output = Default::default();
            let mut window = Self { app, ctx, size: Self::SIZE, time: 0.0, folder, renderer, output };
            if count > 0 {
                window.open_folder();
            }
            Some(window)
        }

        /// Until the mask screen has its answer.
        fn wait_for_selection(&mut self) {
            self.frame(vec![]);
            while self.app.selecting.working {
                self.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
            self.frame(vec![]);
        }

        fn open_folder(&mut self) {
            let window = self;
            window.app.open(&window.ctx.clone(), window.folder.clone());
            while matches!(window.app.document.as_ref().unwrap().state, State::Loading) {
                window.frame(vec![]);
                thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let app = &mut self.app;
            self.output = self.ctx.run_ui(input, |ui| {
                eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest());
            });
            let Gpu { device, queue, .. } = &self.app.gpu;
            for (id, deltas) in &self.output.textures_delta.set {
                for delta in deltas {
                    self.renderer.update_texture(device, queue, *id, delta);
                }
            }
        }

        /// What the last frame looked like.
        fn picture(&mut self) -> image::RgbaImage {
            use eframe::wgpu;
            let gpu = self.app.gpu.clone();
            let [width, height] = [self.size.x as u32, self.size.y as u32];
            let screen = egui_wgpu::ScreenDescriptor {
                size_in_pixels: [width, height],
                pixels_per_point: 1.0,
            };
            let shapes = self.ctx.tessellate(self.output.shapes.clone(), 1.0);
            let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
            let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(row * height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let renderer = &mut self.renderer;
            renderer.update_buffers(&gpu.device, &gpu.queue, &mut encoder, &shapes, &screen);
            {
                let view = target.create_view(&Default::default());
                let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                renderer.render(&mut pass.forget_lifetime(), &shapes, &screen);
            }
            let layout = wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            };
            encoder.copy_texture_to_buffer(
                target.as_image_copy(),
                wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
                size,
            );
            gpu.queue.submit([encoder.finish()]);
            let bytes = gpu.read(&buffer).unwrap();
            let rows = bytes.chunks(row as usize).flat_map(|r| &r[..width as usize * 4]);
            image::RgbaImage::from_raw(width, height, rows.copied().collect()).unwrap()
        }

        fn key(&mut self, key: Key) {
            self.key_with(key, Modifiers::NONE);
        }

        fn key_with(&mut self, key: Key, modifiers: Modifiers) {
            self.frame(vec![Event::ModifiersChanged(modifiers)]);
            for pressed in [true, false] {
                self.frame(vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                }]);
            }
            self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        }

        /// The settings of the open photo.
        fn edits(&mut self) -> Edits {
            let path = self.app.document.as_ref().unwrap().path.clone();
            self.app.library.photo(&path).edits.clone()
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![Event::PointerMoved(from)]);
            self.button(from, true);
            for i in 1..=20 {
                self.frame(vec![Event::PointerMoved(from.lerp(to, i as f32 / 20.0))]);
            }
            self.button(to, false);
        }

        fn click(&mut self, at: Pos2) {
            self.drag(at, at);
        }

        fn right_click(&mut self, pos: Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let (button, modifiers) = (PointerButton::Secondary, Modifiers::NONE);
                self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
            }
        }

        fn shift_click(&mut self, pos: Pos2) {
            let modifiers = Modifiers::SHIFT;
            self.frame(vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let button = PointerButton::Primary;
                self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
            }
            self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        }

        /// The middle of the first text that is exactly this.
        fn find(&self, text: &str) -> Pos2 {
            self.try_find(text).unwrap_or_else(|| panic!("there is no {text}"))
        }

        /// The last text that is exactly this, for dialogs.
        fn find_on_top(&self, text: &str) -> Pos2 {
            let shapes = self.output.shapes.iter().rev();
            let place = shapes.filter_map(|shape| match &shape.shape {
                egui::Shape::Text(shown) if shown.galley.text() == text => Some(shown.visual_bounding_rect().center()),
                _ => None,
            });
            place.into_iter().next().unwrap_or_else(|| panic!("there is no {text}"))
        }

        fn try_find(&self, text: &str) -> Option<Pos2> {
            fn find(shape: &egui::Shape, text: &str) -> Option<Pos2> {
                match shape {
                    egui::Shape::Vec(all) => all.iter().find_map(|shape| find(shape, text)),
                    egui::Shape::Text(shown) if shown.galley.text() == text => {
                        Some(shown.visual_bounding_rect().center())
                    }
                    _ => None,
                }
            }
            let shown = |shape: &&egui::epaint::ClippedShape| {
                find(&shape.shape, text).is_some_and(|at| shape.clip_rect.contains(at))
            };
            find(&self.output.shapes.iter().find(shown)?.shape, text)
        }

        /// Until the photo can be changed.
        fn wait_until_ready(&mut self) {
            let start = Instant::now();
            while !self.app.document.as_ref().unwrap().is_ready() {
                assert!(start.elapsed().as_secs() < 20);
                self.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
        }

        fn settle(&mut self) {
            (0..30).for_each(|_| self.frame(vec![]));
        }

        /// The same as `find`, but scrolls down the side panel until it is there.
        fn reveal(&mut self, text: &str) -> Pos2 {
            self.settle();
            for _ in 0..40 {
                if let Some(at) = self.try_find(text) {
                    return at;
                }
                let panel = pos2(self.size.x - 6.0, self.areas().side.bottom() - 80.0);
                self.frame(vec![
                    Event::PointerMoved(panel),
                    Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, -80.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Modifiers::NONE,
                    },
                ]);
                self.settle();
            }
            self.find(text)
        }

        fn areas(&self) -> Areas {
            self.app.areas(Rect::from_min_size(Pos2::ZERO, self.size))
        }

        /// The part of the window that shows the photo.
        fn canvas(&self) -> Rect {
            self.areas().canvas
        }

        /// The number of the open photo.
        fn open(&self) -> usize {
            let path = &self.app.document.as_ref().unwrap().path;
            path.file_stem().unwrap().to_str().unwrap().parse().unwrap()
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn edits_from_lightroom_are_taken_over_once() {
        let Some(mut window) = Window::new("import", 3) else { return };
        let settings = |exposure: &str| {
            format!(
                "<rdf:RDF><rdf:Description xmp:Rating='4' crs:HasSettings='True' \
                 crs:Exposure2012='{exposure}'/></rdf:RDF>"
            )
        };
        let photo = |i: usize| window.folder.join(format!("{i}.png"));
        let (open, other, own) = (photo(0), photo(1), photo(2));
        for path in [&open, &other, &own] {
            std::fs::write(path.with_extension("xmp"), settings("+1.50")).unwrap();
        }
        window.app.library.photo(&own).edits.contrast = 7.0;
        window.app.library.photo(&own).commit(&own).unwrap();
        window.app.import_edits(&window.ctx.clone());
        while window.app.importing.is_some() {
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(1));
        }
        let library = &mut window.app.library;
        assert_eq!([&open, &other].map(|path| library.photo(path).edits.exposure), [1.5; 2]);
        assert_eq!(library.summary(&own).mark.rating, 4);
        assert_eq!((library.photo(&own).edits.exposure, library.photo(&own).edits.contrast), (0.0, 7.0));
        library.photo(&open).undo(&open).unwrap();
        assert_eq!(library.photo(&open).edits, Edits::default());

        // What is missing here was deleted on purpose, and stays away.
        let mut edits = library.photo(&other).edits.clone();
        edits.masks = Masks::new(vec![crate::mask::Mask::default()]);
        let import = Import { edits: Some(edits.clone()), ..Default::default() };
        let all = [(other.clone(), import.clone()), (own.clone(), import)];
        let adopted = library.adopt(&all);
        assert_eq!((adopted.adopted, adopted.kept), (0, 2));
        assert_ne!(library.photo(&other).edits, edits);
    }

    #[test]
    fn photos_that_cannot_be_looked_up_in_lightroom_are_named() {
        let Some(mut window) = Window::new("import-failed", 2) else { return };
        let settings = "<rdf:RDF><rdf:Description crs:HasSettings='True' crs:Exposure2012='+1.50'/></rdf:RDF>";
        for i in 0..2 {
            std::fs::write(window.folder.join(format!("{i}.xmp")), settings).unwrap();
        }
        std::fs::write(window.folder.join("1.png"), "not a picture").unwrap();
        window.app.import_edits(&window.ctx.clone());
        while window.app.importing.is_some() {
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(1));
        }
        let notice = window.app.notice.as_ref().unwrap();
        assert!(notice.is_error && notice.text.starts_with("1 failed. 1.png: "), "{}", notice.text);
        assert!(notice.text.ends_with("Took over the edits of 1 photo"), "{}", notice.text);
        assert_eq!(window.edits().exposure, 1.5);
    }

    #[test]
    fn snapshots_are_saved_shown_and_used_with_the_mouse() {
        let Some(mut window) = Window::new("snapshots", 0) else { return };
        let gray = image::Rgb([100; 3]);
        image::RgbImage::from_pixel(900, 600, gray).save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        let settle = |window: &mut Window| (0..30).for_each(|_| window.frame(vec![]));
        let at = window.reveal("Snapshots");
        window.click(at);
        settle(&mut window);
        let path = window.app.document.as_ref().unwrap().path.clone();
        window.app.library.photo(&path).edits.exposure = 1.0;
        settle(&mut window);
        window.click(window.find("Save"));
        settle(&mut window);
        window.app.library.photo(&path).edits.exposure = -2.0;
        settle(&mut window);
        let shown = |window: &mut Window| window.picture().get_pixel(500, 300).0[0];
        window.frame(vec![Event::PointerMoved(pos2(500.0, 300.0))]);
        settle(&mut window);
        let dark = shown(&mut window);
        // Only the pointer on it shows it, and changes nothing.
        let name = window.find("Snapshot 1");
        window.frame(vec![Event::PointerMoved(name)]);
        settle(&mut window);
        assert!(shown(&mut window) > dark + 50);
        assert_eq!(window.edits().exposure, -2.0);
        window.click(name);
        settle(&mut window);
        assert_eq!(window.edits().exposure, 1.0);
        window.app.perform(&window.ctx.clone(), Action::Undo);
        assert_eq!(window.edits().exposure, -2.0);
        // Removing it asks first.
        window.click(window.find("×"));
        settle(&mut window);
        assert_eq!(window.app.library.photo(&path).snapshots().len(), 1);
        window.click(window.find("Remove?"));
        settle(&mut window);
        assert!(window.app.library.photo(&path).snapshots().is_empty());
        // A name of its own. The letters aren't shortcuts.
        window.click(window.find("Snapshot 1"));
        window.frame(vec![Event::Text("mch".into())]);
        window.key(Key::Enter);
        settle(&mut window);
        assert_eq!(window.app.library.photo(&path).snapshots()[0].name, "mch");
        assert!(window.app.mask_tool.is_none() && window.app.crop_tool.is_none());
    }

    #[test]
    fn a_color_is_picked_in_the_photo_and_changed() {
        let Some(mut window) = Window::new("point-color", 0) else {
            return;
        };
        let picture = image::RgbImage::from_fn(900, 600, |x, _| {
            image::Rgb(if x < 450 { [60, 90, 200] } else { [200, 80, 60] })
        });
        picture.save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        let settle = |window: &mut Window| (0..30).for_each(|_| window.frame(vec![]));
        let shown = |window: &mut Window, x: u32| {
            let [r, g, b, _] = window.picture().get_pixel(x, 300).0;
            [r, g, b]
        };
        let [blue, red] = [300.0, 800.0];
        window.app.perform(&window.ctx.clone(), Action::PickColor);
        window.click(pos2(blue, 300.0));
        settle(&mut window);
        assert!(!window.app.picking_color);
        let point = window.edits().point_colors[0];
        let expected = [60.0, 90.0, 200.0].map(|v: f32| v / 255.0);
        assert!(point.color.iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.01), "{point:?}");

        let path = window.app.document.as_ref().unwrap().path.clone();
        let before = shown(&mut window, red as u32);
        window.app.library.photo(&path).edits.point_colors[0].saturation = -100.0;
        settle(&mut window);
        let [r, _, b] = shown(&mut window, blue as u32);
        assert!(r.abs_diff(b) < 6, "{r} {b}");
        assert_eq!(shown(&mut window, red as u32), before);

        // The pointer on the range shows what is changed, by taking the color from the rest.
        let at = window.reveal("Point color");
        window.click(at);
        settle(&mut window);
        window.frame(vec![Event::PointerMoved(window.find("Range"))]);
        settle(&mut window);
        let [r, _, b] = shown(&mut window, red as u32);
        assert!(r.abs_diff(b) < 6, "{r} {b}");
        window.click(window.find("Remove"));
        settle(&mut window);
        assert!(window.edits().point_colors.is_empty());
    }

    #[test]
    fn photos_are_shown_in_the_colors_of_the_monitor_but_not_exported() {
        use crate::display::{Display, tests::{P3, gamma, profile}};
        let Some(mut window) = Window::new("monitor", 0) else { return };
        let colors = [[230u8, 20, 30], [30, 200, 60], [120, 120, 120], [250, 240, 40], [10, 15, 90]];
        let picture = image::RgbImage::from_fn(900, 600, |x, _| image::Rgb(colors[x as usize / 180]));
        picture.save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        let left = (window.canvas().center().x - 450.0) as u32;
        let shown = |window: &mut Window| {
            (0..2).for_each(|_| window.frame(vec![]));
            let picture = window.picture();
            colors.iter().zip(0..).map(|(_, i)| {
                let [r, g, b, _] = picture.get_pixel(left + i * 180 + 90, 300).0;
                [r, g, b]
            }).collect::<Vec<_>>()
        };
        let near = |a: &[[u8; 3]], b: &[[u8; 3]]| a.iter().flatten().zip(b.iter().flatten()).all(|(a, b)| a.abs_diff(*b) <= 2);
        let ordinary = shown(&mut window);
        assert!(near(&ordinary, &colors), "{ordinary:?}");
        let display = Arc::new(Display::from_icc(&profile(P3, &gamma(2.2))).unwrap());
        window.app.gpu.set_display(Some(display.clone()));
        window.app.strip.set_display(Some(display.clone()));
        let expected: Vec<_> = colors
            .iter()
            .map(|color| display.show(color.map(|v| v as f32 / 255.0)).map(|v| (v * 255.0).round() as u8))
            .collect();
        assert!(!near(&expected, &colors));
        let matched = shown(&mut window);
        // The grid with more colors is a little less exact where one of the three is nearly nothing.
        let is_near = matched.iter().flatten().zip(expected.iter().flatten()).all(|(a, b)| a.abs_diff(*b) <= 4);
        assert!(is_near, "{matched:?} {expected:?}");
        let to = window.folder.join("out.png");
        let options = Options { format: export::Format::Png, ..Default::default() };
        let photo = window.folder.join("0.png");
        export::export(&window.app.gpu, &mut None, &photo, &Edits::default(), &to, &options).unwrap();
        let exported = image::open(&to).unwrap().into_rgb8();
        assert!(near(&[exported.get_pixel(90, 300).0], &colors[..1]));
        window.app.gpu.set_display(None);
        assert!(near(&shown(&mut window), &colors));
    }

    #[test]
    fn closing_warns_once_about_edits_that_are_not_saved() {
        let Some(mut window) = Window::new("closing", 1) else { return };
        let path = window.app.document.as_ref().unwrap().path.clone();
        let file = library::sidecar(&path);
        std::fs::create_dir(&file).unwrap(); // in the place of the file
        window.app.library.photo(&path).edits.exposure = 1.0;
        window.frame(vec![]);
        assert!(window.app.notice.as_ref().is_some_and(|notice| notice.is_error));
        // Whether the window stays open.
        let close = |window: &mut Window| {
            window.app.close(&window.ctx.clone());
            let _ = window.app.notice.take();
            let commands = window.ctx.viewport(|viewport| viewport.commands.clone());
            commands.contains(&egui::ViewportCommand::CancelClose)
        };
        assert!(close(&mut window));
        window.frame(vec![]);
        assert!(!close(&mut window), "the user knows");
        std::fs::remove_dir(&file).unwrap();
        assert!(!close(&mut window));
        window.frame(vec![]);
        assert!(!window.app.warned);
        assert_eq!(library::saved_edits(&path).unwrap().exposure, 1.0);
    }

    /// Goes through the folder LATENT_SESSION for half a minute, as fast as a held arrow key and
    /// then at rest. Only reads it. For looking at the memory of the process.
    #[test]
    #[ignore = "needs photos"]
    fn a_long_session() {
        let folder = PathBuf::from(std::env::var("LATENT_SESSION").unwrap());
        let Some(mut window) = Window::new("session", 0) else { return };
        window.app.open(&window.ctx.clone(), folder);
        let count = window.app.strip.photos().len();
        let (start, mut opened, mut slowest) = (Instant::now(), 0, Duration::ZERO);
        while start.elapsed().as_secs() < 30 {
            for i in 0..2 * count {
                window.key(if i < count { Key::ArrowRight } else { Key::ArrowLeft });
                thread::sleep(Duration::from_millis(33));
            }
            opened += 2 * count;
            let stopped = Instant::now();
            window.key(Key::ArrowRight);
            let is_open = |window: &Window| window.app.document.as_ref().unwrap().is_ready();
            while !is_open(&window) && stopped.elapsed().as_secs() < 10 {
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(5));
            }
            assert!(is_open(&window));
            slowest = slowest.max(stopped.elapsed());
        }
        println!("{opened} photos passed, then the next one was there after {slowest:?} at most");
        println!("resting");
        for _ in 0..30 {
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn a_photo_that_was_loaded_before_the_window_is_shown_if_it_is_the_right_one() {
        let Some(mut window) = Window::new("early", 2) else { return };
        let [first, second] = ["0.png", "1.png"].map(|name| window.folder.join(name));
        image::RgbImage::new(50, 20).save(&second).unwrap();
        for (loaded, opened, width) in [(&first, &first, 30), (&first, &second, 50)] {
            window.app.early = Some((loaded.clone(), Early::load(&window.app.gpu, loaded.clone())));
            window.app.open(&window.ctx.clone(), opened.clone());
            while !window.app.document.as_ref().unwrap().is_ready() {
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(window.app.document.as_ref().unwrap().image.as_ref().unwrap().width, width);
            assert!(window.app.early.is_none());
        }
    }

    #[test]
    fn browsing_quickly_ends_at_the_right_photo() {
        let Some(mut window) = Window::new("quickly", 30) else { return };
        for _ in 0..29 {
            window.key(Key::ArrowRight);
        }
        window.wait_until_ready();
        assert_eq!(window.open(), 29);
    }

    #[test]
    fn masks_are_drawn_changed_and_undone_with_the_mouse() {
        let Some(mut window) = Window::new("masks", 0) else { return };
        let gray = image::Rgb([100; 3]);
        image::RgbImage::from_pixel(900, 600, gray).save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        let middle = window.canvas().center();
        // The photo is shown at its real size.
        let on_photo = |x: f32, y: f32| middle + vec2(x - 0.5, y - 0.5) * vec2(900.0, 600.0);
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;

        window.key(Key::M);
        window.drag(on_photo(0.2, 0.5), on_photo(0.6, 0.5));
        let edits = window.edits();
        assert_eq!(edits.masks.len(), 1);
        let Shape::Linear { full, none } = edits.masks[0].parts[0].shape else { panic!() };
        assert!(near(full, [0.2, 0.5]) && near(none, [0.6, 0.5]), "{full:?} {none:?}");

        // Its end can be dragged on, and the photo stays where it is.
        window.drag(on_photo(0.6, 0.5), on_photo(0.4, 0.5));
        let edits = window.edits();
        let Shape::Linear { full, none } = edits.masks[0].parts[0].shape else { panic!() };
        assert!(near(full, [0.2, 0.5]) && near(none, [0.4, 0.5]), "{full:?} {none:?}");

        // It is red until it does something.
        window.frame(vec![]);
        let red = |picture: &image::RgbaImage, x: f32| {
            let at = on_photo(x, 0.3);
            let [r, g, ..] = picture.get_pixel(at.x as u32, at.y as u32).0;
            (r, g)
        };
        let picture = window.picture();
        assert!(red(&picture, 0.05).0 > 150 && red(&picture, 0.05).1 < 80);
        assert_eq!(red(&picture, 0.9), (100, 100));
        let path = window.app.document.as_ref().unwrap().path.clone();
        let change = |window: &mut Window| {
            window.app.library.photo(&path).edits.masks.edit()[0].adjust.exposure = 1.0;
            (0..3).for_each(|_| window.frame(vec![]));
        };
        change(&mut window);
        let picture = window.picture();
        let (r, g) = red(&picture, 0.05);
        assert!(r == g && r > 125, "{r} {g}");
        assert_eq!(red(&picture, 0.9), (100, 100));

        window.app.perform(&window.ctx.clone(), Action::Undo);
        assert_eq!(window.edits().masks[0].adjust.exposure, 0.0);
        for _ in 0..2 {
            window.app.perform(&window.ctx.clone(), Action::Undo);
        }
        assert_eq!(window.edits(), Edits::default());

        // With no masks left the tool must not fall over what it had selected.
        (0..3).for_each(|_| window.frame(vec![]));
        window.key(Key::Enter);
        assert!(window.app.mask_tool.is_none());
    }

    #[test]
    fn ranges_are_picked_from_the_photo_and_undone() {
        let Some(mut window) = Window::new("ranges", 0) else { return };
        // Dark gray, light gray, red and blue, from left to right.
        image::RgbImage::from_fn(900, 600, |x, _| {
            image::Rgb([[50, 50, 50], [190, 190, 190], [190, 40, 40], [40, 60, 190]][x as usize / 225])
        })
        .save(window.folder.join("0.png"))
        .unwrap();
        window.open_folder();
        let middle = window.canvas().center();
        let at = |i: usize| middle + vec2((i as f32 + 0.5) * 225.0 - 450.0, 40.0);
        // How red the mask makes each of them.
        let red = |window: &mut Window| {
            window.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
            window.frame(vec![]);
            let picture = window.picture();
            [0, 1, 2, 3].map(|i| picture.get_pixel(at(i).x as u32, at(i).y as u32 - 100).0)
        };
        window.key(Key::M);
        let plain = [[50, 50, 50, 255], [190, 190, 190, 255], [190, 40, 40, 255], [40, 60, 190, 255]];
        let button = |window: &mut Window, name: &str| {
            let at = window.find(name);
            window.click(at);
        };

        // Brightness is there right away. A click in the photo moves it.
        button(&mut window, "Brightness");
        assert!(matches!(window.edits().masks[0].parts[0].shape, Shape::Brightness(_)));
        let shown = red(&mut window);
        assert!(shown[0] == plain[0] && shown[3] == plain[3] && shown[1][1] < 120, "{shown:?}");
        window.click(at(0));
        let shown = red(&mut window);
        assert!(shown[1] == plain[1] && shown[0][0] > 120, "{shown:?}");
        window.app.perform(&window.ctx.clone(), Action::Undo);
        let Shape::Brightness(range) = window.edits().masks[0].parts[0].shape else { panic!() };
        assert_eq!(range.to, 100.0);

        // Color needs a click. With Shift it finds one more.
        button(&mut window, "Color");
        window.click(at(2));
        let samples = |window: &mut Window| {
            let Shape::Color(color) = &window.edits().masks[1].parts[0].shape else { panic!() };
            color.samples.clone()
        };
        let [[l, t, r, b]] = samples(&mut window)[..] else { panic!() };
        assert!(l < 0.625 && r > 0.625 && r - l < 0.02 && b - t < 0.02);
        let shown = red(&mut window);
        assert!([0, 1, 3].iter().all(|i| shown[*i] == plain[*i]) && shown[2] != plain[2], "{shown:?}");
        window.shift_click(at(3));
        assert_eq!(samples(&mut window).len(), 2);
        let shown = red(&mut window);
        assert!(shown[3][0] > 100 && shown[2] != plain[2] && shown[1] == plain[1], "{shown:?}");
        for _ in 0..6 {
            window.shift_click(at(3));
        }
        assert_eq!(samples(&mut window).len(), crate::mask::MAX_SAMPLES);
        // The same buttons are there for parts, further down. Each part says what it does to the mask.
        button(&mut window, "Change the shape");
        (0..30).for_each(|_| window.frame(vec![]));
        let intersect = window.reveal("Intersect");
        window.click(intersect);
        window.settle();
        let across = window.find("Brightness").x;
        window.click(pos2(across, intersect.y + 78.0));
        let parts = window.edits().masks[1].parts.clone();
        assert!(matches!(parts[1].shape, Shape::Brightness(_)), "{parts:?}");
        assert_eq!(parts[1].how, crate::mask::How::Intersect);
        window.app.perform(&window.ctx.clone(), Action::Undo);
        (0..2).for_each(|_| window.frame(vec![]));
        assert_eq!(window.edits().masks[1].parts.len(), 1);
        // A drag takes the average of a box, and starts over.
        window.drag(at(0) - vec2(50.0, 50.0), at(0) + vec2(40.0, 60.0));
        let [[l, t, r, b]] = samples(&mut window)[..] else { panic!() };
        assert!((r - l - 0.1).abs() < 0.01 && (b - t - 110.0 / 600.0).abs() < 0.01);
        for _ in 0..20 {
            window.app.perform(&window.ctx.clone(), Action::Undo);
        }
        assert_eq!(window.edits(), Edits::default());
        assert_eq!(red(&mut window), plain);
    }

    #[test]
    fn painting_makes_strokes_and_erases() {
        let Some(mut window) = Window::new("paint", 0) else { return };
        image::RgbImage::new(900, 600).save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        window.app.mask_tool = Some(MaskTool::painting());
        let (from, to) = (pos2(400.0, 300.0), pos2(600.0, 300.0));
        window.drag(from, to);
        window.click(pos2(500.0, 400.0));
        let masks = window.edits().masks;
        assert_eq!((masks.len(), masks[0].parts.len()), (1, 1));
        let Shape::Brush(strokes) = &masks[0].parts[0].shape else { panic!() };
        assert_eq!(strokes.len(), 2);
        let dabs = &strokes[0].dabs;
        // 200 pixels, a dab every 0.2 of the radius of 45.
        assert!((20..=24).contains(&dabs.len()), "{}", dabs.len());
        assert!((dabs.last().unwrap()[0] - dabs[0][0] - 200.0 / 900.0).abs() < 0.02);
        assert_eq!(strokes[1].dabs.len(), 1);
        // Zooming still works while the brush is on top of the photo.
        window.frame(vec![Event::PointerMoved(from)]);
        window.frame(vec![Event::Zoom(3.0)]);
        window.frame(vec![]);
        assert!(window.app.document.as_ref().unwrap().zoom.is_some());
    }

    /// Four photos, and a mask in the first one that makes it brighter.
    fn window_with_a_mask(name: &str) -> Option<(Window, Vec<PathBuf>)> {
        let mut window = Window::new(name, 0)?;
        for i in 0..4 {
            image::RgbImage::from_pixel(300, 200, image::Rgb([90; 3])).save(window.folder.join(format!("{i}.png"))).unwrap();
        }
        window.open_folder();
        let photos = window.app.strip.photos().to_vec();
        window.key(Key::M);
        let shape = Shape::Linear { full: [0.0, 0.0], none: [1.0, 0.0] };
        let part = mask::Part { how: Default::default(), inverted: false, shape };
        let adjust = mask::Adjust { exposure: 1.0, ..Default::default() };
        let mask = Mask { parts: vec![part], adjust, ..Default::default() };
        window.app.library.photo(&photos[0]).edits.masks = Masks::new(vec![mask]);
        window.settle();
        Some((window, photos))
    }

    /// What the last step is called.
    fn last_step(window: &mut Window) -> String {
        let path = window.app.document.as_ref().unwrap().path.clone();
        window.app.library.photo(&path).history().steps.pop().unwrap_or_default()
    }

    /// Chooses these one after the other in the menu of a mask.
    fn choose(window: &mut Window, mask: &str, texts: &[&str]) {
        window.settle();
        window.right_click(window.find(mask));
        for text in texts {
            window.settle();
            window.click(window.find_on_top(text));
        }
        window.settle();
    }

    #[test]
    fn masks_are_inverted_and_duplicated_with_menu_and_keys() {
        let Some((mut window, photos)) = window_with_a_mask("mask-invert") else { return };
        let before = window.edits();
        let bright = |window: &mut Window| {
            window.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
            window.settle();
            let (picture, at) = (window.picture(), window.canvas().center());
            [-140.0, 140.0].map(|x| picture.get_pixel((at.x + x) as u32, at.y as u32).0[0])
        };
        let shown = bright(&mut window);
        assert!(shown[0] > shown[1] + 20, "{shown:?}");
        // The button in its row opens the same menu as a right click.
        let row = window.find("×");
        window.click(row - vec2(30.0, 0.0));
        window.settle();
        window.click(window.find_on_top("Invert"));
        let shown = bright(&mut window);
        assert!(shown[1] > shown[0] + 20, "{shown:?}");
        assert_eq!(last_step(&mut window), "Mask inverted");
        window.find("1  Linear (inverted)");
        window.key_with(Key::I, CTRL);
        assert_eq!(window.edits(), before);
        for wanted in [true, false] {
            window.app.perform(&window.ctx.clone(), Action::Undo);
            assert_eq!(window.edits().masks[0].parts[0].inverted, wanted, "one step each");
        }
        window.app.perform(&window.ctx.clone(), Action::Redo);
        assert!(window.edits().masks[0].parts[0].inverted);
        window.app.perform(&window.ctx.clone(), Action::Undo);

        // A copy has the settings, but isn't what was found in other photos.
        window.app.library.photo(&photos[0]).edits.masks.edit()[0].found = Some(Found { of: 7, sure: 1.0 });
        window.settle();
        window.key_with(Key::J, CTRL);
        window.settle();
        let masks = window.edits().masks;
        assert_eq!((masks.len(), masks[1].adjust, masks[1].found), (2, masks[0].adjust, None));
        assert_eq!((masks.of(7), last_step(&mut window)), (Some(0), "Mask duplicated".into()));
        assert_eq!(window.app.mask_tool.as_ref().unwrap().current(), 1);
        window.app.perform(&window.ctx.clone(), Action::Undo);
        choose(&mut window, "1  Linear", &["Duplicate inverted"]);
        let masks = window.edits().masks;
        assert_eq!((masks.len(), masks[1].adjust, masks[1].title()), (2, Default::default(), "Linear (inverted)".into()));
        assert_eq!(last_step(&mut window), "Mask duplicated inverted");

        // There is no room for more than 16, and nothing happens without the mask screen.
        for _ in 0..20 {
            window.key_with(Key::J, CTRL);
        }
        assert_eq!(window.edits().masks.len(), mask::MAX_MASKS);
        assert_eq!(window.app.notice.as_ref().unwrap().text, "A photo can have 16 masks");
        window.key(Key::M);
        let before = window.edits();
        window.key_with(Key::I, CTRL);
        assert_eq!(window.edits(), before);
    }

    #[test]
    fn masks_are_combined_and_the_other_one_stays() {
        let Some((mut window, photos)) = window_with_a_mask("mask-combine") else { return };
        let radial = mask::Radial { center: [0.5, 0.5], radii: [0.2, 0.3], angle: 0.0, feather: 50.0 };
        let part = |how, shape| mask::Part { how, inverted: false, shape };
        let range = mask::Brightness { from: 60.0, to: 100.0, soft_below: 20.0, soft_above: 20.0 };
        let parts = vec![part(mask::How::Add, Shape::Radial(radial)), part(mask::How::Subtract, Shape::Brightness(range))];
        window.app.library.photo(&photos[0]).edits.masks.edit().push(Mask { parts, ..Default::default() });
        window.settle();
        let before = window.edits().masks;
        for (text, title, step) in [
            ("Add another mask", "Linear + (Radial − Brightness)", "Mask added to another"),
            ("Subtract another mask", "Linear − (Radial − Brightness)", "Mask subtracted from another"),
            ("Keep only what is also in", "Linear & Radial − Brightness", "Masks intersected"),
        ] {
            choose(&mut window, "1  Linear", &[text, "2  Radial − Brightness"]);
            let masks = window.edits().masks;
            assert_eq!((masks.len(), masks[0].title(), &masks[1]), (2, title.into(), &before[1]));
            assert_eq!(masks[0].adjust, before[0].adjust);
            assert_eq!(last_step(&mut window), step);
            window.picture(); // it can be drawn
            // The part with the other mask can be chosen, inverted and removed like any other.
            if text == "Add another mask" {
                window.click(window.find("(Radial − Brightness)"));
                window.settle();
                window.frame(vec![Event::PointerMoved(window.canvas().center())]);
            }
            window.app.perform(&window.ctx.clone(), Action::Undo);
            assert_eq!(window.edits().masks, before);
        }
    }

    #[test]
    fn a_mask_is_copied_to_another_photo_and_keeps_those_there() {
        let Some((mut window, photos)) = window_with_a_mask("mask-paste") else { return };
        window.app.library.photo(&photos[0]).edits.masks.edit()[0].found = Some(Found { of: 7, sure: 1.0 });
        choose(&mut window, "1  Linear", &["Copy mask"]);
        assert!(window.app.copied.is_none(), "settings are something else");
        let copied = window.edits().masks[0].clone();
        window.app.library.photo(&photos[0]).edits.exposure = 0.5;
        window.settle();
        assert_eq!(last_step(&mut window), "Exposure +0.50", "copying is no step");
        // Into the same photo.
        choose(&mut window, "1  Linear", &["Paste mask"]);
        let masks = window.edits().masks;
        assert_eq!((masks.len(), &masks[1]), (2, &copied.copied()));
        assert_eq!(last_step(&mut window), "Mask pasted");

        // Into another one that has no mask yet, with the button, and inverted from the menu bar.
        window.key(Key::ArrowRight);
        window.wait_until_ready();
        window.settle();
        window.click(window.find("Paste"));
        window.settle();
        assert_eq!(&*window.edits().masks, [copied.copied()]);
        assert!(window.app.notice.as_ref().unwrap().text.starts_with("The mask is at the same place"));
        window.key(Key::M);
        window.settle();
        assert!(window.app.mask_tool.is_none());
        window.click(window.find("Edit"));
        window.settle();
        window.click(window.find_on_top("Paste mask inverted"));
        window.settle();
        let masks = window.edits().masks;
        assert_eq!((masks.len(), masks[1].adjust, masks[1].title()), (2, copied.adjust, "Linear (inverted)".into()));
        assert!(window.app.mask_tool.is_some() && masks[1].found.is_none());
        assert_eq!(last_step(&mut window), "Mask pasted inverted");
        window.app.perform(&window.ctx.clone(), Action::Undo);
        assert_eq!(window.edits().masks.len(), 1);
    }

    #[test]
    fn a_mask_gets_a_name() {
        let Some((mut window, _)) = window_with_a_mask("mask-name") else { return };
        choose(&mut window, "1  Linear", &["Rename"]);
        window.frame(vec![Event::Text("  Left  side ".into())]);
        window.key(Key::Enter);
        window.settle();
        window.find("1  Left side");
        assert_eq!((window.edits().masks[0].name.as_str(), last_step(&mut window)), ("Left side", "Mask renamed".into()));
        assert!(window.app.mask_tool.is_some(), "Enter was for the name");
        // Esc leaves it.
        choose(&mut window, "1  Left side", &["Rename"]);
        window.frame(vec![Event::Text("x".into())]);
        window.key(Key::Escape);
        window.settle();
        window.find("1  Left side");
        assert!(window.app.mask_tool.is_some());
        window.app.perform(&window.ctx.clone(), Action::Undo);
        window.settle();
        window.find("1  Linear");
    }

    #[test]
    fn the_curve_of_a_mask_is_dragged_and_stays_open() {
        let Some((mut window, photos)) = window_with_a_mask("mask-curve") else { return };
        let title = window.reveal("Curve");
        window.click(title);
        window.settle();
        // Up from the middle of the area below the tabs.
        let middle = window.reveal("Green") + vec2(0.0, 125.0);
        window.drag(middle, middle - vec2(0.0, 40.0));
        window.settle();
        let edits = window.app.library.photo(&photos[0]).edits.clone();
        let points = edits.masks[0].adjust.curves.all;
        assert_eq!(points.get().len(), 3, "{points:?}");
        assert!(points.get()[1][1] > points.get()[1][0] + 0.05, "{points:?}");
        assert_eq!(edits.curves, Default::default());
        // It says so in its title, and that doesn't close it.
        window.reveal("Curve •");
        window.reveal("Straighten");
        window.app.perform(&window.ctx.clone(), Action::Undo);
        assert_eq!(window.app.library.photo(&photos[0]).edits.masks[0].adjust.curves, Default::default());
    }

    fn seen(sure: f32) -> Result<Seeing, batch::Failure> {
        let pixels = Arc::new(Pixels::new([2, 1], &[0, 255]).unwrap());
        let picture = Picture { name: "Subject".into(), place: [0.0, 0.0, 1.0, 1.0], pixels };
        Ok(Seeing::Found(mask::Part::picture(picture), sure))
    }

    #[test]
    fn a_mask_goes_to_other_photos_and_the_unsure_ones_are_checked() {
        let Some((mut window, photos)) = window_with_a_mask("follow") else { return };
        let at = window.reveal("Find it in other photos…");
        window.click(at);
        window.settle();
        window.find("Looks at all 3 other photos that are shown");
        window.key(Key::Escape);
        window.settle();
        assert!(window.app.page.is_none() && window.app.following.is_none());

        // Without the network, which isn't on every computer.
        window.app.library.photo(&photos[0]).edits.contrast = 20.0;
        let job = window.app.prepare_following(0, photos[1..].to_vec(), true, false).unwrap();
        assert_eq!(job.examples.len(), 1);
        window.app.follow_news(News::Started);
        window.app.follow_news(News::Looked(photos[1].clone(), seen(0.95)));
        window.app.follow_news(News::Looked(photos[2].clone(), seen(0.5)));
        window.settle();
        window.find("Looked at 2 of 3");
        window.app.follow_news(News::Looked(photos[3].clone(), Ok(Seeing::Nothing)));
        window.app.follow_news(News::Done(Ok(())));
        window.settle();
        window.find("Found it in 2 of 3 photos. 1 to check");
        for (photo, sure) in photos.iter().zip([Some(1.0), Some(0.95), Some(0.5), None]) {
            let edits = library::saved_edits(photo).unwrap();
            assert_eq!(edits.contrast, 20.0);
            let mask = edits.masks.first();
            assert_eq!(mask.and_then(|mask| mask.found).map(|found| found.sure), sure);
            assert!(mask.is_none_or(|mask| mask.adjust.exposure == 1.0 && mask.found.unwrap().of == job.of));
        }

        window.click(window.find("Check"));
        window.wait_until_ready();
        window.settle();
        assert_eq!(window.app.document.as_ref().unwrap().path, photos[2]);
        assert_eq!(window.app.strip.shown().count(), 1);
        window.find("Is this the right part?");
        window.click(window.find("It’s right"));
        window.settle();
        window.find("All masks are checked");
        assert_eq!(window.app.strip.shown().count(), 4);
        assert_eq!(library::saved_edits(&photos[2]).unwrap().masks[0].found.unwrap().sure, 1.0);

        // Once more: those that have it only get the settings, and the user's own shape stays.
        let job = window.app.prepare_following(0, vec![photos[0].clone()], false, false).unwrap();
        assert_eq!(job.examples.len(), 4, "every edited photo might be one");
        window.app.follow_news(News::Looked(photos[0].clone(), seen(0.9)));
        window.app.follow_news(News::Done(Ok(())));
        let edits = window.app.library.photo(&photos[0]).edits.clone();
        assert!(matches!(edits.masks[0].parts[0].shape, Shape::Linear { .. }) && edits.masks.len() == 1);
    }

    #[test]
    fn changing_a_mask_says_that_it_is_right_and_looking_can_be_undone() {
        let Some((mut window, photos)) = window_with_a_mask("follow undo") else { return };
        window.app.prepare_following(0, photos[1..].to_vec(), false, false).unwrap();
        window.app.follow_news(News::Started);
        for photo in &photos[1..] {
            window.app.follow_news(News::Looked(photo.clone(), seen(0.4)));
        }
        window.app.follow_news(News::Done(Ok(())));
        window.settle();
        window.click(window.find("Undo"));
        window.settle();
        assert!(photos[1..].iter().all(|photo| library::saved_edits(photo).unwrap().masks.is_empty()));
        assert_eq!(library::saved_edits(&photos[0]).unwrap().masks.len(), 1);

        window.app.prepare_following(0, photos[1..3].to_vec(), false, false).unwrap();
        window.app.follow_news(News::Looked(photos[1].clone(), seen(0.4)));
        window.app.follow_news(News::Looked(photos[2].clone(), seen(0.4)));
        window.app.follow_news(News::Done(Ok(())));
        window.settle();
        window.click(window.find("Check"));
        window.wait_until_ready();
        window.settle();
        let invert = window.reveal("Invert");
        window.click(invert);
        window.settle();
        let found = window.edits().masks[0].found.unwrap();
        assert_eq!(found.sure, 1.0);
        window.find("1 more photo to check");
        window.find("Try them again");
        // Pasted at the same place in another photo it is something else.
        window.key_with(Key::M, Modifiers::NONE);
        window.settle();
        assert!(window.app.checking.is_none() && window.app.strip.shown().count() == 4);
        window.app.copied = Some(window.edits());
        window.app.parts = Parts::ALL;
        window.app.selected = [photos[3].clone()].into();
        window.app.paste();
        let pasted = library::saved_edits(&photos[3]).unwrap();
        assert!(pasted.masks[0].found.is_none() && window.edits().masks[0].found.is_some());
    }

    #[test]
    fn looking_can_be_undone_when_the_steps_are_forgotten_and_full_photos_stay_as_they_are() {
        let Some((mut window, photos)) = window_with_a_mask("follow many") else { return };
        // The second photo has the mask already, with other settings.
        window.app.prepare_following(0, photos[1..2].to_vec(), false, false).unwrap();
        window.app.follow_news(News::Looked(photos[1].clone(), seen(0.95)));
        window.app.follow_news(News::Done(Ok(())));
        let shape = Shape::Linear { full: [0.0, 1.0], none: [1.0, 0.0] };
        let part = mask::Part { how: Default::default(), inverted: false, shape };
        let full = vec![Mask { parts: vec![part], ..Default::default() }; mask::MAX_MASKS];
        *window.app.library.photo(&photos[2]).edits.masks.edit() = full;
        window.app.library.photo(&photos[2]).commit(&photos[2]).unwrap();
        let before: Vec<_> = photos.iter().map(|photo| library::saved_edits(photo).unwrap()).collect();

        window.app.library.photo(&photos[0]).edits.contrast = 20.0;
        window.app.library.photo(&photos[0]).edits.masks.edit()[0].adjust.exposure = -1.0;
        window.app.prepare_following(0, photos[1..].to_vec(), true, true).unwrap();
        for photo in &photos[1..] {
            window.app.follow_news(News::Looked(photo.clone(), seen(0.6)));
        }
        window.app.follow_news(News::Done(Ok(())));
        let after = |i: usize| library::saved_edits(&photos[i]).unwrap();
        assert!(after(2) == before[2], "a photo that is reported as failed has to stay as it was");
        assert!(after(1).contrast == 20.0 && after(1).masks[0].adjust.exposure == -1.0 && after(3).contrast == 20.0);

        // As if there were hundreds of others in between.
        window.app.library = Library::default();
        let followed = window.app.followed.take().unwrap();
        assert_eq!((followed.changed.len(), followed.failed.len()), (2, 1));
        window.app.undo_following(&followed);
        for i in 1..4 {
            assert!(after(i) == before[i], "photo {i}");
        }
    }

    /// The key for shortcuts. A Mac has another one, and there both together mean something else.
    const CTRL: Modifiers =
        if system::MAC { Modifiers { mac_cmd: true, ..Modifiers::COMMAND } } else { Modifiers { ctrl: true, ..Modifiers::COMMAND } };

    impl Window {
        /// Two folders with 3 and 2 photos, as a library.
        fn library(name: &str) -> Option<Self> {
            let mut window = Self::new(name, 0)?;
            for (folder, count) in [("Halloween", 3), ("Brussels", 2)] {
                std::fs::create_dir_all(window.folder.join(folder)).unwrap();
                for i in 0..count {
                    let picture = image::RgbImage::from_pixel(60, 40, image::Rgb([90; 3]));
                    picture.save(window.folder.join(folder).join(format!("{folder} {i}.png"))).unwrap();
                }
            }
            window.app.add_to_library(&window.ctx.clone(), &window.folder.clone());
            window.wait_for_library();
            Some(window)
        }

        fn wait_for_library(&mut self) {
            let start = Instant::now();
            while self.app.collection.is_scanning() {
                assert!(start.elapsed().as_secs() < 60);
                self.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
            self.settle();
        }

        fn names(&self) -> Vec<String> {
            self.app.strip.shown().map(|path| folder::name(path)).collect()
        }

        fn type_text(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.into())]);
            self.settle();
        }
    }

    #[test]
    fn photos_from_all_folders_are_collected_in_albums_and_found_again() {
        let Some(mut window) = Window::library("library") else { return };
        assert!(window.app.grid && window.names().len() == 5);
        let click = |window: &mut Window, text: &str| {
            let at = window.find(text);
            window.click(at);
            window.settle();
        };
        let ctrl = CTRL;
        let folder = window.folder.clone();

        // Search, from anywhere.
        window.key_with(Key::F, ctrl);
        window.settle();
        window.type_text("brus 1.png");
        assert_eq!(window.names(), ["Brussels 1.png"]);
        window.type_text(" zzz");
        window.find("Nothing found");
        assert!(window.app.document.is_none(), "nothing can happen to a photo that isn't shown");
        window.key(Key::Num5);
        window.key(Key::G);
        window.settle();
        assert!(window.app.grid);
        window.key(Key::Escape);
        window.settle();
        assert_eq!(window.names().len(), 5);

        // Two photos of different folders go into a new album, and get a keyword.
        let pair = [folder.join("Brussels").join("Brussels 0.png"), folder.join("Halloween").join("Halloween 2.png")];
        window.app.selected = pair.iter().cloned().collect();
        window.key_with(Key::K, ctrl);
        window.settle();
        window.find("Albums and keywords of 2 photos");
        window.type_text("witch hat");
        window.key(Key::Enter);
        window.settle();
        window.find("witch hat  ×");
        click(&mut window, "New album");
        window.type_text("Best of");
        window.key(Key::Enter);
        window.settle();
        window.key(Key::Escape);
        window.settle();
        window.key(Key::Escape);
        window.settle();
        assert!(window.app.page.is_none());
        for photo in &pair {
            let labels = library::about(photo).unwrap().1;
            assert!(labels.albums.contains("Best of") && labels.keywords.contains("witch hat"));
        }
        click(&mut window, "Best of");
        assert_eq!(window.names().len(), 2);
        // Rated there, it is the same photo everywhere.
        window.key(Key::Num4);
        window.settle();
        let rated = window.app.document.as_ref().unwrap().path.clone();
        click(&mut window, "All photos");
        assert_eq!((window.names().len(), window.app.library.summary(&rated).mark.rating), (5, 4));

        // Out of the album that is shown, it goes away, and the next one is open.
        click(&mut window, "Best of");
        window.key_with(Key::K, ctrl);
        window.settle();
        let place = window.find_on_top("Best of");
        window.click(place);
        window.settle();
        window.key(Key::Escape);
        window.settle();
        assert_eq!(window.names().len(), 1);
        assert_ne!(window.app.document.as_ref().unwrap().path, rated);
        assert!(library::about(&rated).unwrap().1.albums.is_empty());

        // A photo that comes later is found, and one that is deleted goes.
        image::RgbImage::new(30, 20).save(folder.join("Brussels").join("Brussels 7.png")).unwrap();
        std::fs::remove_file(folder.join("Halloween").join("Halloween 0.png")).unwrap();
        window.app.start_library_scan();
        window.wait_for_library();
        click(&mut window, "Brussels");
        assert_eq!(window.names().len(), 3);
        click(&mut window, "Halloween");
        assert_eq!(window.names().len(), 2);
        click(&mut window, "witch hat");
        assert_eq!(window.names().len(), 2);

        // A folder that is opened by itself has nothing to do with it.
        window.app.open(&window.ctx.clone(), folder.join("Halloween"));
        window.settle();
        assert!(!window.app.collection.is_shown() && window.names().len() == 2);
        window.key(Key::L);
        window.settle();
        assert_eq!(window.names().len(), 5);
    }

    #[test]
    fn a_large_album_is_renamed_without_holding_the_window() {
        let Some(mut window) = Window::new("album", 300) else { return };
        window.app.add_to_library(&window.ctx.clone(), &window.folder.clone());
        window.wait_for_library();
        let photos = window.app.strip.photos().to_vec();
        assert_eq!(photos.len(), 300);
        let add = |name: &str| library::Relabel::add(library::Kind::Album, name);
        window.app.library.label(&photos, &add("Trip")).unwrap();
        window.settle();
        let count = |window: &Window, name: &str| {
            let place = crate::catalog::Place::Album(name.into());
            window.app.collection.catalog.find(&place, "", Default::default()).len()
        };
        assert_eq!(count(&window, "Trip"), 300);
        let ctx = window.ctx.clone();
        window.app.do_ask(&ctx, crate::sidebar::Ask::Rename("Trip".into(), "Rome".into()));
        window.frame(vec![]);
        let done = count(&window, "Rome");
        assert!(done > 0 && done + count(&window, "Trip") == 300, "{done}");
        // A second change waits for the first one, and nothing is lost.
        window.app.do_ask(&ctx, crate::sidebar::Ask::Rename("Rome".into(), "Roma".into()));
        for _ in 0..1000 {
            window.frame(vec![]);
            if count(&window, "Roma") == 300 {
                break;
            }
        }
        assert_eq!(["Trip", "Rome", "Roma"].map(|name| count(&window, name)), [0, 0, 300]);
        // Deleting it, and closing the program at once.
        window.app.do_ask(&ctx, crate::sidebar::Ask::Delete("Roma".into()));
        window.app.finish_renaming();
        assert!(photos.iter().all(|photo| library::about(photo).unwrap().1.albums.is_empty()));
    }

    /// Pictures of a library that is made of the photos in a folder, in `out/ui/library-*.png`:
    /// `LATENT_LIBRARY="samples" cargo test --release --lib pictures_of_the_library -- --ignored`
    #[test]
    #[ignore]
    fn pictures_of_the_library() {
        let Some(mut window) = Window::new("library pictures", 0) else { return };
        let photos = folder::list(Path::new(&std::env::var("LATENT_LIBRARY").unwrap())).photos;
        let shoots = ["2025/Brussels trip", "2025/Garden", "2026/Halloween", "2026/Halloween/Backstage", "2026/Rome"];
        let drives = ["Photos", "Old drive"];
        for (i, photo) in photos.iter().enumerate() {
            let place = window.folder.join(drives[usize::from(i % 7 == 6)]).join(shoots[i % shoots.len()]);
            std::fs::create_dir_all(&place).unwrap();
            let to = place.join(photo.file_name().unwrap());
            // Copies would take long.
            std::fs::hard_link(photo, &to).or_else(|_| std::fs::copy(photo, &to).map(|_| ())).unwrap();
        }
        if let Ok(size) = std::env::var("LATENT_SIZE") {
            let (width, height) = size.split_once('x').unwrap();
            window.size = vec2(width.parse().unwrap(), height.parse().unwrap());
        }
        std::fs::create_dir_all("out/ui").unwrap();
        let picture = |window: &mut Window, name: &str| {
            for i in 0..80 {
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(if i % 10 == 0 { 120 } else { 3 }));
            }
            window.picture().save(format!("out/ui/library-{name}.png")).unwrap();
        };
        let home = window.folder.join("home");
        window.app.start_library(&window.ctx.clone(), Some(home));
        window.key(Key::L);
        picture(&mut window, "1-new");
        for drive in drives {
            window.app.add_to_library(&window.ctx.clone(), &window.folder.join(drive));
            window.wait_for_library();
        }
        window.key(Key::L);
        window.settle();
        let all = window.app.strip.photos().to_vec();
        let label = |window: &mut Window, kind, name: &str, step: usize| {
            let some: Vec<_> = all.iter().step_by(step).cloned().collect();
            window.app.library.label(&some, &library::Relabel::add(kind, name)).unwrap();
        };
        for (name, step) in [("Best of 2026", 3), ("For the website", 5), ("Prints", 7)] {
            label(&mut window, library::Kind::Album, name, step);
        }
        for (name, step) in [("rabbit", 2), ("witch hat", 4), ("night", 6), ("client", 9)] {
            label(&mut window, library::Kind::Keyword, name, step);
        }
        for (i, photo) in all.iter().enumerate() {
            window.app.library.mark(std::slice::from_ref(photo), Change::Rating((i * 5 % 6) as u8)).unwrap();
        }
        // Seen once, their small pictures are kept.
        picture(&mut window, "0-before");
        let old = window.folder.join("Old drive");
        std::fs::rename(&old, window.folder.join("moved")).unwrap();
        // As if Latent was started again.
        window.app.library = Library::default();
        window.app.strip = Filmstrip::new(&window.ctx);
        window.app.save_index();
        let home = window.folder.join("home");
        window.app.start_library(&window.ctx.clone(), Some(home));
        window.wait_for_library();
        let at = window.find("All photos");
        window.click(at);
        picture(&mut window, "2-all");
        let at = window.find("Best of 2026");
        window.click(at);
        picture(&mut window, "3-album");
        window.key_with(Key::A, CTRL);
        window.key_with(Key::K, CTRL);
        picture(&mut window, "4-labels");
        window.key(Key::Escape);
        window.settle();
        window.app.open_card(&window.ctx.clone());
        window.settle();
        let ctx = window.ctx.clone();
        window.app.look_at_card(&ctx, photos[0].parent().unwrap().to_owned());
        window.app.copying.card.options.to = Some(window.folder.join("Photos"));
        for _ in 0..50 {
            window.settle();
            thread::sleep(Duration::from_millis(5));
        }
        let at = window.find("Leave out 24 that are in the library already");
        window.click(at);
        window.settle();
        let at = window.find("What it was, like: Halloween");
        window.click(at);
        window.settle();
        window.type_text("Garden");
        picture(&mut window, "6-card");
        window.key(Key::Escape);
        window.settle();
        window.key(Key::Escape);
        window.key_with(Key::F, CTRL);
        window.settle();
        window.type_text("sony rabbit");
        picture(&mut window, "5-search");
    }

    #[test]
    fn photos_are_sorted_by_date_and_stars_in_folders_too() {
        let Some(mut window) = Window::new("sorting", 0) else { return };
        for (i, day) in [2, 3, 1].into_iter().enumerate() {
            let path = window.folder.join(format!("{i}.png"));
            image::RgbImage::new(30, 20).save(&path).unwrap();
            let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(day * 86_400);
            std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        }
        window.open_folder();
        window.key(Key::G);
        window.settle();
        assert_eq!(window.names(), ["0.png", "1.png", "2.png"]);
        let choose = |window: &mut Window, name: &str| {
            let button = window.app.strip.photos().len();
            let button = window.find(&format!("{button} photos"));
            window.click(button - vec2(130.0 / 2.0 + 20.0, 0.0));
            window.settle();
            let at = window.find(name);
            window.click(at);
            window.settle();
        };
        let wait = |window: &mut Window, names: &[&str]| {
            let start = Instant::now();
            while window.names() != names {
                assert!(start.elapsed().as_secs() < 20, "{:?} is not {names:?}", window.names());
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
        };
        choose(&mut window, "Newest first");
        wait(&mut window, &["1.png", "0.png", "2.png"]);
        assert_eq!(window.app.document.as_ref().unwrap().name, "0.png", "only the order changes");
        choose(&mut window, "Oldest first");
        wait(&mut window, &["2.png", "0.png", "1.png"]);

        // Stars don't move photos until they are sorted again.
        let [first, second] = [0, 1].map(|i| window.folder.join(format!("{i}.png")));
        window.app.mark(std::slice::from_ref(&first), Change::Rating(2));
        window.app.mark(std::slice::from_ref(&second), Change::Rating(4));
        choose(&mut window, "Best rated first");
        wait(&mut window, &["1.png", "0.png", "2.png"]);
        window.app.mark(&[first], Change::Rating(5));
        window.settle();
        assert_eq!(window.names(), ["1.png", "0.png", "2.png"]);

        // A new photo is sorted in, and the next time the best one is open.
        image::RgbImage::new(30, 20).save(window.folder.join("3.png")).unwrap();
        let listing = folder::list(&window.folder);
        let (folder, changes) = (window.folder.clone(), window.app.library.changes());
        window.app.listed(&window.ctx.clone(), &folder, changes, listing);
        wait(&mut window, &["0.png", "1.png", "2.png", "3.png"]);
        choose(&mut window, "Newest first");
        wait(&mut window, &["3.png", "1.png", "0.png", "2.png"]);
        window.open_folder();
        wait(&mut window, &["3.png", "1.png", "0.png", "2.png"]);
        assert_eq!(window.app.document.as_ref().unwrap().name, "3.png");

        // The library remembers its own order.
        window.app.add_to_library(&window.ctx.clone(), &folder);
        window.wait_for_library();
        choose(&mut window, "Best rated first");
        wait(&mut window, &["0.png", "1.png", "3.png", "2.png"]);
        window.app.mark(&[folder.join("2.png")], Change::Rating(5));
        window.settle();
        assert_eq!(window.names(), ["0.png", "1.png", "3.png", "2.png"]);
        assert_eq!((window.app.collection.order, window.app.sorting.order), (crate::catalog::Order::Rated, crate::catalog::Order::Newest));
    }

    #[test]
    fn a_card_is_copied_into_the_library_and_shown() {
        let Some(mut window) = Window::library("card") else { return };
        // Next to the library, not in it.
        let card = window.folder.with_extension("card");
        let _ = std::fs::remove_dir_all(&card);
        std::fs::create_dir_all(card.join("DCIM")).unwrap();
        for (i, name) in ["one", "two", "three"].iter().enumerate() {
            image::RgbImage::new(40 + i as u32, 30).save(card.join("DCIM").join(format!("{name}.png"))).unwrap();
        }
        std::fs::write(card.join("DCIM").join("film.mp4"), "film").unwrap();
        std::fs::copy(window.folder.join("Brussels").join("Brussels 0.png"), card.join("DCIM").join("Brussels 0.png")).unwrap();
        let wait = |window: &mut Window, done: &dyn Fn(&App) -> bool| {
            let start = Instant::now();
            while !done(&window.app) {
                assert!(start.elapsed().as_secs() < 60);
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
            window.settle();
        };
        let look = |window: &mut Window| {
            let at = window.find("Copy from a camera card…");
            window.click(at);
            window.settle();
            window.find("No card found. Put one in and open this again, or choose a folder.");
            window.app.look_at_card(&window.ctx.clone(), card.clone());
            wait(window, &|app| app.copying.card.found.is_some());
        };
        look(&mut window);
        // A copy keeps its time, so one that was made before is known.
        window.find("Leave out 1 that is in the library already");
        let field = window.find("What it was, like: Halloween");
        window.click(field);
        window.settle();
        window.type_text("Garden");
        window.key(Key::Enter);
        window.settle();
        let at = window.find("Copy 4 files");
        window.click(at);
        wait(&mut window, &|app| app.export.is_none());
        window.wait_for_library();
        assert!(window.app.notice.as_ref().is_some_and(|notice| notice.text.starts_with("Copied and checked 4 files in")));
        let mut names = window.names();
        names.sort();
        assert_eq!(names, ["one.png", "three.png", "two.png"], "the folder of the copies");
        let shown = window.app.strip.photos()[0].clone();
        assert!(shown.starts_with(&window.folder) && folder::name(shown.parent().unwrap()).ends_with(" Garden"));
        assert!(shown.with_file_name("film.mp4").exists());

        // The next time, all of them are known.
        look(&mut window);
        window.find("Leave out 4 that are in the library already");
        window.key(Key::Escape);
        window.settle();
        assert!(window.app.page.is_none() && window.app.copying.card.found.is_none());
        std::fs::remove_dir_all(card).unwrap();
    }

    #[test]
    fn photos_in_the_trash_leave_the_library_and_its_albums() {
        let Some(mut window) = Window::new("trash-library", 0) else { return };
        let ctx = window.ctx.clone();
        let photos = window.folder.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        for i in 0..4 {
            image::RgbImage::new(30, 20).save(photos.join(format!("{i}.png"))).unwrap();
        }
        let scanned = |window: &mut Window| {
            window.settle();
            while window.app.collection.is_scanning() || window.app.trashing.is_running() {
                window.frame(vec![]);
            }
            window.settle();
        };
        window.app.add_to_library(&ctx, &photos);
        scanned(&mut window);
        assert_eq!(window.app.strip.photos().len(), 4);
        window.app.selected = [photos.join("1.png"), photos.join("2.png")].into();
        window.app.do_ask(&ctx, crate::sidebar::Ask::AddTo("Rome".into()));
        window.settle();

        // While a scan is going on that has seen it already, or not yet.
        window.app.selected = [photos.join("1.png")].into();
        window.key(Key::Delete);
        window.app.start_library_scan();
        window.key(Key::Enter);
        scanned(&mut window);
        let names = |window: &Window| window.app.strip.photos().iter().map(|path| folder::name(path)).collect::<HashSet<_>>();
        assert_eq!(names(&window), ["0.png", "2.png", "3.png"].map(str::to_owned).into());
        window.app.start_library_scan();
        scanned(&mut window);
        assert_eq!(names(&window).len(), 3);
        window.app.do_ask(&ctx, crate::sidebar::Ask::Show(crate::catalog::Place::Album("Rome".into())));
        window.settle();
        assert_eq!(names(&window), ["2.png".to_owned()].into());
        // The last one of the album.
        window.key(Key::Delete);
        window.key(Key::Enter);
        scanned(&mut window);
        assert!(window.app.strip.photos().is_empty() && window.app.document.is_none());
        assert_eq!(folder::list(&photos).photos.len(), 2);
    }

    #[test]
    fn the_dialog_for_labels_reads_files_only_for_other_photos_or_labels() {
        let Some(mut window) = Window::new("labels once", 2) else { return };
        let ctx = window.ctx.clone();
        window.app.command(&ctx, Command::SelectAll);
        window.app.command(&ctx, Command::Show(Page::Labels));
        window.frame(vec![]);
        assert!(window.app.collection.known_labels().unwrap().is_empty());
        let photo = window.app.strip.photos()[0].clone();
        // Not told to the window, so it would only see it by reading again.
        Library::default().label(&[photo.clone()], &library::Relabel::add(library::Kind::Keyword, "hat")).unwrap();
        window.app.library.mark(&[photo], Change::Rating(2)).unwrap();
        window.frame(vec![]);
        assert!(window.app.collection.known_labels().unwrap().is_empty());
        window.app.selected.remove(&window.app.strip.photos()[1].clone());
        window.frame(vec![]);
        assert_eq!(window.app.collection.known_labels().unwrap(), [("hat".to_owned(), 1)]);
    }

    #[test]
    fn a_version_is_not_deleted_while_something_still_has_results_for_it() {
        let Some(mut window) = Window::new("busy version", 1) else { return };
        let ctx = window.ctx.clone();
        window.app.new_version(&ctx);
        window.settle();
        let version = window.app.document.as_ref().unwrap().path.clone();
        assert!(versions::number(&version).is_some());
        window.app.leveling = Some(Leveling { done: 0, total: 2, changed: 0 });
        window.app.open_version();
        assert!(window.app.page.is_none() && window.app.notice.is_some());
        let level = Message::Leveled { path: version.clone(), turns: 0, found: None, ask: Ask::All };
        window.app.tx.send(level).unwrap();
        window.app.receive(&ctx);
        window.app.leveling = None;
        window.app.open_version();
        assert!(matches!(window.app.page, Some(Page::Version(_))));
    }

    #[test]
    fn photos_on_a_card_say_once_that_they_keep_nothing() {
        let Some(mut window) = Window::new("card photos", 0) else { return };
        let photos = window.folder.join("DCIM/100");
        std::fs::create_dir_all(&photos).unwrap();
        std::fs::write(window.folder.join(crate::ingest::TEST_CARD), "").unwrap();
        for i in 0..2 {
            image::RgbImage::new(30, 20).save(photos.join(format!("{i}.png"))).unwrap();
        }
        window.app.open(&window.ctx.clone(), photos.clone());
        window.settle();
        window.key(Key::Num5);
        window.settle();
        assert_eq!(window.app.notice.take().unwrap().text, CARD_NOTICE);
        window.key(Key::ArrowRight);
        window.key(Key::Num4);
        window.settle();
        assert!(window.app.notice.is_none());
        let ratings = [0, 1].map(|i| window.app.library.summary(&photos.join(format!("{i}.png"))).mark.rating);
        assert_eq!(ratings, [5, 4]);
        assert_eq!(photos.read_dir().unwrap().count(), 2);
    }

    #[test]
    fn a_model_that_arrives_later_changes_only_the_photo_it_was_for() {
        let Some(mut window) = Window::new("late model", 2) else { return };
        for moved_on in [true, false] {
            let request = window.app.document.as_ref().unwrap().request;
            if moved_on {
                window.key(Key::ArrowRight);
                window.settle();
            }
            let document = window.app.document.as_mut().unwrap();
            document.denoised = Denoised::NeedsModel(Model::Bayer);
            let path = document.path.clone();
            window.app.tx.send(Message::Downloaded(request, Model::Bayer, Ok(()))).unwrap();
            let ctx = window.ctx.clone();
            window.app.receive(&ctx);
            assert!(window.app.document.as_ref().unwrap().denoised == Denoised::No);
            assert_eq!(window.app.library.photo(&path).edits.ai_denoise, if moved_on { 0.0 } else { 100.0 });
        }
    }

    #[test]
    fn a_drive_that_is_not_connected_keeps_its_photos_in_the_library() {
        let Some(mut window) = Window::library("library away") else { return };
        let (here, away) = (window.folder.clone(), window.folder.with_extension("away"));
        window.app.selected = window.app.strip.photos().iter().cloned().collect();
        window.key(Key::Num3);
        window.settle();
        std::fs::rename(&here, &away).unwrap();
        window.app.start_library_scan();
        window.wait_for_library();
        assert_eq!(window.names().len(), 5);
        window.find("not connected");
        let first = window.app.strip.photos()[0].clone();
        assert_eq!(window.app.library.summary(&first).mark.rating, 3);
        // Nothing can be saved there now, and it says so.
        window.key(Key::Num1);
        window.settle();
        assert!(window.app.notice.as_ref().is_some_and(|notice| notice.is_error));
        assert_eq!(window.app.library.summary(&first).mark.rating, 3);
        assert!(!here.exists(), "no folder is made for it");
        std::fs::rename(&away, &here).unwrap();
        window.app.start_library_scan();
        window.wait_for_library();
        assert!(window.try_find("not connected").is_none());
        assert_eq!(window.app.library.summary(&first).mark.rating, 3);
    }

    /// With the network, on own photos, and with pictures of it:
    /// `LATENT_FOLLOW="FOLDER|left,top,right,bottom of the thing in the first photo" cargo test --release
    /// follow_real --ignored`
    #[test]
    #[ignore]
    fn follow_real_photos() {
        let what = std::env::var("LATENT_FOLLOW").unwrap();
        let (from, area) = what.split_once('|').unwrap();
        let background = std::env::var("LATENT_BACKGROUND").is_ok();
        let area: Vec<f32> = area.split(',').map(|v| v.parse().unwrap()).collect();
        let Some(mut window) = Window::new("follow real", 0) else { return };
        for photo in folder::list(Path::new(from)).photos {
            std::fs::copy(&photo, window.folder.join(photo.file_name().unwrap())).unwrap();
        }
        window.size = vec2(1400.0, 900.0);
        window.open_folder();
        window.wait_until_ready();
        window.key(Key::M);
        window.settle();
        let picture = |window: &mut Window, name: &str| {
            window.settle();
            window.picture().save(format!("out/ui/follow-{name}.png")).unwrap();
        };
        window.app.mask_tool.as_mut().unwrap().press(Wish::Object);
        let hint = crate::select::Hint { area: Some([area[0], area[1], area[2], area[3]]), ..Default::default() };
        window.app.mask_tool.as_mut().unwrap().select.ask(Wish::Object, crate::select_tool::Place::NewMask, hint);
        window.wait_for_selection();
        let path = window.app.document.as_ref().unwrap().path.clone();
        window.app.library.photo(&path).edits.masks.edit()[0].adjust.exposure = if background { -2.0 } else { 0.7 };
        window.app.library.photo(&path).edits.masks.edit()[0].parts[0].inverted = background;
        window.frame(vec![]);
        picture(&mut window, "1-mask");
        let at = window.reveal("Find it in other photos…");
        window.click(at);
        picture(&mut window, "2-ask");
        window.click(window.find("Find it"));
        window.settle();
        let start = Instant::now();
        let mut shot = false;
        while window.app.following.is_some() {
            window.frame(vec![]);
            if !shot && window.app.following.as_ref().is_some_and(|f| f.progress.done == 4) {
                shot = true;
                picture(&mut window, "3-looking");
            }
            thread::sleep(Duration::from_millis(5));
        }
        let outcome = window.app.followed.as_ref().unwrap();
        println!("{} in {:.1} s, {:?}", outcome.text(0), start.elapsed().as_secs_f32(), outcome.failed);
        picture(&mut window, "4-done");
        window.key(Key::G);
        window.settle();
        thread::sleep(Duration::from_secs(3)); // for the thumbnails
        picture(&mut window, "6-grid");
        window.key(Key::G);
        window.wait_until_ready();
        window.settle();
        if let Some(at) = window.try_find("Check") {
            window.click(at);
            window.wait_until_ready();
            picture(&mut window, "5-check");
        }
    }

    #[test]
    fn the_best_model_asks_first_where_memory_is_little() {
        let Some(mut window) = Window::new("tight", 0) else { return };
        image::RgbImage::from_pixel(300, 200, image::Rgb([90; 3])).save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        window.key(Key::M);
        window.settle();
        window.app.mask_tool.as_mut().unwrap().select.best_with(8);
        window.click(window.find("Subject"));
        window.settle();
        assert!(!window.app.selecting.working, "nothing starts before the answer");
        window.find("Use it anyway");
        window.click(window.find("Use normal AI"));
        window.wait_for_selection();
        assert_eq!(window.app.mask_tool.as_ref().unwrap().select.method(), select_ai::Method::Ai);
        assert!(window.try_find("Use it anyway").is_none());
    }

    #[test]
    fn things_are_selected_by_what_is_in_the_photo() {
        let Some(mut window) = Window::new("select", 0) else { return };
        // A red and a blue square on gray.
        let photo = image::RgbImage::from_fn(900, 600, |x, y| {
            let light = ((x * 7 + y * 13) % 9) as u8;
            match (x, y) {
                (150..350, 200..400) => image::Rgb([200 + light, 40, 30]),
                (550..750, 200..400) => image::Rgb([30, 50, 200 + light]),
                _ => image::Rgb([120 + light, 121 + light, 122 + light]),
            }
        });
        photo.save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        window.key(Key::M);
        // Where a pixel of the photo is on the screen.
        let middle = window.canvas().center();
        let at = |x: f32, y: f32| middle + vec2(x - 450.0, y - 300.0);
        // The weights of the last mask in the middle of both squares and beside them.
        let weights = |window: &mut Window| {
            let masks = window.edits().masks;
            let upright = raw::Flips::default();
            let drawn = crate::mask::draw(&masks.last().unwrap().parts, [900, 600], upright, None);
            [(250, 300), (650, 300), (450, 300)].map(|(x, y)| drawn[y * 900 + x])
        };

        let tool = window.app.mask_tool.as_mut().unwrap();
        tool.select.without_ai();
        tool.press(Wish::Object);
        window.drag(at(135.0, 185.0), at(365.0, 415.0));
        window.wait_for_selection();
        assert_eq!(window.edits().masks.len(), 1);
        assert_eq!(weights(&mut window), [255, 0, 0]);

        // Shift+click adds the other one, in the same mask, and Alt+click takes it away again.
        window.frame(vec![Event::ModifiersChanged(egui::Modifiers::SHIFT)]);
        window.click(at(650.0, 300.0));
        window.wait_for_selection();
        assert_eq!(weights(&mut window), [255, 255, 0]);
        window.frame(vec![Event::ModifiersChanged(egui::Modifiers::NONE)]);
        assert_eq!(window.edits().masks[0].parts.len(), 1);
        window.app.perform(&window.ctx.clone(), Action::Undo);
        assert_eq!(weights(&mut window), [255, 0, 0]);

        window.app.mask_tool.as_mut().unwrap().press(Wish::Subject);
        window.wait_for_selection();
        window.app.mask_tool.as_mut().unwrap().press(Wish::Background);
        window.wait_for_selection();
        assert_eq!(window.edits().masks.len(), 3);
        assert_eq!(weights(&mut window), [0, 0, 255]);

        // There is no sky, and that changes nothing.
        window.app.mask_tool.as_mut().unwrap().press(Wish::Sky);
        window.wait_for_selection();
        assert_eq!(window.edits().masks.len(), 3);
        assert!(window.app.notice.as_ref().unwrap().text.contains("no sky"));

        // Whoever goes on to something else is not disturbed.
        window.app.mask_tool.as_mut().unwrap().press(Wish::Subject);
        window.frame(vec![]);
        window.key(Key::M);
        window.wait_for_selection();
        assert_eq!(window.edits().masks.len(), 3);
    }

    #[test]
    fn spots_are_painted_changed_and_undone_with_the_mouse() {
        let Some(mut window) = Window::new("heal", 0) else { return };
        // A dark thing on a gradient.
        let at = |x: u32, y: u32| (x as f32 - 600.0).hypot(y as f32 - 400.0);
        let photo = image::RgbImage::from_fn(1200, 800, |x, y| match at(x, y) {
            away if away < 14.0 => image::Rgb([10, 10, 10]),
            _ => image::Rgb([90 + (x / 12) as u8, 120, 200 - (y / 8) as u8]),
        });
        photo.save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        let gpu = window.app.gpu.clone();
        let dark = |window: &mut Window| {
            window.frame(vec![]);
            while window.app.healing {
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
            window.frame(vec![]);
            let image = window.app.document.as_ref().unwrap().image.clone().unwrap();
            let small = gpu.render_small(&image, &Edits::default(), 1200).unwrap();
            small.pixels().filter(|px| px.0[2] < 60).count()
        };
        let thing = dark(&mut window);
        assert!(thing > 500);

        window.key(Key::H);
        window.frame(vec![]);
        let middle = window.canvas().center();
        window.key(Key::CloseBracket);
        window.key(Key::CloseBracket);
        window.key(Key::CloseBracket);
        window.click(middle);
        let spots = window.edits().spots;
        assert_eq!((spots.len(), spots[0].dabs.len(), spots[0].method), (1, 1, crate::heal::NEWEST));
        assert!(spots[0].dabs[0].iter().all(|v| (v - 0.5).abs() < 0.01), "{spots:?}");
        assert_eq!(dark(&mut window), 0);

        // It can be changed, because it is selected now.
        window.click(window.find("Clone"));
        assert_eq!(window.edits().spots[0].repair, crate::heal::Repair::Clone);
        window.app.perform(&window.ctx.clone(), Action::Undo);
        window.key(Key::OpenBracket);
        assert!(window.edits().spots[0].radius < spots[0].radius);
        window.app.perform(&window.ctx.clone(), Action::Undo);
        assert_eq!(window.edits().spots, spots);

        // Painting makes a second one, and a click on the mark of the first selects that again.
        window.drag(middle + vec2(-200.0, 100.0), middle + vec2(-100.0, 100.0));
        assert_eq!(window.edits().spots.len(), 2);
        assert!(window.edits().spots[1].dabs.len() > 10);
        window.click(middle);
        assert_eq!(window.edits().spots.len(), 2);
        window.key(Key::Delete);
        assert_eq!(window.edits().spots.len(), 1);
        assert_eq!(dark(&mut window), thing);
        window.app.perform(&window.ctx.clone(), Action::Undo);
        assert_eq!(dark(&mut window), 0);

        // The next one after an old spot was selected is new again, and the old one stays old.
        let path = window.app.document.as_ref().unwrap().path.clone();
        window.app.library.photo(&path).edits.spots.edit()[0].method = Default::default();
        window.frame(vec![]);
        window.click(middle);
        window.click(window.find("Try again"));
        window.drag(middle + vec2(-200.0, -100.0), middle + vec2(-150.0, -100.0));
        let spots = window.edits().spots;
        assert_eq!((spots[0].method, spots[0].variant), (Default::default(), 1));
        assert_eq!((spots.len(), spots[2].method), (3, crate::heal::NEWEST));

        // The first closes the selection, the second the screen.
        window.click(middle);
        window.key(Key::Escape);
        assert!(window.app.heal_tool.is_some());
        window.key(Key::Escape);
        assert!(window.app.heal_tool.is_none());
    }

    #[test]
    fn things_are_selected_by_typing_their_name() {
        let Some(mut window) = Window::new("names", 1) else { return };
        if window.app.selecting.names == Names::Impossible {
            return; // without a real graphics card it isn't offered
        }
        window.key(Key::M);
        window.frame(vec![]);
        let type_name = |window: &mut Window, name: &str| {
            window.frame(vec![Event::Text(name.into())]);
            window.key(Key::Enter);
        };
        let field = window.find("Or type what: dog, red car, hands…");
        window.click(field);
        // Z, X and M do other things outside of the field.
        window.key(Key::Z);
        type_name(&mut window, "zmx bicycle");
        let path = window.app.document.as_ref().unwrap().path.clone();
        assert_eq!(window.app.library.summary(&path).mark, Default::default());
        let masks = |window: &mut Window| window.edits().masks.len();
        if !select_ai::Model::Named.is_here() {
            window.find("Download");
            return;
        }
        window.wait_for_selection();
        assert_eq!(masks(&mut window), 0);
        // The cursor is still in the field, and asking again means it.
        window.key(Key::Enter);
        window.wait_for_selection();
        assert_eq!(masks(&mut window), 1);
        window.find("1  zmx bicycle");
    }

    /// Not a check: saves a picture of the window. LATENT_PICTURE is the photo and where to; without a
    /// photo it is the start page. LATENT_KEYS are pressed first, like C,Shift+A, and then the texts in
    /// LATENT_CLICK are clicked, like Lens;Choose another lens…. LATENT_TYPE goes into a field, and
    /// LATENT_MENU is clicked with the right button.
    /// LATENT_SIZE is the size of the window, like 1024x700.
    /// Without any of those it is the mask screen, where LATENT_SELECT is what to select with AI:
    /// Subject, Background, Sky, a box around an object on the screen, or a name in quotes. With
    /// LATENT_HEAL it is the healing screen: ways to paint, like 1,2,3,4;5,6,5,6.
    #[test]
    #[ignore]
    fn picture_of_the_window() {
        let what = std::env::var("LATENT_PICTURE").unwrap();
        let (photo, to) = what.split_once('|').unwrap();
        let Some(mut window) = Window::new("picture", 0) else { return };
        // Two of the user's own presets.
        let looks = window.folder.join("looks");
        for (name, edits) in [
            ("Evening sun", Edits { temperature: 35.0, exposure: 0.4, ..Default::default() }),
            ("Quiet black and white", Edits { black_white: true, contrast: 15.0, ..Default::default() }),
        ] {
            let preset = presets::Preset::new(name, presets::GROUP, Parts::changed(&edits), &edits);
            presets::save(&looks, &preset).unwrap();
        }
        crate::shelf::items();
        crate::shelf::update_own(&looks);
        window.app.looks = Some(looks);
        if let Ok(size) = std::env::var("LATENT_SIZE") {
            let (width, height) = size.split_once('x').unwrap();
            window.size = vec2(width.parse().unwrap(), height.parse().unwrap());
        }
        if photo.is_empty() {
            window.app.folders = vec!["D:/Photos/2026/Rome".into(), "D:/Photos/2026/Garden in May".into()];
        } else {
            let photo = PathBuf::from(photo);
            let photos = if photo.is_dir() { folder::list(&photo).photos } else { vec![photo] };
            for photo in photos {
                let to = window.folder.join(photo.file_name().unwrap());
                std::fs::copy(&photo, &to).unwrap();
                let _ = std::fs::copy(library::sidecar(&photo), library::sidecar(&to));
            }
            window.open_folder();
        }
        let [keys, clicks, typed] = ["LATENT_KEYS", "LATENT_CLICK", "LATENT_TYPE"].map(|name| std::env::var(name).ok());
        if photo.is_empty() || keys.is_some() || clicks.is_some() {
            window.settle();
            for name in keys.iter().flat_map(|keys| keys.split(',')).filter(|name| !name.is_empty()) {
                let (modifiers, name) = match name.rsplit_once('+') {
                    Some(("Shift", name)) => (Modifiers::SHIFT, name),
                    Some(("Ctrl", name)) => (CTRL, name),
                    _ => (Modifiers::NONE, name),
                };
                window.key_with(Key::from_name(name).unwrap(), modifiers);
                if std::env::var("LATENT_WAIT").is_ok() {
                    window.wait_until_ready();
                }
                while window.app.leveling.is_some() {
                    window.frame(vec![]);
                    thread::sleep(Duration::from_millis(1));
                }
            }
            for text in clicks.iter().flat_map(|clicks| clicks.split(';')).filter(|text| !text.is_empty()) {
                let at = window.reveal(text);
                window.click(at);
                window.settle();
            }
            if let Some(typed) = typed {
                window.frame(vec![Event::Text(typed)]);
            }
            for i in 0..60 {
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(if i % 10 == 0 { 100 } else { 5 }));
            }
            while window.app.browser.is_open() && crate::shelf::items_if_ready().is_none() {
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(10));
            }
            window.settle();
            use_menu(&mut window);
            window.picture().save(to).unwrap();
            return;
        }
        let heal = std::env::var("LATENT_HEAL").ok();
        window.key(if heal.is_some() { Key::H } else { Key::M });
        for way in heal.iter().flat_map(|ways| ways.split(';')).filter(|way| !way.is_empty()) {
            let ends: Vec<f32> = way.split(',').map(|v| v.parse().unwrap()).collect();
            window.drag(pos2(ends[0], ends[1]), pos2(ends[2], ends[3]));
        }
        while window.app.healing {
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(1));
        }
        for i in 0..60 {
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(if i % 10 == 0 { 100 } else { 5 }));
        }
        if let Ok(select) = std::env::var("LATENT_SELECT") {
            let tool = window.app.mask_tool.as_mut().unwrap();
            match select.as_str() {
                "Tight" => {
                    tool.select.best_with(8);
                    tool.press(Wish::Subject);
                    window.settle();
                    window.picture().save(to).unwrap();
                    return;
                }
                "Subject" => tool.press(Wish::Subject),
                "Background" => tool.press(Wish::Background),
                "Sky" => tool.press(Wish::Sky),
                name if name.starts_with('"') => {
                    tool.select.type_name(name.trim_matches('"'));
                    tool.press(Wish::Named);
                }
                ends => {
                    tool.press(Wish::Object);
                    let ends: Vec<f32> = ends.split(',').map(|v| v.parse().unwrap()).collect();
                    window.drag(pos2(ends[0], ends[1]), pos2(ends[2], ends[3]));
                }
            }
            window.wait_for_selection();
            window.frame(vec![]);
        }
        use_menu(&mut window);
        window.picture().save(to).unwrap();
    }

    /// Right-clicks the first text in `LATENT_MENU` and then clicks the others, like "1  Subject;Duplicate inverted".
    fn use_menu(window: &mut Window) {
        let Ok(texts) = std::env::var("LATENT_MENU") else { return };
        for (i, text) in texts.split(';').enumerate() {
            window.settle();
            if i == 0 { window.right_click(window.find(text)) } else { window.click(window.find_on_top(text)) }
        }
        window.settle();
    }

    #[test]
    fn clipping_is_marked_with_a_key() {
        let Some(mut window) = Window::new("clipping", 0) else { return };
        let third = |x: u32| image::Rgb([[0; 3], [120; 3], [255, 200, 90]][x as usize / 100]);
        image::RgbImage::from_fn(300, 200, |x, _| third(x)).save(window.folder.join("a.png")).unwrap();
        window.open_folder();
        let colors = |window: &mut Window| {
            window.frame(vec![]);
            let picture = window.picture();
            let middle = window.canvas().center();
            [-100.0, 0.0, 100.0].map(|x| {
                let at = middle + vec2(x, 0.0);
                <[u8; 3]>::try_from(&picture.get_pixel(at.x as u32, at.y as u32).0[..3]).unwrap()
            })
        };
        let before = colors(&mut window);
        assert_eq!(before, [[0; 3], [120; 3], [255, 200, 90]]);
        window.key(Key::J);
        let [black, middle, white] = colors(&mut window);
        assert!(black[2] > 200 && middle == [120; 3] && white[1] < 60, "{black:?} {middle:?} {white:?}");
    }

    #[test]
    fn before_and_after_are_shown_side_by_side() {
        let Some(mut window) = Window::new("split", 0) else { return };
        let gray = image::RgbImage::from_pixel(1200, 800, image::Rgb([100; 3]));
        let path = window.folder.join("a.png");
        gray.save(&path).unwrap();
        window.open_folder();
        window.app.library.photo(&path).edits.exposure = 1.0;
        let colors = |window: &mut Window| {
            window.frame(vec![]);
            let picture = window.picture();
            [200, 700, 900].map(|x| picture.get_pixel(x, 200).0[1])
        };
        let [_, _, bright] = colors(&mut window);
        assert!(bright > 120);
        window.key(Key::Y);
        assert_eq!(colors(&mut window), [100, bright, bright]);
        let middle = pos2(window.canvas().center().x, 500.0);
        window.drag(middle, pos2(800.0, 500.0));
        assert_eq!(colors(&mut window), [100, 100, bright]);
        window.key(Key::Y);
        assert_eq!(colors(&mut window), [bright; 3]);
        assert!(window.app.document.as_ref().unwrap().twin.is_none());
    }

    #[test]
    fn walls_become_upright_with_a_key() {
        let Some(mut window) = Window::new("upright", 0) else { return };
        // The camera looked up: upright lines meet 1800 pixels above the middle.
        let wall = image::RgbImage::from_fn(900, 600, |x, y| {
            let (x, y) = (x as f32 - 450.0, y as f32 - 300.0);
            // Edges about two pixels wide, like in a photo.
            let wave = (x / (1.0 + y / 1800.0) * std::f32::consts::PI / 100.0).sin() * 30.0;
            image::Rgb([(140.0 + 60.0 * wave.clamp(-1.0, 1.0)) as u8; 3])
        });
        let path = window.folder.join("wall.png");
        wall.save(&path).unwrap();
        window.open_folder();
        window.key(Key::C);
        window.key_with(Key::A, Modifiers::SHIFT);
        while window.app.leveling.is_some() {
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(1));
        }
        let crop = window.app.library.photo(&path).edits.crop;
        // Half the diagonal is 541 pixels.
        assert!((crop.perspective.vertical + 541.0 / 1800.0 / 0.5 * 100.0).abs() < 4.0, "{crop:?}");
        assert!(crop.angle.abs() < 0.1 && crop.fits([900.0, 600.0]));
        window.key(Key::Escape);
        assert_eq!(window.app.library.photo(&path).edits.crop, Crop::default());
    }

    #[test]
    fn a_lens_can_be_chosen_by_typing_its_name() {
        let Some(mut window) = Window::new("lens", 1) else { return };
        for _ in 0..20 {
            window.frame(vec![]);
        }
        let at = window.reveal("Lens");
        window.click(at);
        for _ in 0..30 {
            window.frame(vec![]);
        }
        window.click(window.find("Choose another lens…"));
        window.frame(vec![Event::Text("sigma 28-70 dg dn".into())]);
        window.frame(vec![]);
        let name = "Sigma 28-70mm F2.8 DG DN | Contemporary 021";
        window.click(window.find(name));
        for _ in 0..3 {
            window.frame(vec![]);
        }
        let path = window.app.document.as_ref().unwrap().path.clone();
        let edits = window.app.library.photo(&path).edits.clone();
        assert!(edits.lens.on && edits.lens.profile.get().starts_with(lensfun::PREFIX));
        window.find(name); // now it is what corrects the photo
        let image = window.app.document.as_ref().unwrap().image.as_ref().unwrap();
        assert!(image.lens(&edits).is_some());
    }

    #[test]
    fn a_click_in_the_history_goes_back_and_pointing_only_shows_it() {
        let Some(mut window) = Window::new("history", 1) else { return };
        window.wait_until_ready();
        for (contrast, name) in [(10.0, None), (20.0, None), (30.0, Some("Auto light"))] {
            let path = window.app.document.as_ref().unwrap().path.clone();
            let photo = window.app.library.photo(&path);
            photo.edits.contrast = contrast;
            if let Some(name) = name {
                photo.call_it(name);
            }
            window.settle();
        }
        let header = window.reveal("History");
        window.click(header);
        let at = window.reveal("Contrast +10");
        window.reveal("Auto light");
        window.frame(vec![Event::PointerMoved(at)]);
        window.settle();
        assert_eq!(window.edits().contrast, 30.0);
        window.click(window.find("Contrast +10"));
        window.settle();
        assert_eq!(window.edits().contrast, 10.0);
        window.key_with(Key::Y, Modifiers::COMMAND);
        assert_eq!(window.edits().contrast, 20.0);
        let at = window.reveal("Auto light");
        window.click(at);
        window.settle();
        assert_eq!(window.edits().contrast, 30.0);
        let at = window.reveal("At first");
        window.click(at);
        window.settle();
        assert_eq!(window.edits(), Edits::default());
    }

    #[test]
    fn a_photo_has_versions_with_their_own_edits_and_exports() {
        let Some(mut window) = Window::new("versions", 3) else { return };
        window.wait_until_ready();
        let open = |window: &Window| window.app.document.as_ref().unwrap().path.clone();
        let names = |window: &Window| window.app.strip.photos().iter().map(|path| folder::name(path)).collect::<Vec<_>>();
        let first = open(&window);
        window.app.library.photo(&first).edits.exposure = 1.0;
        window.key_with(Key::D, Modifiers::COMMAND);
        window.wait_until_ready();
        window.settle();
        let second = open(&window);
        assert_eq!(names(&window), ["0.png", "0.png (2)", "1.png", "2.png"]);
        assert_eq!((folder::name(&second), window.edits().exposure), ("0.png (2)".into(), 1.0));
        window.app.library.photo(&second).edits.exposure = -1.0;
        window.settle();
        assert_eq!(library::saved_edits(&first).unwrap().exposure, 1.0);
        assert_eq!(library::saved_edits(&second).unwrap().exposure, -1.0);
        // They are found again.
        let listed = folder::list(&window.folder).photos;
        assert_eq!(listed, window.app.strip.photos());

        image::RgbImage::from_pixel(30, 20, image::Rgb([128; 3])).save(&first).unwrap();
        let to = window.folder.join("out");
        std::fs::create_dir(&to).unwrap();
        for path in [&first, &second] {
            let edits = library::saved_edits(path).unwrap();
            let name = crate::export::free_path(&crate::export::Options::default().path(&to, path, 1), Default::default());
            crate::export::export(&window.app.gpu, &mut None, path, &edits, &name, &Default::default()).unwrap();
        }
        let light = |name: &str| {
            let image = image::open(to.join(name)).unwrap().into_rgb8();
            image.pixels().flat_map(|px| px.0).map(u64::from).sum::<u64>() / u64::from(image.width() * image.height())
        };
        let lights = (light("0.jpg"), light("0-2.jpg"));
        assert!(lights.0 > lights.1 + 20, "{lights:?}");
        // Never over the photo.
        let onto = crate::export::export(&window.app.gpu, &mut None, &second, &Edits::default(), &first, &Default::default());
        assert!(onto.is_err());

        window.key(Key::ArrowRight);
        window.settle();
        window.app.command(&window.ctx.clone(), Command::Show(Page::Version(None)));
        window.settle();
        assert_eq!(window.app.page, None, "this is no version");
        window.key(Key::ArrowLeft);
        window.wait_until_ready();
        window.app.command(&window.ctx.clone(), Command::Show(Page::Version(None)));
        window.settle();
        window.click(window.find_on_top("Delete"));
        window.settle();
        assert_eq!((names(&window).len(), open(&window)), (3, first));
        assert!(!library::sidecar(&second).exists());
    }

    #[test]
    fn photos_go_to_the_trash_and_the_next_one_opens() {
        let Some(mut window) = Window::new("trash", 6) else { return };
        window.wait_until_ready();
        window.settle();
        let open = |window: &Window| window.app.document.as_ref().map(|document| folder::name(&document.path));
        let names = |window: &Window| window.app.strip.photos().iter().map(|path| folder::name(path)).collect::<Vec<_>>();
        let wait = |window: &mut Window| {
            window.settle();
            while window.app.trashing.is_running() {
                window.frame(vec![]);
            }
            window.settle();
        };
        let all = window.app.strip.photos().to_vec();
        window.app.library.photo(&all[0]).edits.exposure = 1.0;
        window.key(Key::Delete);
        window.settle();
        window.find(&format!("Move 0.png to the {}?", system::TRASH));
        window.key(Key::Escape);
        window.settle();
        assert_eq!((window.app.page, names(&window).len()), (None, 6), "changed their mind");
        // A list from before doesn't bring it back.
        let old = (window.app.library.changes(), folder::list(&window.folder));
        window.key(Key::Delete);
        window.key(Key::Enter);
        window.app.listed(&window.ctx.clone(), &window.folder.clone(), old.0, old.1);
        wait(&mut window);
        assert_eq!((names(&window), open(&window)), (["1.png", "2.png", "3.png", "4.png", "5.png"].map(str::to_owned).into(), Some("1.png".into())));
        assert!(!all[0].exists() && !library::sidecar(&all[0]).exists());
        assert_eq!(library::saved_edits(&window.folder.join(".trash/0.png")).unwrap().exposure, 1.0, "it was saved first");

        // In the mask screen the key is for masks. It only opens once the photo is there.
        window.wait_until_ready();
        window.key(Key::M);
        window.key(Key::Delete);
        window.settle();
        assert_eq!(window.app.page, None);
        window.key(Key::Escape);

        // All that are rejected, even if the filter hides them.
        window.app.mark(&[all[2].clone(), all[5].clone()], Change::Flag(Flag::Reject));
        window.app.command(&window.ctx.clone(), Command::Trash { rejected: true });
        window.settle();
        window.click(window.find_on_top("Move"));
        wait(&mut window);
        assert_eq!((names(&window), open(&window)), (["1.png", "3.png", "4.png"].map(str::to_owned).into(), Some("1.png".into())));
        window.app.command(&window.ctx.clone(), Command::Trash { rejected: true });
        assert_eq!(window.app.page, None, "there are no more");

        // What can't be moved comes back.
        std::fs::create_dir_all(window.folder.join(".trash/3.png/full")).unwrap();
        window.app.selected = [all[3].clone(), all[4].clone()].into();
        window.key(Key::Delete);
        window.key(Key::Enter);
        wait(&mut window);
        while names(&window).len() < 2 {
            window.frame(vec![]); // it lists the folder in the background
        }
        assert_eq!(names(&window), ["1.png", "3.png"]);
        assert!(window.app.notice.as_ref().is_some_and(|notice| notice.is_error && notice.text.starts_with("3.png")));

        // Without photos there is only the start page.
        std::fs::remove_dir(window.folder.join(".trash/3.png/full")).unwrap();
        std::fs::remove_dir(window.folder.join(".trash/3.png")).unwrap();
        window.key_with(Key::A, Modifiers::COMMAND);
        window.key(Key::Delete);
        window.key(Key::Enter);
        wait(&mut window);
        assert_eq!((names(&window).len(), open(&window)), (0, None));
        window.find("Open folder…");
    }

    #[test]
    fn what_is_changed_changes_in_all_selected_photos() {
        let Some(mut window) = Window::new("edit-together", 5) else { return };
        window.open();
        window.wait_until_ready();
        window.settle();
        let all = window.app.strip.photos().to_vec();
        let open = window.app.document.as_ref().unwrap().path.clone();
        let others: Vec<PathBuf> = all.iter().filter(|path| **path != open).cloned().collect();
        let own = Edits { contrast: 20.0, crop: Crop { angle: 3.0, ..Default::default() }, ..Default::default() };
        window.app.library.photo(&others[0]).edits = own.clone();
        window.app.library.photo(&others[0]).commit(&others[0]).unwrap();
        let mut selected = others[..others.len() - 1].to_vec();
        selected.push(open.clone());
        let left = others.last().unwrap().clone();
        window.app.selected = selected.iter().cloned().collect();
        window.settle();
        let text = format!("Change all {} selected photos", selected.len());
        window.find(&text);

        let now = window.edits();
        window.app.library.photo(&open).edits = Edits { exposure: 1.0, crop: own.crop.turned(true), ..now };
        window.settle();
        assert_eq!(window.app.library.photo(&others[0]).edits, Edits { exposure: 1.0, ..own.clone() });
        assert_eq!(window.app.library.photo(&others[1]).edits, Edits { exposure: 1.0, ..Default::default() });
        assert_eq!(window.app.library.photo(&left).edits, Edits::default());

        // Only this one from now on.
        window.click(window.find(&text));
        window.settle();
        assert!(!window.app.together);
        window.app.library.photo(&open).edits.exposure = 2.0;
        window.settle();
        assert_eq!(window.app.library.photo(&others[1]).edits.exposure, 1.0);
        window.key_with(Key::Z, Modifiers::COMMAND);
        assert_eq!(window.app.library.photo(&others[1]).edits.exposure, 1.0, "that wasn't changed with it");
        window.key_with(Key::Z, Modifiers::COMMAND);
        assert_eq!(window.app.library.photo(&others[1]).edits, Edits::default());
        assert_eq!(window.app.library.photo(&others[0]).edits, own);
        assert_eq!(window.app.notice.as_ref().unwrap().text, format!("Undone in {} photos", selected.len()));
        window.key_with(Key::Y, Modifiers::COMMAND);
        assert_eq!(window.app.library.photo(&others[1]).edits.exposure, 1.0);

        window.click(window.find(&text));
        window.settle();
        window.key_with(Key::R, Modifiers::COMMAND | Modifiers::SHIFT);
        window.settle();
        assert_eq!(window.edits(), Edits::default());
        let expected = Edits { crop: own.crop, ..Default::default() };
        assert_eq!(window.app.library.photo(&others[0]).edits, expected, "its crop is its own");
    }

    #[test]
    fn the_settings_of_a_photo_become_a_preset_for_others() {
        let Some(mut window) = Window::new("own-presets", 3) else { return };
        let _alone = OWN_PRESETS.lock().unwrap_or_else(|e| e.into_inner());
        let photo = |window: &Window| window.app.document.as_ref().unwrap().path.clone();
        assert_eq!(window.open(), 0);
        crate::shelf::items();
        let looks = window.folder.join("looks");
        window.app.looks = Some(looks.clone());
        let save = Modifiers::COMMAND | Modifiers::SHIFT;
        let first = photo(&window);
        window.app.library.photo(&first).edits = Edits { exposure: 1.5, saturation: 30.0, ..Default::default() };
        window.settle();
        window.key_with(Key::N, save);
        window.settle();
        window.key(Key::Enter);
        assert!(window.app.page.is_some(), "it has no name yet");
        window.frame(vec![Event::Text("Evening".into())]);
        window.click(window.find_on_top("Color") + vec2(-25.0, 0.0));
        window.settle();
        window.click(window.find_on_top("Save"));
        window.settle();
        assert_eq!(window.app.page, None);
        assert_eq!(window.app.notice.as_ref().unwrap().text, "Saved as Evening");

        window.key(Key::ArrowRight);
        window.wait_until_ready();
        window.settle();
        let second = photo(&window);
        assert_ne!(first, second);
        window.app.library.photo(&second).edits.vibrance = 12.0;
        window.app.switch(&window.ctx.clone(), Tool::Presets);
        window.settle();
        // The list shows the group of the new one already.
        window.click(window.find("Evening"));
        window.settle();
        assert_eq!(window.edits(), Edits { exposure: 1.5, vibrance: 12.0, ..Default::default() });

        // It gets what this photo has now.
        window.app.library.photo(&second).edits.exposure = 0.5;
        window.settle();
        let menu = |window: &mut Window, entry: &str| {
            window.right_click(window.find("Evening"));
            window.settle();
            window.click(window.find_on_top(entry));
            window.settle();
        };
        menu(&mut window, "Update with these settings…");
        window.click(window.find_on_top("Replace"));
        window.settle();
        let saved = presets::all(&looks);
        assert_eq!(saved.len(), 1);
        let mut edits = Edits { saturation: 7.0, ..Default::default() };
        saved[0].1.apply(&mut edits);
        assert_eq!(edits, Edits { exposure: 0.5, saturation: 7.0, ..Default::default() });

        menu(&mut window, "Delete…");
        window.key(Key::Escape);
        assert!(window.app.page.is_none() && window.app.browser.is_open(), "only the dialog closes");
        window.settle();
        menu(&mut window, "Delete…");
        window.key(Key::Enter);
        window.settle();
        assert!(presets::all(&looks).is_empty() && window.try_find("Evening").is_none());
        assert_eq!(window.edits().exposure, 0.5, "the photo stays as it is");
    }

    #[test]
    fn films_are_chosen_from_their_list() {
        let Some(mut window) = Window::new("films", 1) else { return };
        window.open();
        window.wait_until_ready();
        window.app.switch(&window.ctx.clone(), Tool::Presets);
        window.settle();
        window.click(window.find("Film"));
        window.settle();
        for (name, key) in [("Kodak Portra 160", "film:kodak_portra_160"), ("Kodak Portra 400", "film:kodak_portra_400")] {
            window.click(window.find(name));
            window.settle();
            assert_eq!(window.edits().style.profile.get(), key);
        }
        // What was set stays for the next film, and only negatives can be exposed in another way.
        let open = window.app.document.as_ref().unwrap().path.clone();
        window.app.library.photo(&open).edits.style.film.grain = 30.0;
        window.settle();
        assert!(window.try_find("Film exposure").is_some());
        window.click(window.find("Kodak Portra 800"));
        window.settle();
        assert_eq!(window.edits().style.film.grain, 30.0);
        window.app.library.photo(&open).edits.style.profile = Name::new("film:fujifilm_velvia_100");
        window.settle();
        assert!(window.try_find("Film exposure").is_none() && window.try_find("Film grain").is_some());
        // Half of it, and then back to none.
        window.app.library.photo(&open).edits.style.amount = 50.0;
        window.settle();
        assert_eq!(window.edits().style.amount, 50.0, "the list leaves it alone");
        window.click(window.find("No film"));
        window.settle();
        assert_eq!(window.edits(), Edits::default());
        // The button of the panel leads back to the films, if one is chosen.
        window.click(window.find("Kodak Portra 400"));
        window.settle();
        window.key(Key::Escape);
        window.settle();
        assert!(!window.app.browser.is_open());
        window.click(window.find("Kodak Portra 400"));
        window.settle();
        assert!(window.try_find("Kodak Portra 800").is_some());
    }

    #[test]
    fn another_preset_takes_the_place_of_the_one_before_in_all_selected_photos() {
        let Some(mut window) = Window::new("presets-together", 3) else { return };
        let _alone = OWN_PRESETS.lock().unwrap_or_else(|e| e.into_inner());
        crate::shelf::items();
        let looks = window.folder.join("looks");
        for (name, edits) in [
            ("Brighter", Edits { exposure: 1.0, ..Default::default() }),
            ("Colorful", Edits { saturation: 40.0, ..Default::default() }),
        ] {
            let mut dialog = presets::Dialog::save(&looks, &edits, "Mine");
            dialog.name = name.into();
            dialog.finish(&looks).unwrap();
        }
        shelf::update_own(&looks);
        window.open();
        window.wait_until_ready();
        window.key_with(Key::A, Modifiers::COMMAND);
        let open = window.app.document.as_ref().unwrap().path.clone();
        let other = window.app.strip.photos().iter().find(|path| **path != open).unwrap().clone();
        let own = Edits { clarity: 10.0, ..Default::default() };
        window.app.library.photo(&other).edits = own.clone();
        window.app.library.photo(&other).commit(&other).unwrap();
        window.app.switch(&window.ctx.clone(), Tool::Presets);
        window.settle();
        window.click(window.find("Mine"));
        window.settle();
        for (name, exposure, saturation) in [("Brighter", 1.0, 0.0), ("Colorful", 0.0, 40.0), ("Brighter", 1.0, 0.0)] {
            window.click(window.find(name));
            window.settle();
            assert_eq!(window.edits(), Edits { exposure, saturation, ..Default::default() });
            assert_eq!(window.app.library.photo(&other).edits, Edits { exposure, saturation, ..own.clone() }, "{name}");
        }
        // Half of it, for all of them.
        window.app.library.photo(&open).edits = window.app.browser.with_amount(50.0);
        window.settle();
        assert_eq!(window.edits().exposure, 0.5);
        assert_eq!(window.app.library.photo(&other).edits, Edits { exposure: 0.5, ..own.clone() });
        // Something of its own stays, and the next preset comes on top.
        window.app.library.photo(&other).edits.texture = 5.0;
        window.app.library.photo(&other).commit(&other).unwrap();
        window.click(window.find("Colorful"));
        window.settle();
        let expected = Edits { exposure: 0.5, texture: 5.0, saturation: 40.0, ..own };
        assert_eq!(window.app.library.photo(&other).edits, expected);
    }

    #[test]
    fn one_kind_is_pasted_to_100_photos_and_nothing_else_changes() {
        use crate::parts::tests::everything;
        let Some(mut window) = Window::new("parts", 0) else { return };
        let photo = |window: &Window, i: usize| window.folder.join(format!("{i}.png"));
        let mut before = Library::default();
        for i in 0..=100 {
            let path = photo(&window, i);
            image::RgbImage::new(30, 20).save(&path).unwrap();
            if i > 0 {
                before.photo(&path).edits = everything(i - 1);
                before.photo(&path).commit(&path).unwrap();
            }
        }
        window.open_folder();
        window.settle();
        assert_eq!(window.open(), 0);
        window.key_with(Key::V, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(window.app.page.is_none(), "nothing is copied yet");
        assert!(window.app.notice.take().unwrap().text.starts_with("Copy the settings"));

        let mut copied = Edits { exposure: 1.5, saturation: 30.0, contrast: 9.0, ..Default::default() };
        copied.mixer.hue[2] = 12.0;
        copied.grading.shadows.saturation = 8.0;
        copied.crop.rect = [0.0, 0.0, 0.5, 0.5];
        let first = photo(&window, 0);
        window.app.library.photo(&first).edits = copied.clone();
        window.frame(vec![Event::Copy]);
        window.key_with(Key::A, Modifiers::COMMAND);
        let settings = window.folder.join("preferences.json");
        window.app.kept = Kept::load_from(Some(settings.clone()));
        window.key_with(Key::V, Modifiers::COMMAND | Modifiers::SHIFT);
        window.settle();
        window.find("Paste to 101 photos");
        window.click(window.find("None"));
        window.settle();
        window.key(Key::Enter);
        assert!(window.app.page.is_some(), "there is nothing to paste");
        // Not the title in the side panel.
        window.click(window.find("White balance") + vec2(-25.0, 25.0));
        window.settle();
        assert_eq!(window.app.page, Some(Page::Paste(Parts::only(&[Part::Color]))));
        window.key(Key::Enter);
        window.settle();
        assert_eq!(window.app.page, None);
        assert_eq!(window.app.notice.as_ref().unwrap().text, "Pasted color to 101 photos");
        assert_eq!(Kept::load_from(Some(settings)).get().paste, Parts::only(&[Part::Color]));

        for i in 1..=100 {
            let path = photo(&window, i);
            let expected = Edits {
                vibrance: copied.vibrance,
                saturation: copied.saturation,
                black_white: copied.black_white,
                gray_mixer: copied.gray_mixer,
                mixer: copied.mixer,
                grading: copied.grading,
                point_colors: copied.point_colors.clone(),
                calibration: copied.calibration,
                ..everything(i - 1)
            };
            assert_eq!(library::saved_edits(&path).unwrap(), expected, "{i}");
            window.app.library.photo(&path).undo(&path).unwrap();
            assert_eq!(library::saved_edits(&path).unwrap(), everything(i - 1), "{i}");
        }
        assert_eq!(library::saved_edits(&first).unwrap(), copied);
    }

    #[test]
    fn ctrl_v_pastes_the_same_kinds_again_and_tells_what_was_not_saved() {
        let Some(mut window) = Window::new("parts-again", 3) else { return };
        window.settle();
        let photo = |i: usize| window.folder.join(format!("{i}.png"));
        let [first, second, third] = [0, 1, 2].map(photo);
        let crop = Crop { rect: [0.0, 0.0, 0.5, 0.5], ..Default::default() };
        window.app.library.photo(&first).edits = Edits { exposure: 1.0, saturation: 5.0, crop, ..Default::default() };
        window.frame(vec![Event::Copy]);
        let paste = |window: &mut Window| {
            window.frame(vec![Event::Paste("x".into())]);
            let notice = window.app.notice.take().unwrap();
            (notice.text, notice.is_error)
        };
        window.key(Key::ArrowRight);
        window.wait_until_ready();
        // Canceling leaves the choice as it was.
        window.key_with(Key::V, Modifiers::COMMAND | Modifiers::SHIFT);
        window.settle();
        window.find("Paste to this photo");
        window.click(window.find("All"));
        window.settle();
        window.key(Key::Escape);
        assert_eq!((window.app.page, window.app.parts), (None, Parts::default()));
        assert_eq!(window.edits(), Edits::default());

        // The usual parts leave the crop alone.
        window.key_with(Key::A, Modifiers::COMMAND);
        assert_eq!(paste(&mut window), ("Pasted to 3 photos".into(), false));
        let usual = Edits { exposure: 1.0, saturation: 5.0, ..Default::default() };
        assert_eq!(library::saved_edits(&third).unwrap(), usual);

        // Esc in the crop screen doesn't bring the old crop back.
        window.app.parts = Parts::only(&[Part::Crop]);
        window.key(Key::C);
        assert_eq!(paste(&mut window).0, "Pasted crop and perspective to 3 photos");
        assert!(window.app.crop_tool.is_none());
        assert_eq!(library::saved_edits(&second).unwrap(), Edits { crop, ..usual.clone() });

        // A folder in the place of the file.
        window.app.parts = Parts::only(&[Part::Light]);
        window.app.copied.as_mut().unwrap().exposure = 2.0;
        std::fs::remove_file(library::sidecar(&third)).unwrap();
        std::fs::create_dir(library::sidecar(&third)).unwrap();
        let (text, is_error) = paste(&mut window);
        assert!(is_error && text.contains("2.png"), "{text}");
        assert_eq!(library::saved_edits(&second).unwrap(), Edits { exposure: 2.0, crop, ..usual });
        assert!(window.app.library.has_unsaved());
        std::fs::remove_dir(library::sidecar(&third)).unwrap();
        window.app.library.save_again(Duration::ZERO).unwrap();
        assert_eq!(library::saved_edits(&third).unwrap().exposure, 2.0);
    }

    #[test]
    fn export_options_are_in_a_dialog_and_follow_the_format() {
        use crate::export::{Format, Sharpening};
        let Some(mut window) = Window::new("export", 1) else { return };
        window.settle();
        window.app.options.long_edge = Some(1080);
        window.key_with(Key::E, Modifiers::COMMAND);
        window.settle();
        for text in ["Limit file size", "Off", "Strong"] {
            window.click(window.find(text));
            window.settle();
        }
        assert_eq!(window.app.options.max_kb, Some(1000));
        window.click(window.find("1 MB"));
        window.key_with(Key::A, Modifiers::COMMAND);
        window.frame(vec![Event::Text("15MB".into())]);
        window.key(Key::Enter);
        window.settle();
        assert_eq!(window.app.options.max_kb, Some(15_000));
        window.find("15 MB");
        assert_eq!(window.app.options.sharpening, Sharpening::Strong);
        for text in ["Export this photo", "At most", "TIFF", "Strong", "1080 px long side", "Save as…"] {
            window.find(text);
        }
        window.click(window.find("TIFF"));
        window.settle();
        assert_eq!(window.app.options.format, Format::Tiff);
        assert!(window.try_find("Limit file size").is_none(), "only JPEGs have a limit");
        // Keys are for the dialog as long as it is there.
        window.key(Key::C);
        assert!(window.app.crop_tool.is_none());
        window.key(Key::Escape);
        window.settle();
        assert!(window.app.page.is_none() && window.try_find("TIFF").is_none());
    }

    #[test]
    fn export_presets_are_saved_chosen_and_deleted() {
        let Some(mut window) = Window::new("export-presets", 1) else { return };
        window.app.options.quality = 77;
        window.key_with(Key::E, Modifiers::COMMAND);
        window.settle();
        // The name of the files, with a word for the number.
        window.click(window.find("Like the photo"));
        window.frame(vec![Event::Text("Anna".into())]);
        window.settle();
        window.click(window.find("Number"));
        window.settle();
        assert_eq!(window.app.options.name, "Anna {number}");
        window.find("For example Anna 001.jpg");
        window.click(window.find("Save…"));
        window.settle();
        window.frame(vec![Event::Text("Album".into())]);
        window.key(Key::Enter);
        window.settle();
        // Enter only ended the typing, and the preset is chosen now.
        assert!(window.app.page.is_some());
        assert_eq!(window.app.exports.len(), 4);
        window.click(window.find("Album"));
        window.settle();
        window.click(window.find("For the web"));
        window.settle();
        assert_eq!((window.app.options.long_edge, &*window.app.options.name), (Some(2048), ""));
        window.click(window.find("For the web"));
        window.settle();
        window.click(window.find("Album"));
        window.settle();
        assert_eq!((window.app.options.quality, &*window.app.options.name), (77, "Anna {number}"));
        window.click(window.find("Delete"));
        window.settle();
        assert_eq!(window.app.exports, export::Preset::usual());
        assert_eq!(window.app.options.quality, 77);
    }

    /// Everything after the question where to, which needs a real window.
    fn export_to(window: &mut Window, to: &Path) {
        let app = &mut window.app;
        let photos: Vec<_> = app.targets().into_iter().map(|path| (path, None)).collect();
        app.export = Some(batch::Progress::new(photos.len()));
        let (gpu, tx, options) = (app.gpu.clone(), app.tx.clone(), app.options.clone());
        let (stop, to) = (app.export.as_ref().unwrap().stop.clone(), to.to_owned());
        thread::spawn(move || {
            let send = |message| tx.send(message).unwrap();
            send(Message::ExportStarted);
            batch::export(&gpu, &photos, &To::Folder(to.clone()), &options, &stop, &|result| {
                send(Message::Exported(result));
                thread::sleep(Duration::from_millis(60));
            });
            send(Message::ExportFinished(Some(to)));
        });
    }

    #[test]
    fn several_exposures_become_one_photo() {
        let Some(mut window) = Window::new("merge", 1) else { return };
        let files = merge::tests::bracket(&window.folder).0;
        window.app.command(&window.ctx.clone(), Command::MergeHdr);
        window.settle();
        assert!(window.app.export.is_none() && window.app.notice.as_ref().unwrap().text.contains("Select 2 to 9"));
        window.open_folder();
        let wait = |window: &mut Window| {
            let start = Instant::now();
            while window.app.export.is_some() || !window.app.document.as_ref().unwrap().is_ready() {
                assert!(start.elapsed().as_secs() < 60);
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
        };
        let merge = |window: &mut Window| {
            window.click(window.find("Photo"));
            window.settle();
            window.click(window.find("Merge 3 photos to HDR"));
        };

        window.app.selected = files.iter().cloned().collect();
        merge(&mut window);
        window.frame(vec![]);
        // The open photo isn't one of them, so it stays.
        let open = window.app.document.as_ref().unwrap().path.clone();
        wait(&mut window);
        assert_eq!(window.app.document.as_ref().unwrap().path, open);
        let made = window.folder.join("a-HDR.dng");
        assert!(window.app.strip.photos().contains(&made));
        assert!(library::saved_edits(&made).unwrap().highlights < 0.0);

        window.app.go_to(&window.ctx.clone(), files[1].clone());
        window.app.selected = files.iter().cloned().collect();
        merge(&mut window);
        wait(&mut window);
        window.settle();
        let document = window.app.document.as_ref().unwrap();
        assert_eq!(document.name, "a-HDR-2.dng");
        assert!(document.image.as_ref().unwrap().camera().get().contains("ILCE-7M4"));
        assert!(window.app.library.photo(&window.folder.join("a-HDR-2.dng")).can_undo());
        assert!(window.app.notice.as_ref().unwrap().text.starts_with("Merged 3 photos to a-HDR-2.dng"));
        if let Some(to) = std::env::var_os("LATENT_PICTURES") {
            window.picture().save(Path::new(&to).join("merged.png")).unwrap();
        }

        // Pictures aren't raws.
        window.app.selected = [open, files[0].clone()].into();
        window.app.command(&window.ctx.clone(), Command::MergeHdr);
        wait(&mut window);
        let notice = window.app.notice.as_ref().unwrap();
        assert!(notice.is_error && notice.text.contains("0.png isn't a raw photo"), "{}", notice.text);
    }

    #[test]
    fn photos_next_to_each_other_become_a_panorama() {
        let Some(mut window) = Window::new("panorama", 1) else { return };
        window.app.command(&window.ctx.clone(), Command::Show(Page::Panorama));
        window.settle();
        assert!(window.app.page.is_none() && window.app.notice.as_ref().unwrap().text.contains("Select 2 to 20"));
        let files = panorama::tests::row(&window.folder).0;
        window.open_folder();
        window.app.go_to(&window.ctx.clone(), files[1].clone());
        window.app.selected = files.iter().cloned().collect();
        window.settle();
        window.click(window.find("Photo"));
        window.settle();
        window.click(window.find("Merge 3 photos to a panorama…"));
        window.settle();
        if let Some(to) = std::env::var_os("LATENT_PICTURES") {
            window.picture().save(Path::new(&to).join("panorama-ask.png")).unwrap();
        }
        window.click(window.find("Sphere"));
        window.settle();
        assert_eq!(window.app.shape, Some(crate::stitch::Shape::Sphere));
        window.click(window.find("Merge"));
        let start = Instant::now();
        window.frame(vec![]);
        assert!(window.app.page.is_none() && window.app.export.is_some());
        while window.app.export.is_some() || !window.app.document.as_ref().unwrap().is_ready() {
            assert!(start.elapsed().as_secs() < 60);
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(1));
        }
        window.settle();
        let document = window.app.document.as_ref().unwrap();
        assert_eq!(document.name, "a-Panorama.dng");
        assert!(window.app.notice.as_ref().unwrap().text.starts_with("Merged 3 photos to a-Panorama.dng"));
        let made = window.folder.join("a-Panorama.dng");
        assert_ne!(library::saved_edits(&made).unwrap().crop, Crop::default(), "without empty corners");
        assert!(window.app.library.photo(&made).can_undo());
        if let Some(to) = std::env::var_os("LATENT_PICTURES") {
            window.picture().save(Path::new(&to).join("panorama.png")).unwrap();
        }
    }

    #[test]
    fn an_export_can_be_stopped_and_shows_what_failed() {
        let Some(mut window) = Window::new("batch", 30) else { return };
        let to = window.folder.join("to");
        std::fs::create_dir(&to).unwrap();
        window.app.selected = window.app.strip.shown().cloned().collect();
        let until = |window: &mut Window, is: &dyn Fn(&Window) -> bool| {
            let start = Instant::now();
            while !is(window) {
                assert!(start.elapsed().as_secs() < 20);
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
        };
        let closes = |window: &Window| {
            let mut all = window.output.viewport_output.values();
            all.any(|viewport| viewport.commands.contains(&egui::ViewportCommand::Close))
        };

        export_to(&mut window, &to);
        until(&mut window, &|window| window.app.export.as_ref().is_some_and(|export| export.done >= 2));
        window.settle();
        window.click(window.find("×"));
        until(&mut window, &|window| window.app.export.is_none());
        let saved = std::fs::read_dir(&to).unwrap().count();
        assert!((2..29).contains(&saved), "{saved}");
        let notice = window.app.notice.take().unwrap();
        assert!(notice.text.starts_with(&format!("Stopped. Saved {saved} of 30 photos in ")), "{}", notice.text);
        assert!(!notice.is_error && !closes(&window));

        // Someone who wants to leave hears about what is missing first.
        std::fs::write(window.folder.join("4.png"), b"broken").unwrap();
        export_to(&mut window, &to);
        window.app.closing = true;
        until(&mut window, &|window| window.app.export.is_none());
        assert!(!closes(&window) && !window.app.closing);
        window.settle();
        window.find("Saved 29 of 30 photos, 1 failed");
        window.click(window.find("Show"));
        window.settle();
        window.find("1 photo couldn’t be exported");
        window.find("4.png");
        // Keys are for the list as long as it is there.
        window.key(Key::C);
        assert!(window.app.crop_tool.is_none());
        window.key(Key::Escape);
        window.settle();
        assert!(window.app.exported.is_none() && window.try_find("4.png").is_none());

        // After stopping, it closes in any case.
        export_to(&mut window, &to);
        window.app.closing = true;
        until(&mut window, &|window| window.app.export.as_ref().is_some_and(|export| export.done > 0));
        window.app.export.as_ref().unwrap().stop.store(true, Ordering::Relaxed);
        until(&mut window, &closes);
        assert!(window.app.export.is_none());
    }

    #[test]
    fn menus_open_and_do_what_they_say() {
        let Some(mut window) = Window::new("menus", 2) else { return };
        window.settle();
        let choose = |window: &mut Window, menu: &str, entry: &str| {
            window.click(window.find(menu));
            window.settle();
            window.click(window.find(entry));
            window.settle();
        };
        let path = window.app.document.as_ref().unwrap().path.clone();
        choose(&mut window, "Photo", "Pick");
        assert_eq!(window.app.library.summary(&path).mark.flag, Flag::Pick);
        assert!(window.try_find("Reject").is_none(), "the menu is closed");
        choose(&mut window, "Photo", "Next photo");
        assert_eq!(window.open(), 1);
        window.wait_until_ready();
        choose(&mut window, "Photo", "Turn right");
        let turned = window.edits();
        assert_ne!(turned.crop, Crop::default());
        choose(&mut window, "Edit", "Undo");
        assert_eq!(window.edits(), Edits::default());
        choose(&mut window, "Edit", "Redo");
        assert_eq!(window.edits(), turned);
        choose(&mut window, "Edit", "Reset all settings");
        assert_eq!(window.edits(), Edits::default());
        // There is nothing to undo on the other photo, so this does nothing.
        window.key(Key::ArrowLeft);
        window.wait_until_ready();
        choose(&mut window, "Edit", "Undo");
        assert_eq!(window.edits(), Edits::default());
        window.key(Key::Escape);
        for (entry, page) in [
            ("Keyboard shortcuts", Page::Shortcuts),
            ("What’s new", Page::News),
            ("About Latent", Page::About),
        ] {
            choose(&mut window, "Help", entry);
            assert_eq!(window.app.page, Some(page));
            window.click(window.find("×"));
            window.settle();
            assert_eq!(window.app.page, None);
        }
    }

    #[test]
    fn one_tool_is_open_at_a_time() {
        let Some(mut window) = Window::new("tools", 1) else { return };
        window.settle();
        for (name, tool) in [
            ("Crop", Tool::Crop),
            ("Heal", Tool::Heal),
            ("Masks", Tool::Masks),
            ("Presets", Tool::Presets),
            ("Crop", Tool::Crop),
            ("Edit", Tool::Edit),
        ] {
            let at = window.find(name);
            // The menu has an entry of the same name.
            let at = if name == "Edit" { window.find("Crop") - vec2(56.0, 0.0) } else { at };
            window.click(at);
            window.settle();
            assert_eq!(window.app.tool(), tool);
            let open = [window.app.crop_tool.is_some(), window.app.heal_tool.is_some()];
            let open = [open[0], open[1], window.app.mask_tool.is_some(), window.app.browser.is_open()];
            assert_eq!(open.iter().filter(|open| **open).count(), usize::from(tool != Tool::Edit), "{name}");
            assert_eq!(window.try_find("Done").is_some(), tool != Tool::Edit, "{name}");
        }
        for key in [Key::C, Key::H, Key::M, Key::P] {
            window.key(key);
            window.settle();
            window.click(window.find("Done"));
            window.settle();
            assert_eq!(window.app.tool(), Tool::Edit, "{key:?}");
        }
    }

    #[test]
    fn f11_leaves_only_the_photo() {
        let Some(mut window) = Window::new("full", 1) else { return };
        window.settle();
        window.key(Key::F11);
        for key in [Key::A, Key::G, Key::C] {
            window.key(key);
            assert!(window.app.tool() == Tool::Edit && !window.app.grid && window.app.full_screen);
        }
        window.settle();
        assert!(window.try_find("File").is_none() && window.try_find("Light").is_none());
        assert_eq!(window.canvas().size(), Window::SIZE);
        window.key(Key::M);
        assert!(window.app.mask_tool.is_none(), "nobody could see it");
        window.key(Key::Escape);
        window.settle();
        window.find("File");
    }

    #[test]
    fn a_section_is_reset_on_its_own() {
        let Some(mut window) = Window::new("reset", 1) else { return };
        window.settle();
        let path = window.app.document.as_ref().unwrap().path.clone();
        let edits = &mut window.app.library.photo(&path).edits;
        (edits.exposure, edits.shadows, edits.saturation) = (1.0, 20.0, 30.0);
        window.settle();
        // The sign is on the left of the button.
        let auto = window.find("Auto");
        window.click(auto - vec2(36.0, 0.0));
        window.settle();
        let edits = window.edits();
        assert_eq!((edits.exposure, edits.shadows, edits.saturation), (0.0, 0.0, 30.0));
    }

    #[test]
    fn the_start_page_opens_folders_from_before() {
        let Some(mut window) = Window::new("start", 0) else { return };
        image::RgbImage::new(30, 20).save(window.folder.join("a.png")).unwrap();
        window.frame(vec![]);
        window.find("Open a folder of photos");
        assert!(window.try_find("Recent folders").is_none());
        window.app.folders = vec![window.folder.clone()];
        window.settle();
        let name = window.folder.file_name().unwrap().to_string_lossy().into_owned();
        window.click(window.find(&name));
        window.settle();
        assert_eq!(window.app.document.as_ref().unwrap().name, "a.png");
        assert!(window.try_find("Open a folder of photos").is_none());
        // Keys and menus that need a photo are fine without one.
        let Some(mut window) = Window::new("empty", 0) else { return };
        for key in [Key::C, Key::H, Key::M, Key::P, Key::J, Key::Y, Key::W, Key::A, Key::Space, Key::Num3] {
            window.key(key);
        }
        for key in [Key::E, Key::Z, Key::A, Key::OpenBracket] {
            window.key_with(key, Modifiers::COMMAND);
        }
        window.settle();
        window.find("Open a folder of photos");
    }

    #[test]
    fn all_photos_are_looked_through_and_rated_in_the_grid() {
        let Some(mut window) = Window::new("grid", 285) else { return };
        window.key(Key::G);
        window.settle();
        assert!(window.app.grid && window.try_find("Light").is_none());
        window.find("1 of 285");
        let columns = window.app.strip.row(&window.folder.join("0.png"), true).unwrap().clone();
        let columns: usize = columns.file_stem().unwrap().to_str().unwrap().parse().unwrap();
        assert!((5..=8).contains(&columns), "{columns}");
        window.key(Key::ArrowDown);
        window.key(Key::ArrowDown);
        window.key(Key::ArrowRight);
        assert_eq!(window.open(), 2 * columns + 1);
        window.key(Key::ArrowUp);
        window.key(Key::Num4);
        window.key(Key::Z);
        let rated = window.folder.join(format!("{}.png", columns + 1));
        let mark = window.app.library.summary(&rated).mark;
        assert_eq!((mark.rating, mark.flag), (4, Flag::Pick));
        // Tools that can't be seen stay closed, and nothing is changed by accident.
        for key in [Key::C, Key::M, Key::H, Key::P, Key::W, Key::A, Key::Y] {
            window.key(key);
        }
        window.key_with(Key::OpenBracket, Modifiers::COMMAND);
        window.key_with(Key::R, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(window.app.tool() == Tool::Edit && window.app.grid && window.app.split.is_none());
        assert_eq!(window.edits(), Edits::default());

        // The last photo is scrolled into view. A click chooses, a second one shows it large.
        window.key(Key::End);
        window.settle();
        assert_eq!(window.open(), 284);
        window.key(Key::ArrowDown);
        window.key(Key::ArrowRight);
        assert_eq!(window.open(), 284);
        let other = window.find("280.png");
        window.click(other - vec2(0.0, 60.0));
        assert_eq!(window.open(), 280);
        assert!(window.app.grid);
        window.shift_click(window.find("282.png") - vec2(0.0, 60.0));
        assert_eq!(window.app.selected.len(), 3);
        window.key(Key::Num2);
        assert_eq!(window.app.library.summary(&window.folder.join("281.png")).mark.rating, 2);
        window.key(Key::Escape);
        assert!(window.app.selected.is_empty() && window.app.grid);
        let place = window.find("279.png") - vec2(0.0, 60.0);
        for pressed in [true, false, true, false] {
            window.button(place, pressed);
        }
        assert!(!window.app.grid);
        window.wait_until_ready();
        assert_eq!(window.open(), 279);
        assert!(window.app.document.as_ref().unwrap().zoom.is_none());

        // Space and G go back and forth, too, and the filter applies.
        window.key(Key::G);
        window.key(Key::Space);
        assert!(!window.app.grid && window.app.document.as_ref().unwrap().zoom.is_none());
    }

    #[test]
    fn settings_are_pasted_and_undone_in_the_grid() {
        let Some(mut window) = Window::new("gridpaste", 6) else { return };
        let photo = |window: &Window, i: usize| window.folder.join(format!("{i}.png"));
        let exposures = |window: &mut Window| {
            (0..6).map(|i| library::saved_edits(&photo(window, i)).unwrap().exposure).collect::<Vec<_>>()
        };
        let first = photo(&window, 0);
        window.app.library.photo(&first).edits.exposure = 1.0;
        window.frame(vec![]);
        window.key(Key::G);
        window.frame(vec![Event::Copy]);
        window.settle();
        window.key(Key::ArrowRight);
        window.shift_click(window.find("3.png") - vec2(0.0, 60.0));
        window.frame(vec![Event::Paste("anything".into())]);
        assert_eq!(exposures(&mut window), [1.0, 1.0, 1.0, 1.0, 0.0, 0.0]);
        // Undo is for the photo with the frame, which hasn't been loaded, and those that were changed with it.
        window.key_with(Key::Z, Modifiers::COMMAND);
        assert_eq!(exposures(&mut window), [1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(window.app.grid);
    }

    #[test]
    fn photos_are_only_loaded_from_the_grid_after_a_moment() {
        let Some(mut window) = Window::new("rest", 40) else { return };
        window.key(Key::G);
        for _ in 0..10 {
            window.key(Key::ArrowRight);
        }
        assert!(window.app.unloaded.is_some() && window.app.document.as_ref().unwrap().image.is_none());
        window.app.unloaded = Some(Instant::now() - REST);
        window.wait_until_ready();
        assert!(window.app.grid);
        assert_eq!(window.open(), 10);
    }

    #[test]
    fn new_photos_show_up_while_browsing_without_listing_the_folder_each_time() {
        let Some(mut window) = Window::new("new", 5) else { return };
        let listed = window.app.listed;
        let add = |window: &Window, name: &str| {
            image::RgbImage::new(30, 20).save(window.folder.join(name)).unwrap();
        };
        add(&window, "7.png");
        window.key(Key::ArrowRight);
        assert!(!window.app.listing && window.app.listed == listed);
        assert_eq!(window.app.strip.photos().len(), 5);
        let look = |window: &mut Window| {
            window.app.listed = Instant::now().checked_sub(LIST_PAUSE).unwrap();
            window.key(Key::ArrowRight);
            while window.app.listing {
                window.frame(vec![]);
                thread::sleep(Duration::from_millis(1));
            }
        };
        look(&mut window);
        assert_eq!(window.app.strip.photos().len(), 6);
        assert_eq!(window.open(), 2);
        // The open photo keeps its place when its file is gone, and the others don't.
        for gone in ["0.png", "3.png"] {
            std::fs::remove_file(window.folder.join(gone)).unwrap();
        }
        look(&mut window);
        let names: Vec<_> = window.app.strip.photos().iter().map(|path| folder::name(path)).collect();
        assert_eq!(names, ["1.png", "2.png", "4.png", "3.png", "7.png"]);
        // Another window's rating is noticed.
        let saved = window.folder.join("4.png");
        Library::default().mark(&[saved.clone()], Change::Rating(5)).unwrap();
        look(&mut window);
        while window.app.library.is_reading() {
            window.frame(vec![]);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(window.app.library.summary(&saved).mark.rating, 5);
    }

    #[test]
    fn two_photos_are_compared_and_the_better_one_stays() {
        let Some(mut window) = Window::new("compare", 0) else { return };
        // The last one is smaller, like from another camera.
        for (i, size) in [(2000, 1400), (2000, 1400), (2000, 1400), (1000, 700)].into_iter().enumerate() {
            image::RgbImage::new(size.0, size.1).save(window.folder.join(format!("{i}.png"))).unwrap();
        }
        window.open_folder();
        window.settle();
        let pinned = |window: &Window| folder::name(&window.app.pinned.as_ref().unwrap().path);
        let sights = |window: &Window| {
            let document = window.app.document.as_ref().unwrap();
            let pinned = window.app.pinned.as_ref().unwrap();
            [(pinned.zoom, pinned.center), (document.zoom, document.center)]
        };
        window.key(Key::Space);
        assert_eq!(window.app.document.as_ref().unwrap().zoom, Some(1.0));
        window.key(Key::N);
        window.wait_until_ready();
        window.settle();
        assert_eq!((pinned(&window), window.open()), ("0.png".into(), 1));
        // Both show the same part, whichever of them is dragged.
        let canvas = window.canvas();
        let (left, right) = canvas.split_left_right_at_x(canvas.center().x);
        for (half, by) in [(left, vec2(-90.0, 30.0)), (right, vec2(40.0, -70.0))] {
            let before = sights(&window)[1].1;
            window.drag(half.center(), half.center() + by);
            window.settle();
            let [a, b] = sights(&window);
            assert_eq!(a, b);
            assert!((b.1 - before + by / vec2(2000.0, 1400.0)).length() < 0.004, "{before:?} {b:?}");
        }
        // The next photo keeps that, and the one on the left is skipped.
        let before = sights(&window)[0];
        window.key(Key::ArrowRight);
        window.wait_until_ready();
        window.settle();
        assert_eq!((window.open(), sights(&window)), (2, [before, before]));
        window.key(Key::ArrowRight);
        window.wait_until_ready();
        window.settle();
        let [a, b] = sights(&window);
        assert_eq!((a.0, b.0), (Some(1.0), Some(2.0)));
        for expected in [2, 1, 1] {
            window.key(Key::ArrowLeft);
            assert_eq!(window.open(), expected);
        }
        window.wait_until_ready();
        window.settle();
        // Stars are for the open one, or for the one they are clicked at.
        window.key(Key::Num3);
        let star = window.find("0.png").x.max(left.left() + 40.0);
        let marks = |window: &Window| {
            [0, 1].map(|i| window.app.library.summary(&window.folder.join(format!("{i}.png"))).mark.rating)
        };
        assert_eq!(marks(&window), [0, 3]);
        for x in 0..20 {
            window.click(pos2(star + 30.0 + 8.0 * x as f32, left.top() + 27.0));
            if marks(&window)[0] > 0 {
                break;
            }
        }
        assert!(marks(&window)[0] > 0 && marks(&window)[1] == 3);

        window.click(window.find("Keep this one"));
        window.wait_until_ready();
        window.settle();
        assert_eq!((pinned(&window), window.open()), ("1.png".into(), 2));
        window.key(Key::ArrowRight);
        window.wait_until_ready();
        window.key(Key::K);
        assert!(window.app.pinned.is_none());
        assert_eq!(window.open(), 3);
        // A tool needs the whole room, and gives it back.
        window.key(Key::N);
        window.wait_until_ready();
        assert_eq!((pinned(&window), window.open()), ("3.png".into(), 2));
        window.key(Key::C);
        window.settle();
        assert!(window.try_find("Keep this one").is_none());
        window.key(Key::Escape);
        window.settle();
        window.find("Keep this one");
        window.key(Key::Escape);
        assert!(window.app.pinned.is_none());
    }

    #[test]
    #[ignore = "measures"]
    fn browsing_a_big_folder() {
        let Some(mut window) = Window::new("big", 5000) else { return };
        let ctx = window.ctx.clone();
        let median = |mut times: Vec<Duration>| {
            times.sort_unstable();
            times[times.len() / 2]
        };
        let mut times = [Vec::new(), Vec::new()];
        for i in 0..80 {
            for (old, times) in times.iter_mut().enumerate() {
                let current = window.app.document.as_ref().unwrap().path.clone();
                let next = window.app.strip.step(&current, 1).unwrap().clone();
                let start = Instant::now();
                match old {
                    1 => window.app.open(&ctx, next),
                    _ => window.app.turn_to(&ctx, next),
                }
                times.push(start.elapsed());
                window.frame(vec![]);
            }
            assert!(i < 80);
        }
        let [new, old] = times.map(median);
        println!("one photo on: {new:?}, with listing the folder: {old:?}");
        window.key(Key::G);
        let mut frames = Vec::new();
        for _ in 0..240 {
            window.key(Key::ArrowDown);
            let start = Instant::now();
            window.frame(vec![]);
            frames.push(start.elapsed());
        }
        println!("a frame of the grid: {:?}, slowest {:?}", median(frames.clone()), frames.iter().max().unwrap());
    }

    #[test]
    fn a_recent_folder_that_is_gone_says_so_and_stays_in_the_list() {
        let Some(mut window) = Window::new("gone", 0) else { return };
        let gone = window.folder.join("not connected");
        window.app.folders = vec![gone.clone()];
        window.settle();
        window.click(window.find("not connected"));
        window.settle();
        assert!(window.app.notice.as_ref().unwrap().text.contains("isn't there"));
        assert!(window.app.document.is_none());
        assert_eq!(window.app.folders, [gone]);
    }

    #[test]
    fn the_filmstrip_stays_where_it_was_scrolled_to() {
        let Some(mut window) = Window::new("strip", 285) else { return };
        let photo = pos2(700.0, Window::SIZE.y - 60.0);
        for (to, expected) in [(700.0, 142), (300.0, 57), (1380.0, 279)] {
            let bar = |x| pos2(x, Window::SIZE.y - 8.0);
            window.drag(bar(700.0), bar(to));
            (0..5).for_each(|_| window.frame(vec![]));
            window.click(photo);
            let open = window.open();
            assert!(open.abs_diff(expected) < 9, "{open} instead of {expected}");
        }
        window.frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 1380.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
        (0..60).for_each(|_| window.frame(vec![]));
        let before = window.open();
        window.click(photo);
        assert!((5..=15).contains(&(before - window.open())), "{before} {}", window.open());
    }
}
