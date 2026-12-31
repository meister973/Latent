//! Images on the GPU. [`Gpu`] is cheap to clone and usable from any thread, so the loader uploads
//! without stalling the window. Pixels are uploaded once; panning, zooming, cropping and color are
//! uniforms. Exports go through the same shader, so a saved JPEG looks like the screen.

use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use bytemuck::{Pod, Zeroable};
use eframe::{
    egui,
    egui_wgpu::{self, CallbackResources, CallbackTrait, ScreenDescriptor},
    wgpu,
};
use rayon::prelude::*;

use crate::{
    auto::Proxy,
    crop::Projection,
    demosaic::Demosaic,
    display::{self, Display},
    edits::{Edits, Grain, Name, Style, Vignette},
    film,
    grade::{Base, GRID},
    heal::Spots,
    healing::{Healed, Healing},
    lens::{self, Lenses, Table, Upright},
    look::{self, Basics, Look, Uniforms},
    mask::{self, Guide, Mask, Masks, Part, Strength},
    measure::{Measure, Noise},
    neural,
    raw::{ColorParams, Flips, Negative},
    regions::Surroundings,
    space::Space,
    xtrans::XTrans,
};

pub(crate) const RAW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(crate) const PICTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
/// Upload in pieces so that a 100-megapixel image doesn't need one enormous staging buffer.
const UPLOAD_CHUNK_BYTES: usize = 32 << 20;
const EXPORT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Exports are drawn and read back in strips, for the same reason. More rows aren't faster.
const EXPORT_ROWS: u32 = 256;

/// Shows something to the user.
type Tell = dyn Fn(String) + Send + Sync;

const NO_MEMORY: &str = "The graphics card doesn't have enough free memory";

#[derive(Clone)]
pub struct Gpu {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pipelines: Arc<Pipelines>,
    /// The colors of the monitor, if they aren't sRGB. Shared by all copies.
    display: Arc<Mutex<Option<Arc<Display>>>>,
}

/// Where the photo is drawn to.
#[derive(Clone, Default)]
struct Target {
    /// It does the gamma encoding.
    is_linear: bool,
    display: Option<Arc<Display>>,
}

struct Pipelines {
    draw: wgpu::RenderPipeline,
    again: wgpu::RenderPipeline,
    export: wgpu::RenderPipeline,
    raw_mips: wgpu::RenderPipeline,
    picture_mips: wgpu::RenderPipeline,
    pixel_sampler: wgpu::Sampler,
    smooth_sampler: wgpu::Sampler,
    linear_target: bool,
    screen: wgpu::TextureFormat,
    demosaic: Demosaic,
    xtrans: XTrans,
    measure: Measure,
    /// For files with 16 bits. Made for the first of them.
    deep: OnceLock<wgpu::RenderPipeline>,
    /// Set by [`Gpu::keep_going`].
    tell: OnceLock<Arc<Tell>>,
}

pub struct GpuImage {
    /// Upright size in pixels, before cropping.
    pub width: u32,
    pub height: u32,
    color: ColorParams,
    orientation: Flips,
    noise: Noise,
    /// How large one pixel is on a film of 35 mm, in micrometers.
    on_film: f32,
    texture: wgpu::Texture,
    /// The same photo after AI noise reduction.
    denoised: Option<wgpu::Texture>,
    params: wgpu::Buffer,
    /// Shared like the photo.
    lines: Arc<Lines>,
    /// What to show for each color, see [`crate::grade::Grade::bake`].
    colors: wgpu::Texture,
    /// The settings that `colors` was made with.
    colors_for: Mutex<Option<(Edits, Option<usize>, bool)>>,
    masks: Mutex<MaskLayers>,
    /// Shared with other versions of the same photo, because the texture is, too.
    healing: Arc<Mutex<Healing>>,
    healed: Arc<Mutex<Healed>>,
    /// Counts how often `colors` or `masks` were changed.
    changes: AtomicU64,
    shown: Mutex<Option<Shown>>,
    /// What is known about the lens, from [`crate::raw::RawFile::lenses`]. Nothing for pictures,
    /// which are corrected already.
    pub lenses: Arc<Lenses>,
}

/// How bright the surroundings of each place are, see [`Surroundings`]. That takes a while, so it is only worked out
/// once something needs it. Until then, every pixel is its own surroundings.
struct Lines {
    texture: wgpu::Texture,
    /// Held while they are worked out, so that nobody does it at the same time.
    working: Mutex<()>,
    /// Counts how often they were worked out.
    changes: AtomicU64,
}

impl Lines {
    /// Work them out if nobody has.
    fn fill(&self, gpu: &Gpu, photo: &wgpu::Texture, color: &ColorParams) -> Result<()> {
        // Without waiting while healing works them out again: the old ones are good until that is done.
        if self.changes.load(Ordering::Relaxed) > 0 {
            return Ok(());
        }
        let _working = self.working.lock().unwrap_or_else(|e| e.into_inner());
        if self.changes.load(Ordering::Relaxed) > 0 { Ok(()) } else { self.write(gpu, photo, color) }
    }

    /// The photo is a different one now. Waits for whoever may have looked at it before that.
    fn update(&self, gpu: &Gpu, photo: &wgpu::Texture, color: &ColorParams) -> Result<()> {
        let _working = self.working.lock().unwrap_or_else(|e| e.into_inner());
        if self.changes.load(Ordering::Relaxed) > 0 { self.write(gpu, photo, color) } else { Ok(()) }
    }

    fn write(&self, gpu: &Gpu, photo: &wgpu::Texture, color: &ColorParams) -> Result<()> {
        gpu.checked(|| gpu.write_lines(&self.texture, photo, color))?;
        self.changes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// The photo as the window shows it, to show it again without working it out. Most frames only move the pointer or
/// something in the panels.
struct Shown {
    seen: Seen,
    texture: wgpu::Texture,
    group: wgpu::BindGroup,
}

/// Everything that decides about the pixels in the window. Nothing in here is chosen by hand: the shader reads
/// `params` and textures, and whoever changes one of these counts it.
#[derive(PartialEq)]
struct Seen {
    /// The bytes of [`Params`].
    params: Vec<u8>,
    /// [`GpuImage::changes`], [`Healed::changes`] and [`Lines::changes`].
    changes: [u64; 3],
    /// In pixels, and which part of it was drawn.
    size: [u32; 2],
    area: [u32; 4],
}

/// The weights of the masks that are on, and everything else the shader reads.
struct MaskLayers {
    /// One layer for each mask, turned the way the file stores the photo.
    texture: wgpu::Texture,
    /// What each layer shows.
    drawn: Vec<Vec<Part>>,
    /// The photo in small, while there are masks that need it.
    guide: Option<Guide>,
    draw_group: wgpu::BindGroup,
    export_group: wgpu::BindGroup,
}

/// Which part of the image fills the widget, in units of the cropped image.
#[derive(Clone, Copy)]
pub struct View {
    pub min: [f32; 2],
    pub size: [f32; 2],
}

impl View {
    /// The part of a widget with the photo in it, as left, top, width and height in pixels. The shader leaves
    /// out what is outside of the photo, but only after working it out. `None` if nothing can be seen.
    fn covers(&self, widget: [i32; 4], seen: [i32; 4]) -> Option<[u32; 4]> {
        // As in the shader.
        const MARGIN: f32 = 1e-4;
        // Also not next to the widget, which the photo doesn't reach either.
        let seen = [0, 1].map(|i| {
            let from = seen[i].max(widget[i]);
            [from, (seen[i] + seen[i + 2]).min(widget[i] + widget[i + 2]) - from]
        });
        let seen = [seen[0][0], seen[1][0], seen[0][1], seen[1][1]];
        let side = |i: usize| {
            let (start, length) = (widget[i] as f32, widget[i + 2] as f32);
            let at = |photo: f32| start + (photo - self.min[i]) / self.size[i] * length;
            let low = (at(-MARGIN).floor() as i32).max(seen[i]).max(0);
            let high = (at(1.0 + MARGIN).ceil() as i32).min(seen[i].saturating_add(seen[i + 2]));
            (high > low).then_some((low as u32, (high - low) as u32))
        };
        let ((x, width), (y, height)) = (side(0)?, side(1)?);
        Some([x, y, width, height])
    }

    /// The image point shown at `point` in a widget that covers `rect`.
    pub fn at(&self, rect: egui::Rect, point: egui::Pos2) -> [f32; 2] {
        let from_corner = (point - rect.min) / rect.size();
        std::array::from_fn(|i| self.min[i] + from_corner[i] * self.size[i])
    }
}

/// What to show on top of the photo.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Overlay {
    #[default]
    Nothing,
    /// This mask, in red.
    Mask(usize),
    /// What is blown out in red, and what is black in blue.
    Clipping,
    /// Only what this [`crate::edits::PointColor`] changes is in color.
    PointColor(usize),
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    look: Uniforms,
    view_min: [f32; 2],
    view_size: [f32; 2],
    uv: Projection,
    noise: Noise,
    noise_reduction: [f32; 2],
    vignette: [f32; 4],
    grain: [f32; 3],
    denoised: f32,
    size: [f32; 2],
    mask_count: u32,
    /// The mask to show, or one of the constants below.
    overlay: i32,
    masks: [Strength; mask::MAX_MASKS],
    lens_center: [f32; 2],
    /// From texture coordinates to steps of `lens`.
    lens_scale: [f32; 2],
    has_lens: u32,
    fringes: u32,
    smooth_pixels: u32,
    linear_target: u32,
    /// Radius in pixels, and masking in units of 1.
    sharpening: [f32; 2],
    /// For purple and green, in units of 1.
    defringe: [f32; 2],
    has_monitor: u32,
    /// A bit for each mask with curves.
    bent: u32,
    /// Or 0 for the curve.
    monitor_power: f32,
    is_sharpened: u32,
    unit: f32,
    /// See `look::Detail`.
    noisy: f32,
    /// From texture coordinates to those of [`Lines`].
    line_scale: [f32; 2],
    film: Emulsion,
    lens: [[f32; 4]; lens::STEPS],
    monitor: [[f32; 4]; 3],
    monitor_curve: [[f32; 4]; display::STEPS],
    bends: [mask::Bend; mask::MAX_MASKS],
}

/// What a film does besides its colors, see film.rs. All sizes are in pixels of the photo.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct Emulsion {
    /// How far light spreads in red, green and blue, and how much stronger small differences become.
    blur: [f32; 4],
    /// The share of the light that comes back, and how far away the brightest of it is.
    glow: [f32; 4],
    /// See [`film::Film::grain`]. How large the noise is in the fourth number.
    grain: [[[f32; 4]; 3]; film::LIGHTS],
}

impl Emulsion {
    /// `pixel` is how large one is on the film, in micrometers.
    fn new(edits: &Edits, pixel: f32) -> Self {
        let style = &edits.style;
        let (Some(film), Some(stock)) = (film::film(style.profile.get()), film::stock(style.profile.get())) else {
            return Self::default();
        };
        let amount = style.amount / 100.0;
        let [grain, glow, softness] = [style.film.grain, style.film.glow, style.film.softness].map(|v| v / 100.0 * amount);
        let image = stock.image();
        let with = |rgb: [f32; 3], share: f32, last: f32| [rgb[0] * share, rgb[1] * share, rgb[2] * share, last];
        Self {
            blur: with(image.blur, softness / pixel, image.edge * softness),
            glow: with(image.glow(), glow, film::GLOW_AWAY / pixel),
            grain: film.grain(&film.lab(style.film.exposure))
                .map(|layers| layers.map(|rgb| with(rgb, grain, image.clump / pixel))),
        }
    }
}

impl GpuImage {
    pub fn size(&self) -> [f32; 2] {
        [self.width as f32, self.height as f32]
    }

    /// To find profiles for it. Empty for ordinary pictures.
    pub fn camera(&self) -> Name {
        self.color.camera
    }

    /// What the lens does to this photo. `None` if it isn't corrected.
    pub fn lens(&self, edits: &Edits) -> Option<Arc<Table>> {
        self.lenses.table(&edits.lens, [self.texture.width() as f32, self.texture.height() as f32])
    }

    /// The same for places in the upright photo.
    pub fn upright_lens(&self, edits: &Edits) -> Option<Upright> {
        Some(Upright { table: self.lens(edits)?, orientation: self.orientation })
    }

    /// From units of the cropped image to texture coordinates. The lens comes after that.
    pub fn to_texture(&self, edits: &Edits) -> Projection {
        let upright = |p| edits.crop.to_photo(self.size(), p);
        Projection::from_corners(|p| self.orientation.upright_to_stored(upright(p)))
    }

    /// Which spots are replaced already, and where these come from.
    pub fn healed(&self) -> Healed {
        self.healed.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replace these spots and no others. Takes up to a few seconds for large ones, so not on the
    /// thread that draws the window.
    pub fn heal(&self, gpu: &Gpu, spots: &Spots) -> Result<()> {
        // Others that want to do the same wait here.
        let mut healing = self.healing.lock().unwrap_or_else(|e| e.into_inner());
        if self.healed().spots == *spots {
            return Ok(());
        }
        let result = gpu.checked(|| {
            healing.update(gpu, spots)?;
            self.lines.update(gpu, &self.texture, &self.color)
        });
        let mut healed = Healed { changes: self.healed().changes + 1, ..healing.healed() };
        if result.is_ok() {
            healed.spots = spots.clone(); // quicker to compare
        }
        *self.healed.lock().unwrap_or_else(|e| e.into_inner()) = healed;
        // These looked at the photo as it was.
        let mut layers = self.masks.lock().unwrap_or_else(|e| e.into_inner());
        if layers.guide.take().is_some() {
            layers.drawn.iter_mut().filter(|parts| mask::need_guide(parts)).for_each(Vec::clear);
        }
        result
    }

    /// The photo as the AI made it, to export it without doing that again. A copy, because this one changes
    /// with the spots.
    pub fn clean_copy(&self, gpu: &Gpu) -> Result<Option<wgpu::Texture>> {
        if self.denoised.is_none() {
            return Ok(None);
        }
        let healing = self.healing.lock().unwrap_or_else(|e| e.into_inner());
        gpu.checked(|| healing.clean_copy(gpu))
    }

    /// Bring [`GpuImage::shown`] up to date, `area` of a widget with this size. Returns whether there was
    /// something to draw.
    fn show(&self, gpu: &Gpu, (size, area): ([u32; 2], [u32; 4]), view: View, edits: &Edits, overlay: Overlay, target: Target) -> bool {
        // Before drawing: whatever changes from now on is drawn the next time.
        let healed = self.healed.lock().unwrap_or_else(|e| e.into_inner()).changes;
        let (params, lines) = self.prepare(gpu, view, edits, overlay, target);
        // Without them, but the window goes on.
        if let (Err(e), Some(tell)) = (lines, gpu.pipelines.tell.get()) {
            tell(format!("Highlights and shadows can't keep local contrast: {e:#}"));
        }
        let changes = [self.changes.load(Ordering::Relaxed), healed, self.lines.changes.load(Ordering::Relaxed)];
        let seen = Seen { params: bytemuck::bytes_of(&params).to_vec(), changes, size, area };
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        if shown.as_ref().is_some_and(|shown| shown.seen == seen) {
            return false;
        }
        let old = shown.take().filter(|shown| shown.seen.size == size);
        let made = match old {
            Some(old) => Ok((old.texture, old.group)),
            None => gpu.checked(|| Ok(gpu.canvas(size))),
        };
        // Without the memory for it, `Draw::paint` works it out every time.
        let Ok((texture, group)) = made else { return true };
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("image"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &texture.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            let [x, y, width, height] = area;
            pass.set_pipeline(&gpu.pipelines.draw);
            pass.set_bind_group(0, &self.masks.lock().unwrap_or_else(|e| e.into_inner()).draw_group, &[]);
            pass.set_scissor_rect(x, y, width, height);
            pass.draw(0..3, 0..1);
        }
        // Not together with the window, which may be left out when its size changes. Then this wouldn't be
        // what it says.
        gpu.queue.submit([encoder.finish()]);
        *shown = Some(Shown { seen, texture, group });
        true
    }

    /// Tell the graphics card what to draw. Everything that draws the photo comes through here. Returns what the
    /// shader gets besides textures, and what went wrong with the [`Lines`]: a file would be wrong without them.
    fn prepare(
        &self,
        gpu: &Gpu,
        view: View,
        edits: &Edits,
        overlay: Overlay,
        target: Target,
    ) -> (Params, Result<()>) {
        let queue = &gpu.queue;
        let layers = self.draw_masks(gpu, &edits.masks);
        let mut look = Look::new(&self.color, edits);
        if target.display.is_some() {
            look = look.open();
        }
        if let Overlay::PointColor(i) = overlay {
            look.grade.adjust.isolate = Some(i);
        }
        let wanted = Edits {
            // These don't change the colors.
            sharpness: 0.0,
            sharpening: Default::default(),
            calibration: Default::default(),
            noise: 0.0,
            color_noise: 0.0,
            ai_denoise: 0.0,
            plain_regions: false,
            plain_sharpness: false,
            plain_color: false,
            fixed_basics: false,
            clarity: 0.0,
            texture: 0.0,
            exposure: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            clip_highlights: false,
            grain: Grain::default(),
            vignette: Vignette::default(),
            defringe: Default::default(),
            lens: Default::default(),
            masks: Masks::default(),
            spots: Spots::default(),
            crop: Default::default(),
            style: Style { film: edits.style.film.colors(), ..edits.style },
            ..edits.clone()
        };
        let mut wanted = wanted;
        // Only camera profiles have colors that depend on the light. For all others, the white balance is in
        // the uniforms.
        if !matches!(look.grade.base, Base::Profile(_)) {
            (wanted.temperature, wanted.tint, wanted.light) = (0.0, 0.0, Default::default());
        }
        let wanted = (wanted, look.grade.adjust.isolate, look.grade.open);
        let mut colors_for = self.colors_for.lock().unwrap_or_else(|e| e.into_inner());
        if colors_for.as_ref() != Some(&wanted) {
            let side = GRID as u32;
            queue.write_texture(
                self.colors.as_image_copy(),
                bytemuck::cast_slice(&look.grade.bake()),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(side * 8),
                    rows_per_image: Some(side),
                },
                self.colors.size(),
            );
            self.changes.fetch_add(1, Ordering::Relaxed);
            *colors_for = Some(wanted);
        }
        let Edits { vignette, grain, .. } = edits;
        let masks = || edits.masks.iter().enumerate().filter(|(_, mask)| mask.on);
        let mut strengths = [Strength::default(); mask::MAX_MASKS];
        let mut bends = [[[0.0; 4]; mask::CURVE_STEPS]; mask::MAX_MASKS];
        let mut bent = 0;
        for (i, (_, mask)) in masks().take(mask::MAX_MASKS).enumerate() {
            strengths[i] = mask.strength();
            if let Some(bend) = mask.bend() {
                bends[i] = *bend;
                bent |= 1 << i;
            }
        }
        let needs_lines = look.needs_lines(&strengths);
        let lines = if needs_lines { self.lines.fill(gpu, &self.texture, &self.color) } else { Ok(()) };
        let overlay = match overlay {
            Overlay::Nothing | Overlay::PointColor(_) => -1,
            Overlay::Mask(wanted) => masks().position(|(i, _)| i == wanted).map_or(-1, |i| i as i32),
            Overlay::Clipping => -2,
        };
        let denoised = self.denoised.as_ref().map_or(0.0, |_| edits.ai_denoise / 100.0);
        // The shader counts on the same after the AI.
        let detail = Basics::with(&self.color, edits, self.noise.map(|v| v * (1.0 - 0.9 * denoised)));
        look.uniforms.sharpness = detail.sharpness / 100.0 * look::SHARPNESS;
        let noise_reduction = [detail.noise, detail.color_noise].map(|v| v / 100.0 * look::NOISE);
        let table = self.lens(edits);
        let mut points = [[1.0; 4]; lens::STEPS];
        if let Some(table) = &table {
            points.copy_from_slice(&table.points);
        }
        let params = Params {
            look: look.uniforms,
            view_min: view.min,
            view_size: view.size,
            uv: self.to_texture(edits),
            noise: self.noise,
            noise_reduction,
            vignette: [
                vignette.amount / 100.0,
                vignette.midpoint / 100.0,
                vignette.roundness / 100.0,
                vignette.feather / 100.0,
            ],
            grain: [
                grain.amount / 100.0,
                grain.roughness / 100.0,
                1.0 + grain.size / 100.0 * 3.0,
            ],
            denoised,
            size: edits.crop.output_size(self.size()).map(|v| v as f32),
            mask_count: layers as u32,
            overlay,
            masks: strengths,
            lens_center: table.as_ref().map_or([0.5; 2], |table| table.center),
            lens_scale: table.as_ref().map_or([0.0; 2], |table| table.units.map(|v| v * Table::SCALE)),
            has_lens: table.is_some().into(),
            fringes: table.as_ref().is_some_and(|table| table.fringes).into(),
            smooth_pixels: (edits.crop.angle != 0.0 || edits.crop.perspective != Default::default() || table.is_some())
                .into(),
            linear_target: target.is_linear.into(),
            sharpening: [edits.sharpening.radius, edits.sharpening.masking / 100.0],
            defringe: [edits.defringe.purple / 100.0, edits.defringe.green / 100.0],
            has_monitor: target.display.is_some().into(),
            bent,
            monitor_power: target.display.as_ref().and_then(|display| display.power).unwrap_or(0.0),
            is_sharpened: (self.color.scene_linear && !edits.plain_sharpness).into(),
            unit: self.color.unit(),
            noisy: detail.noisy,
            line_scale: self.line_scale(),
            film: Emulsion::new(edits, self.on_film),
            lens: points,
            monitor: target.display.as_ref().map_or(Default::default(), |display| {
                display.matrix.map(|[r, g, b]| [r, g, b, 0.0])
            }),
            monitor_curve: target.display.as_ref().map_or([[0.0; 4]; display::STEPS], |display| display.curve),
            bends,
        };
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        (params, lines)
    }

    /// Bring the layers up to date. Only draws what looks different now. Returns how many there are.
    fn draw_masks(&self, gpu: &Gpu, masks: &Masks) -> usize {
        let on = || masks.iter().filter(|mask| mask.on).take(mask::MAX_MASKS);
        let size = mask::grid([self.texture.width(), self.texture.height()]);
        let lock = || self.masks.lock().unwrap_or_else(|e| e.into_inner());
        let needs_guide = {
            let mut layers = lock();
            if !masks.need_guide() {
                layers.guide = None;
            }
            let old = |i: usize| layers.drawn.get(i);
            let is_new = |(i, mask): (usize, &Mask)| old(i) != Some(&mask.parts);
            let needs = |(i, mask): (usize, &Mask)| is_new((i, mask)) && mask::need_guide(&mask.parts);
            layers.guide.is_none() && on().enumerate().any(needs)
        };
        // Not while holding the lock, because this draws the photo.
        let guide = if needs_guide { self.guide(gpu, size) } else { None };
        let mut layers = lock();
        layers.guide = guide.or(layers.guide.take());
        let count = on().count();
        if count > layers.drawn.len() {
            match gpu.checked(|| Ok(gpu.more_layers(self.as_bound(), size, count, &layers))) {
                Ok(more) => {
                    let guide = layers.guide.take();
                    *layers = MaskLayers { guide, ..more };
                    self.changes.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    // Without the new ones, but the window goes on.
                    if let Some(tell) = gpu.pipelines.tell.get() {
                        tell(format!("The masks can't be shown: {e:#}"));
                    }
                }
            }
        }
        let drawn_layers = layers.drawn.len();
        let MaskLayers { texture, drawn, guide, .. } = &mut *layers;
        for (i, (mask, drawn)) in on().zip(drawn).enumerate() {
            if *drawn == mask.parts {
                continue;
            }
            // A brush in use only changes the photo where it is.
            let area = mask::changed(drawn, &mask.parts, size, self.orientation);
            let (weights, [x, y, width, height]) = mask::draw_area(&mask.parts, size, self.orientation, guide.as_ref(), area);
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: i as u32 },
                    aspect: wgpu::TextureAspect::All,
                },
                &weights,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width),
                    rows_per_image: None,
                },
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
            self.changes.fetch_add(1, Ordering::Relaxed);
            drawn.clone_from(&mask.parts);
        }
        count.min(drawn_layers)
    }

    /// What masks for a brightness or a color look at: the photo as it was recorded. Changes the
    /// parameters, so it has to come before the others are set.
    fn guide(&self, gpu: &Gpu, size: [u32; 2]) -> Option<Guide> {
        let (width, height) = self.orientation.display_size(size[0], size[1]);
        let photo = gpu.render_at(self, &Edits::as_recorded(), [width, height], Space::Srgb).ok()?;
        Some(Guide::new(photo))
    }

    fn as_bound(&self) -> Bound<'_> {
        Bound {
            params: &self.params,
            texture: &self.texture,
            denoised: self.denoised.as_ref(),
            colors: &self.colors,
            lines: &self.lines.texture,
        }
    }

    fn line_scale(&self) -> [f32; 2] {
        Surroundings::scale([self.texture.width(), self.texture.height()])
    }
}

/// What the shader reads besides masks.
struct Bound<'a> {
    params: &'a wgpu::Buffer,
    texture: &'a wgpu::Texture,
    denoised: Option<&'a wgpu::Texture>,
    colors: &'a wgpu::Texture,
    lines: &'a wgpu::Texture,
}

/// Brings strips of a drawn photo back. There are two buffers, so that the graphics card draws the next strip
/// while the processor reads the last one.
struct Strips {
    buffers: [wgpu::Buffer; 2],
    row_bytes: u32,
    sent: usize,
    /// The one before is on its way.
    waiting: Option<Waiting>,
}

struct Waiting {
    buffer: wgpu::Buffer,
    bytes: u64,
    done: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    drawn: wgpu::SubmissionIndex,
}

impl Strips {
    /// For at most `rows` rows at a time.
    fn new(gpu: &Gpu, width: u32, pixel_bytes: u32, rows: u32) -> Self {
        let row_bytes = (width * pixel_bytes).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = |_| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("export"),
                size: u64::from(row_bytes) * u64::from(rows),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        };
        Self { buffers: [0, 1].map(buffer), row_bytes, sent: 0, waiting: None }
    }

    /// Starts with what `encoder` does and takes the upper `rows` of `target` after that. Then waits for the
    /// strip before this one and passes it on, with [`Strips::row_bytes`] for each row.
    fn send(
        &mut self,
        gpu: &Gpu,
        mut encoder: wgpu::CommandEncoder,
        target: &wgpu::Texture,
        rows: u32,
        arrived: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let buffer = self.buffers[self.sent % 2].clone();
        self.sent += 1;
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(self.row_bytes), rows_per_image: None };
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
            wgpu::Extent3d { height: rows, ..target.size() },
        );
        let drawn = gpu.queue.submit([encoder.finish()]);
        let bytes = u64::from(self.row_bytes) * u64::from(rows);
        let (tx, done) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, ..bytes, move |result| {
            let _ = tx.send(result);
        });
        let last = self.waiting.replace(Waiting { buffer, bytes, done, drawn });
        last.map_or(Ok(()), |last| last.read(gpu, arrived))
    }

    /// The last strip.
    fn finish(mut self, gpu: &Gpu, arrived: impl FnOnce(&[u8]) -> Result<()>) -> Result<()> {
        self.waiting.take().map_or(Ok(()), |last| last.read(gpu, arrived))
    }
}

impl Waiting {
    fn read(self, gpu: &Gpu, arrived: impl FnOnce(&[u8]) -> Result<()>) -> Result<()> {
        gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(self.drawn), timeout: None })?;
        self.done.recv().context("The graphics card stopped responding")??;
        let result = arrived(&self.buffer.get_mapped_range(..self.bytes)?);
        self.buffer.unmap();
        result
    }
}

/// The device settings Latent needs from `adapter`.
pub fn device_needs(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    wgpu::DeviceDescriptor {
        label: Some("latent"),
        // Reserve what is needed instead of large blocks.
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        required_features: adapter.features() & neural::wanted_features(),
        required_limits: wgpu::Limits {
            // The default of 8192 is too small for sensors above about 50 megapixels.
            max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
            ..Default::default()
        },
        ..Default::default()
    }
}

impl Gpu {
    /// A graphics card without a window, for tests and the probe tool.
    #[cfg(not(test))]
    pub fn headless() -> Result<Self> {
        Self::open()
    }

    /// Tests share one, like everything in the app does. When many threads open and close devices
    /// at the same time, NVIDIA's driver sometimes locks up (seen with Vulkan on Windows).
    #[cfg(test)]
    pub fn headless() -> Result<Self> {
        static SHARED: std::sync::OnceLock<Option<Gpu>> = std::sync::OnceLock::new();
        // Without one, most tests that draw end at once and count as passed. `LATENT_NEEDS_GPU` is for
        // computers where nobody would notice.
        let open = || match Self::open() {
            Err(e) if std::env::var_os("LATENT_NEEDS_GPU").is_some() => panic!("no graphics card: {e:#}"),
            gpu => gpu.ok(),
        };
        let shared = SHARED.get_or_init(open).clone().context("no graphics card")?;
        // But each has a monitor of its own.
        Ok(Self { display: Arc::default(), ..shared })
    }

    fn open() -> Result<Self> {
        // `WGPU_BACKEND` and `WGPU_ADAPTER_NAME` choose another one, to test with (see AGENTS.md).
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = wgpu::util::initialize_adapter_from_env_or_default(&instance, None);
        let adapter = pollster::block_on(adapter)?;
        #[cfg(test)]
        eprintln!("graphics: {:?}", adapter.get_info());
        let (device, queue) = pollster::block_on(adapter.request_device(&device_needs(&adapter)))?;
        Ok(Self::new(&device, &queue, EXPORT_FORMAT))
    }

    /// `screen` is the format of the window that [`Gpu::paint`] will draw to.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, screen: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("image.wgsl"));
        let pipeline = |label, entry, format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::TextureFormat::into(format))],
                    compilation_options: Default::default(),
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let sampler = |mag_filter| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            })
        };
        Self {
            device: device.clone(),
            queue: queue.clone(),
            display: Arc::default(),
            pipelines: Arc::new(Pipelines {
                draw: pipeline("image", "fs", screen),
                again: pipeline("image again", "fs_again", screen),
                export: pipeline("export", "fs", EXPORT_FORMAT),
                raw_mips: pipeline("raw mips", "fs_mip", RAW_FORMAT),
                picture_mips: pipeline("picture mips", "fs_mip", PICTURE_FORMAT),
                // Nearest when magnified: past 100% you want to see real pixels.
                pixel_sampler: sampler(wgpu::FilterMode::Nearest),
                smooth_sampler: sampler(wgpu::FilterMode::Linear),
                linear_target: screen.is_srgb(),
                screen,
                demosaic: Demosaic::default(),
                xtrans: XTrans::default(),
                measure: Measure::default(),
                deep: OnceLock::new(),
                tell: OnceLock::new(),
            }),
        }
    }

    /// Develop a raw straight onto the graphics card.
    pub fn upload_raw(&self, negative: &Negative) -> Result<GpuImage> {
        self.upload_raw_within(negative, self.device.limits().max_texture_dimension_2d)
    }

    /// As if textures could only be `max` pixels wide.
    pub(crate) fn upload_raw_within(&self, negative: &Negative, max: u32) -> Result<GpuImage> {
        self.checked(|| {
            let texture = self.texture(negative.width, negative.height, RAW_FORMAT)?;
            let on_card = self.checked(|| self.demosaic(negative, &texture, max));
            // The processor can do it too, only slower.
            if !matches!(on_card, Ok(true)) {
                negative.develop(|top, rows| self.write_rows(&texture, top, bytemuck::cast_slice(rows)))?;
            }
            self.finish(texture, negative.color, negative.orientation)
        })
    }

    /// Returns false for what the graphics card can't do.
    fn demosaic(&self, negative: &Negative, to: &wgpu::Texture, max: u32) -> Result<bool> {
        let Some(sensor) = negative.sensor() else {
            return Ok(false);
        };
        let wb = negative.color.wb;
        let margin = if sensor.xtrans.is_some() { crate::xtrans::MARGIN } else { crate::demosaic::MARGIN };
        if negative.width + margin > max {
            return Ok(false);
        }
        match sensor.xtrans {
            Some(shift) => self.pipelines.xtrans.run(self, &sensor, shift, wb, to)?,
            None => self.pipelines.demosaic.run(self, &sensor, wb, to)?,
        }
        Ok(true)
    }

    /// An upright, finished picture, like an ordinary JPEG.
    pub fn upload_picture(&self, image: image::DynamicImage) -> Result<GpuImage> {
        self.checked(|| {
            let texture = self.picture_texture(image)?;
            self.finish(texture, ColorParams::PICTURE, Flips::default())
        })
    }

    /// The camera's picture, the way it is in the file. It is only shown until the photo is there, so nobody
    /// measures its noise or its surroundings.
    pub fn upload_preview(&self, image: image::DynamicImage, orientation: Flips) -> Result<GpuImage> {
        self.checked(|| {
            let texture = self.picture_texture(image)?;
            self.fill_mips(&texture);
            let healing = Healing::new(texture.clone(), ColorParams::PICTURE, orientation);
            let healing = (Arc::new(Mutex::new(healing)), Arc::default());
            // As if they were worked out already.
            let lines = Lines { changes: AtomicU64::new(1), ..self.plain_lines(&texture) };
            Ok(self.assemble(texture, None, lines.into(), ColorParams::PICTURE, orientation, [0.0; 2], healing))
        })
    }

    fn picture_texture(&self, image: image::DynamicImage) -> Result<wgpu::Texture> {
        let image = image.into_rgba8();
        let (width, height) = image.dimensions();
        let texture = self.texture(width, height, PICTURE_FORMAT)?;
        let chunk = (UPLOAD_CHUNK_BYTES / (width as usize * 4)).max(1);
        for (i, rows) in image.chunks(chunk * width as usize * 4).enumerate() {
            self.write_rows(&texture, (i * chunk) as u32, rows)?;
        }
        Ok(texture)
    }

    /// From now on, graphics errors that nobody expects don't end the program. `tell` gets what to say about
    /// them, from any thread. Whatever makes a file has to be [`Gpu::checked`] still, or it could be wrong.
    pub fn keep_going(&self, tell: impl Fn(String) + Send + Sync + 'static) {
        let tell = Arc::new(tell);
        let lost = tell.clone();
        // The same thing may go wrong in every frame.
        const PAUSE: Duration = Duration::from_secs(5);
        let last = Mutex::new(None::<Instant>);
        let sometimes: Arc<Tell> = Arc::new(move |why| {
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|last| last.elapsed() > PAUSE) {
                *last = Some(Instant::now());
                tell(why);
            }
        });
        let _ = self.pipelines.tell.set(sometimes.clone());
        self.device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            sometimes(match error {
                wgpu::Error::OutOfMemory { .. } => NO_MEMORY.into(),
                error => format!("The graphics card can't do this: {error}"),
            });
        }));
        self.device.set_device_lost_callback(move |reason, _| {
            // Not when the window closes.
            if reason != wgpu::DeviceLostReason::Destroyed {
                lost("The graphics card stopped responding. Your edits are safe. Please start Latent again".into());
            }
        });
    }

    /// Runs `work` and turns graphics errors, like running out of memory, into ordinary ones.
    /// Otherwise they would end the program, or only show as a notice.
    pub(crate) fn checked<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let other = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let result = work();
        let other = pollster::block_on(other.pop());
        if pollster::block_on(memory.pop()).is_some() {
            bail!(NO_MEMORY);
        }
        if let Some(error) = other {
            bail!("The graphics card can't do this: {error}");
        }
        result
    }

    /// Wait for the contents of a buffer.
    pub(crate) fn read(&self, buffer: &wgpu::Buffer) -> Result<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = tx.send(result);
        });
        self.device.poll(wgpu::PollType::wait_indefinitely())?;
        rx.recv()
            .context("The graphics card stopped responding")??;
        let bytes = buffer.get_mapped_range(..)?.to_vec();
        buffer.unmap();
        Ok(bytes)
    }

    pub(crate) fn texture(
        &self,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<wgpu::Texture> {
        let max = self.device.limits().max_texture_dimension_2d;
        if width.max(height) > max {
            bail!("{width}x{height} is larger than this graphics card can show ({max} pixels)");
        }
        Ok(self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: width.max(height).ilog2() + 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        }))
    }

    fn write_rows(&self, texture: &wgpu::Texture, top: u32, rows: &[u8]) -> Result<()> {
        let pixel_bytes = texture.format().block_copy_size(None).unwrap_or(4);
        let row_bytes = texture.width() * pixel_bytes;
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: top, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            rows,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row_bytes),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: texture.width(),
                height: rows.len() as u32 / row_bytes,
                depth_or_array_layers: 1,
            },
        );
        // Without waiting, copies of the whole photo pile up in memory on their way to the GPU.
        self.wait()
    }

    /// Until the graphics card has done everything so far.
    pub fn wait(&self) -> Result<()> {
        let submitted = self.queue.submit([]);
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submitted),
            timeout: None,
        })?;
        Ok(())
    }

    fn finish(&self, texture: wgpu::Texture, color: ColorParams, orientation: Flips) -> Result<GpuImage> {
        self.fill_mips(&texture);
        let noise = self.pipelines.measure.noise(self, &texture, &color)?;
        let healing = Healing::new(texture.clone(), color, orientation);
        let healing = (Arc::new(Mutex::new(healing)), Arc::default());
        let lines = self.plain_lines(&texture);
        Ok(self.assemble(texture, None, lines.into(), color, orientation, noise, healing))
    }

    /// Lines that make every pixel its own surroundings, which takes no look at the photo.
    fn plain_lines(&self, photo: &wgpu::Texture) -> Lines {
        let (_, [width, height]) = Surroundings::grid(photo.width(), photo.height());
        let lines = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("surroundings"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rg16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let all = vec![[half::f16::ONE, half::f16::ZERO]; (lines.width() * lines.height()) as usize];
        self.queue.write_texture(
            lines.as_image_copy(),
            bytemuck::cast_slice(&all),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lines.width() * 4), rows_per_image: None },
            lines.size(),
        );
        Lines { texture: lines, working: Mutex::default(), changes: AtomicU64::new(0) }
    }

    /// Works out how bright the surroundings are in this photo. Takes a few milliseconds.
    fn write_lines(&self, lines: &wgpu::Texture, photo: &wgpu::Texture, color: &ColorParams) -> Result<()> {
        let (step, size) = Surroundings::grid(photo.width(), photo.height());
        let pixels = self.pipelines.measure.shrink(self, photo, step, size)?;
        let all = Surroundings::new([photo.width(), photo.height()], &pixels, color).lines;
        let all: Vec<[half::f16; 2]> = all.into_iter().map(|line| line.map(half::f16::from_f32)).collect();
        self.queue.write_texture(
            lines.as_image_copy(),
            bytemuck::cast_slice(&all),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size[0] * 4), rows_per_image: None },
            lines.size(),
        );
        Ok(())
    }

    /// A small copy of the photo, to work out settings with.
    pub fn proxy(&self, image: &GpuImage) -> Result<Proxy> {
        let (texture, color) = (&image.texture, image.color);
        let (step, size) = Proxy::grid(texture.width(), texture.height());
        let pixels = self.checked(|| self.pipelines.measure.shrink(self, texture, step, size))?;
        Ok(Proxy::new(size, pixels, color, image.orientation))
    }

    /// All of the photo as the shader gets it.
    #[cfg(test)]
    pub(crate) fn pixels(&self, image: &GpuImage) -> Result<Vec<[f32; 4]>> {
        let texture = &image.texture;
        self.pipelines.measure.shrink(self, texture, 1, [texture.width(), texture.height()])
    }

    pub(crate) fn uniform(&self, bytes: &[u8]) -> wgpu::Buffer {
        use wgpu::util::DeviceExt;
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("params"),
            contents: bytes,
            usage: wgpu::BufferUsages::UNIFORM,
        })
    }

    /// A pipeline that fills a rectangle, for [`Gpu::draw`].
    pub(crate) fn drawing(
        &self,
        shader: &wgpu::ShaderModule,
        entry: &str,
        format: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(entry),
            layout: None,
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(entry),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    /// Several of them at the same time, because DirectX takes long for each.
    pub(crate) fn drawings<const N: usize>(
        &self,
        shader: &wgpu::ShaderModule,
        steps: [(&str, wgpu::TextureFormat); N],
    ) -> [wgpu::RenderPipeline; N] {
        std::thread::scope(|scope| {
            let all = steps.map(|(entry, format)| scope.spawn(move || self.drawing(shader, entry, format)));
            all.map(|one| one.join().expect("a pipeline"))
        })
    }

    /// Fill `area` (left, top, width, height) of `to` and leave the rest as it is.
    pub(crate) fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        to: &wgpu::TextureView,
        [x, y, width, height]: [u32; 4],
        bindings: &[(u32, wgpu::BindingResource)],
    ) {
        let entries: Vec<_> = bindings
            .iter()
            .map(|(binding, resource)| wgpu::BindGroupEntry { binding: *binding, resource: resource.clone() })
            .collect();
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: to,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.set_scissor_rect(x, y, width, height);
        pass.draw(0..3, 0..1);
    }

    /// `image` together with its denoised version, which has to be the same size.
    pub fn with_denoised(&self, image: &GpuImage, denoised: wgpu::Texture) -> Result<GpuImage> {
        let texture = image.texture.clone();
        let (color, orientation) = (image.color, image.orientation);
        let healing = image.healing.clone();
        self.checked(|| healing.lock().unwrap_or_else(|e| e.into_inner()).add(self, denoised.clone()))?;
        let healing = (healing, image.healed.clone());
        let lenses = image.lenses.clone();
        let image = self.assemble(texture, Some(denoised), image.lines.clone(), color, orientation, image.noise, healing);
        Ok(GpuImage { lenses, ..image })
    }

    /// The same photo to show with other settings at the same time, without the AI's version. Takes a
    /// few MB, because the pixels are shared.
    pub fn twin(&self, image: &GpuImage) -> GpuImage {
        let healing = (image.healing.clone(), image.healed.clone());
        let twin = self.assemble(image.texture.clone(), None, image.lines.clone(), image.color, image.orientation, image.noise, healing);
        GpuImage { lenses: image.lenses.clone(), ..twin }
    }

    fn assemble(
        &self,
        texture: wgpu::Texture,
        denoised: Option<wgpu::Texture>,
        lines: Arc<Lines>,
        color: ColorParams,
        orientation: Flips,
        noise: Noise,
        (healing, healed): (Arc<Mutex<Healing>>, Arc<Mutex<Healed>>),
    ) -> GpuImage {
        let (width, height) = (texture.width(), texture.height());

        let params = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("image params"),
            size: size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let side = GRID as u32;
        let colors = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("colors"),
            size: wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: side,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bound = Bound {
            params: &params,
            texture: &texture,
            denoised: denoised.as_ref(),
            colors: &colors,
            lines: &lines.texture,
        };
        let masks = Mutex::new(self.mask_layers(bound, [1, 1], 0));
        let (width, height) = orientation.display_size(width, height);
        GpuImage {
            width,
            height,
            color,
            orientation,
            noise,
            on_film: film::micrometers([texture.width(), texture.height()]),
            texture,
            denoised,
            params,
            lines,
            colors,
            colors_for: Mutex::new(None),
            masks,
            healing,
            healed,
            changes: AtomicU64::new(0),
            shown: Mutex::new(None),
            lenses: Arc::default(),
        }
    }

    /// For [`Shown`].
    fn canvas(&self, [width, height]: [u32; 2]) -> (wgpu::Texture, wgpu::BindGroup) {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shown"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.pipelines.screen,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shown"),
            layout: &self.pipelines.again.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())),
            }],
        });
        (texture, group)
    }

    /// Room for `count` masks, which are empty at first.
    fn mask_layers(&self, bound: Bound, [width, height]: [u32; 2], count: usize) -> MaskLayers {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("masks"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: count.max(1) as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let masks_view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let colors_view = bound.colors.create_view(&Default::default());
        let lines_view = bound.lines.create_view(&Default::default());
        let texture_view = bound.texture.create_view(&Default::default());
        let denoised_view = bound.denoised.unwrap_or(bound.texture);
        let denoised_view = denoised_view.create_view(&Default::default());
        // Each pipeline has its own automatic layout, so each needs its own group.
        let bind_group = |pipeline: &wgpu::RenderPipeline| {
            let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
            use wgpu::BindingResource::{Sampler, TextureView};
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("image"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    entry(0, bound.params.as_entire_binding()),
                    entry(1, TextureView(&texture_view)),
                    entry(2, Sampler(&self.pipelines.pixel_sampler)),
                    entry(3, Sampler(&self.pipelines.smooth_sampler)),
                    entry(4, TextureView(&denoised_view)),
                    entry(5, TextureView(&colors_view)),
                    entry(6, TextureView(&masks_view)),
                    entry(7, TextureView(&lines_view)),
                ],
            })
        };
        MaskLayers {
            draw_group: bind_group(&self.pipelines.draw),
            export_group: bind_group(&self.pipelines.export),
            texture,
            drawn: vec![Vec::new(); count],
            guide: None,
        }
    }

    /// Room for at least `count` masks. Those that are there already stay.
    fn more_layers(&self, bound: Bound, size: [u32; 2], count: usize, old: &MaskLayers) -> MaskLayers {
        // For a few more, or each new mask would copy all others.
        let mut new = self.mask_layers(bound, size, count.next_multiple_of(4).min(mask::MAX_MASKS));
        if !old.drawn.is_empty() {
            let mut encoder = self.device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_texture(old.texture.as_image_copy(), new.texture.as_image_copy(), old.texture.size());
            self.queue.submit([encoder.finish()]);
            new.drawn[..old.drawn.len()].clone_from_slice(&old.drawn);
        }
        new
    }

    pub(crate) fn fill_mips(&self, texture: &wgpu::Texture) {
        let pipeline = match texture.format() {
            RAW_FORMAT => &self.pipelines.raw_mips,
            _ => &self.pipelines.picture_mips,
        };
        let level = |n| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: n,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        for n in 1..texture.mip_level_count() {
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mip"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&level(n - 1)),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.pipelines.smooth_sampler),
                    },
                ],
            });
            let target = level(n);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mip"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
    }

    /// The finished photo at full size: cropped, upright, sRGB. Blocks until the GPU is done.
    /// Don't call it on an image that is also on screen, because they share their parameters.
    pub fn render(&self, image: &GpuImage, edits: &Edits) -> Result<image::RgbImage> {
        self.render_in(image, edits, Space::Srgb)
    }

    /// The same in another color space.
    pub fn render_in(&self, image: &GpuImage, edits: &Edits, space: Space) -> Result<image::RgbImage> {
        image.heal(self, &edits.spots)?;
        self.render_at(image, edits, edits.crop.output_size(image.size()), space)
    }

    /// The same with 16 bits per channel, passed on a few rows at a time, because a whole photo
    /// takes 200 MB. It has no dither: 16 bits are finer than anything that could show.
    pub fn render_deep(
        &self,
        image: &GpuImage,
        edits: &Edits,
        space: Space,
        mut rows: impl FnMut(&[u16]) -> Result<()>,
    ) -> Result<()> {
        /// 16-bit floats would only have 11 bits in the bright half.
        const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
        /// Fewer than in [`Gpu::render_at`], because each takes four times the room.
        const ROWS: u32 = 256;
        image.heal(self, &edits.spots)?;
        let display = space.display();
        let [width, height] = edits.crop.output_size(image.size());
        let extent = |height| wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let strip_rows = ROWS.min(height);
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("deep export"),
            size: extent(strip_rows),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut strips = Strips::new(self, width, 16, strip_rows);
        let row_bytes = strips.row_bytes as usize;
        let mut arrived = |bytes: &[u8]| {
            let mut pixels = vec![0; bytes.len() / row_bytes * width as usize * 3];
            pixels.par_chunks_mut(width as usize * 3).zip(bytes.par_chunks(row_bytes)).for_each(|(to, from)| {
                let from: &[[f32; 4]] = bytemuck::cast_slice(&from[..width as usize * 16]);
                for (to, from) in to.as_chunks_mut::<3>().0.iter_mut().zip(from) {
                    *to = [from[0], from[1], from[2]].map(|v| (v * 65535.0 + 0.5) as u16);
                }
            });
            rows(&pixels)
        };
        let pipeline = self.pipelines.deep.get_or_init(|| {
            let shader = self.device.create_shader_module(wgpu::include_wgsl!("image.wgsl"));
            self.drawing(&shader, "fs", FORMAT)
        });
        let texture_view = image.texture.create_view(&Default::default());
        let denoised = image.denoised.as_ref().unwrap_or(&image.texture);
        let denoised_view = denoised.create_view(&Default::default());
        let colors_view = image.colors.create_view(&Default::default());
        let lines_view = image.lines.texture.create_view(&Default::default());

        for top in (0..height).step_by(strip_rows as usize) {
            let part = View {
                min: [0.0, top as f32 / height as f32],
                size: [1.0, strip_rows as f32 / height as f32],
            };
            image.prepare(self, part, edits, Overlay::Nothing, Target { is_linear: false, display: display.clone() }).1?;
            let masks = image.masks.lock().unwrap_or_else(|e| e.into_inner()).texture.clone();
            let masks_view = masks.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            });
            let mut encoder = self.device.create_command_encoder(&Default::default());
            // The shader leaves out what is outside of the photo, and the last strip would show there.
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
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
            use wgpu::BindingResource::{Sampler, TextureView};
            // The same as in `mask_layers`.
            let bindings = [
                (0, image.params.as_entire_binding()),
                (1, TextureView(&texture_view)),
                (2, Sampler(&self.pipelines.pixel_sampler)),
                (3, Sampler(&self.pipelines.smooth_sampler)),
                (4, TextureView(&denoised_view)),
                (5, TextureView(&colors_view)),
                (6, TextureView(&masks_view)),
                (7, TextureView(&lines_view)),
            ];
            self.draw(&mut encoder, pipeline, &view, [0, 0, width, strip_rows], &bindings);
            strips.send(self, encoder, &target, strip_rows.min(height - top), &mut arrived)?;
        }
        strips.finish(self, arrived)
    }

    /// The same, shrunk so that the longer side has at most `edge` pixels. On the thread that draws
    /// the window this is fine for the open photo too: painting it sets the parameters again.
    pub fn render_small(
        &self,
        image: &GpuImage,
        edits: &Edits,
        edge: u32,
    ) -> Result<image::RgbImage> {
        let size = edits.crop.output_size(image.size());
        let scale = (edge as f32 / size[0].max(size[1]) as f32).min(1.0);
        let size = size.map(|v| ((v as f32 * scale).round() as u32).max(1));
        self.render_at(image, edits, size, Space::Srgb)
    }

    fn render_at(&self, image: &GpuImage, edits: &Edits, size: [u32; 2], space: Space) -> Result<image::RgbImage> {
        self.checked(|| self.render_strips(image, edits, size, space))
    }

    fn render_strips(
        &self,
        image: &GpuImage,
        edits: &Edits,
        [width, height]: [u32; 2],
        space: Space,
    ) -> Result<image::RgbImage> {
        let display = space.display();
        let extent = |height| wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let strip_rows = EXPORT_ROWS.min(height);
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("export"),
            size: extent(strip_rows),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: EXPORT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut strips = Strips::new(self, width, 4, strip_rows);
        let row_bytes = strips.row_bytes as usize;

        let line = width as usize * 3;
        let mut pixels = vec![0; line * height as usize];
        let mut places = pixels.chunks_mut(line * strip_rows as usize);
        let mut arrived = |bytes: &[u8]| {
            let strip = places.next().context("The export came out too long")?;
            strip.par_chunks_mut(line).zip(bytes.par_chunks(row_bytes)).for_each(|(to, from)| {
                for (to, from) in to.as_chunks_mut::<3>().0.iter_mut().zip(from.as_chunks::<4>().0) {
                    *to = [from[0], from[1], from[2]];
                }
            });
            Ok(())
        };
        for top in (0..height).step_by(strip_rows as usize) {
            let part = View {
                min: [0.0, top as f32 / height as f32],
                size: [1.0, strip_rows as f32 / height as f32],
            };
            image.prepare(self, part, edits, Overlay::Nothing, Target { is_linear: false, display: display.clone() }).1?;
            let group = image.masks.lock().unwrap_or_else(|e| e.into_inner()).export_group.clone();
            let mut encoder = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("export"),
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
                pass.set_pipeline(&self.pipelines.export);
                pass.set_bind_group(0, &group, &[]);
                pass.draw(0..3, 0..1);
            }
            strips.send(self, encoder, &target, strip_rows.min(height - top), &mut arrived)?;
        }
        strips.finish(self, arrived)?;
        image::RgbImage::from_raw(width, height, pixels).context("The export came out incomplete")
    }

    /// From now on, draw the window for this monitor. `None` is an ordinary one with sRGB.
    pub fn set_display(&self, display: Option<Arc<Display>>) {
        *self.display.lock().unwrap_or_else(|e| e.into_inner()) = display;
    }

    /// Paint `image` into `rect`. Parts of `rect` outside the image are left untouched.
    pub fn paint(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        image: &Arc<GpuImage>,
        view: View,
        edits: Edits,
        overlay: Overlay,
    ) {
        painter.add(egui_wgpu::Callback::new_paint_callback(
            rect,
            Draw {
                rect,
                clip: painter.clip_rect(),
                image: image.clone(),
                gpu: self.clone(),
                view,
                edits,
                overlay,
            },
        ));
    }
}

struct Draw {
    rect: egui::Rect,
    clip: egui::Rect,
    image: Arc<GpuImage>,
    gpu: Gpu,
    view: View,
    edits: Edits,
    overlay: Overlay,
}

impl CallbackTrait for Draw {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        _resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let display = self.gpu.display.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let target = Target { is_linear: self.gpu.pipelines.linear_target, display };
        // The same as `paint` gets from egui.
        let pixels = |rect| in_pixels(egui::epaint::ViewportInPixels::from_points(rect, screen.pixels_per_point, screen.size_in_pixels));
        let (all, seen) = (pixels(&self.rect), pixels(&self.clip));
        if let Some([x, y, width, height]) = self.view.covers(all, seen) {
            // A widget never starts outside of the window.
            let area = [x - all[0] as u32, y - all[1] as u32, width, height];
            self.image.show(&self.gpu, ([all[2] as u32, all[3] as u32], area), self.view, &self.edits, self.overlay, target);
        }
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _resources: &CallbackResources,
    ) {
        let (all, seen) = (in_pixels(info.viewport_in_pixels()), in_pixels(info.clip_rect_in_pixels()));
        let Some([x, y, width, height]) = self.view.covers(all, seen) else { return };
        // egui sets its own again for whatever comes next.
        pass.set_scissor_rect(x, y, width, height);
        if let Some(shown) = &*self.image.shown.lock().unwrap_or_else(|e| e.into_inner()) {
            pass.set_pipeline(&self.gpu.pipelines.again);
            pass.set_bind_group(0, &shown.group, &[]);
        } else {
            let masks = self.image.masks.lock().unwrap_or_else(|e| e.into_inner());
            pass.set_pipeline(&self.gpu.pipelines.draw);
            pass.set_bind_group(0, &masks.draw_group, &[]);
        }
        pass.draw(0..3, 0..1);
    }
}

/// Left, top, width and height.
fn in_pixels(place: egui::epaint::ViewportInPixels) -> [i32; 4] {
    [place.left_px, place.top_px, place.width_px, place.height_px]
}

#[cfg(test)]
mod tests {
    use half::f16;

    use super::*;
    use crate::crop::Crop;
    use crate::edits::{Curves, Points};
    use crate::heal::{Repair, Spot};
    use crate::mask::{Adjust, Brightness, ColorRange, How, Radial, Shape};
    use crate::raw::RawFrame;

    /// A raw with gradients in every channel, stored sideways.
    fn frame() -> RawFrame {
        let (width, height) = (64, 48);
        let pixels = (0..width * height).map(|i| {
            let (x, y) = ((i % width) as f32 / 63.0, (i / width) as f32 / 47.0);
            // Squared for more dark values, and starting below black like real noise.
            [x * x - 0.01, y * y, (1.0 - x) * y, 0.0].map(f16::from_f32)
        });
        RawFrame {
            width,
            height,
            pixels: pixels.collect(),
            color: ColorParams {
                wb: [2.0, 1.0, 1.5, 1.0],
                cam_to_srgb: [
                    [1.6, -0.5, -0.1, 0.0],
                    [-0.2, 1.5, -0.3, 0.0],
                    [0.0, -0.4, 1.4, 0.0],
                ],
                scene_linear: true,
                ..ColorParams::PICTURE
            },
            orientation: Flips {
                transpose: true,
                horizontal: false,
                vertical: true,
            },
            camera: String::new(),
        }
    }

    impl Gpu {
        pub(crate) fn upload_frame(&self, frame: &RawFrame) -> Result<GpuImage> {
            let texture = self.texture(frame.width, frame.height, RAW_FORMAT)?;
            self.write_rows(&texture, 0, bytemuck::cast_slice(&frame.pixels))?;
            self.finish(texture, frame.color, frame.orientation)
        }
    }

    impl GpuImage {
        pub(crate) fn noise(&self) -> Noise {
            self.noise
        }
    }

    fn upload(gpu: &Gpu, frame: &RawFrame) -> GpuImage {
        let mut image = gpu.upload_frame(frame).unwrap();
        image.noise = [0.01; 2];
        image
    }

    #[test]
    fn sharpening_can_be_wide_and_leave_even_areas_alone() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        // An edge in the middle, and a faint pattern on both sides.
        let picture = image::RgbImage::from_fn(200, 60, |x, y| {
            let pattern = [0, 4][((x / 2 + y / 2) % 2) as usize];
            image::Rgb([if x < 100 { 90 } else { 170 } + pattern; 3])
        });
        let image = gpu.upload_picture(image::DynamicImage::from(picture)).unwrap();
        let render = |sharpness, radius, masking| {
            let sharpening = crate::edits::Sharpening { radius, masking };
            let picture = gpu.render(&image, &Edits { sharpness, sharpening, ..Default::default() }).unwrap();
            let row = |y: u32| (0..200).map(move |x| (x, y));
            let at = |(x, y): (u32, u32)| i32::from(picture.get_pixel(x, y).0[1]);
            // How strong the pattern is, and how far bright the edge reaches.
            let pattern = row(30).filter(|p| (20..60).contains(&p.0)).map(at);
            let halo: i32 = row(30).chain(row(32)).filter(|p| (100..104).contains(&p.0)).map(at).sum();
            (pattern.clone().max().unwrap() - pattern.min().unwrap(), halo / 8)
        };
        let (plain, narrow, wide) = (render(0.0, 1.0, 0.0), render(80.0, 1.0, 0.0), render(80.0, 3.0, 0.0));
        let masked = render(80.0, 1.0, 60.0);
        assert!(narrow.0 > plain.0 + 1 && narrow.1 > plain.1, "{plain:?} {narrow:?}");
        assert!(wide.1 > narrow.1 + 3, "{narrow:?} {wide:?}");
        assert!(masked.0 <= plain.0 + 1 && masked.1 >= narrow.1 - 2, "{plain:?} {narrow:?} {masked:?}");
    }

    #[test]
    fn seams_next_to_bright_things_lose_their_color_and_nothing_else_does() {
        let Ok(gpu) = Gpu::headless() else { return };
        const PURPLE: [u8; 3] = [90, 50, 150];
        const GREEN: [u8; 3] = [60, 140, 70];
        // White and black with a purple and a green seam between, then both colors on their own.
        let picture = image::RgbImage::from_fn(400, 60, |x, _| {
            image::Rgb(match x {
                0..100 => [250; 3],
                100..103 => PURPLE,
                103..150 => [15; 3],
                150..153 => GREEN,
                153..250 => [250; 3],
                250..325 => PURPLE,
                _ => GREEN,
            })
        });
        let image = gpu.upload_picture(picture.into()).unwrap();
        let color = |defringe, x| {
            let edits = Edits { defringe, ..Default::default() };
            let shown = gpu.render(&image, &edits).unwrap().get_pixel(x, 30).0;
            shown.iter().max().unwrap() - shown.iter().min().unwrap()
        };
        let nothing = crate::edits::Defringe::default();
        for (defringe, taken, kept) in [
            (crate::edits::Defringe { purple: 100.0, ..nothing }, 101, 151),
            (crate::edits::Defringe { green: 100.0, ..nothing }, 151, 101),
        ] {
            assert!(
                color(nothing, taken) > 70 && color(defringe, taken) < 8,
                "{}",
                color(defringe, taken)
            );
            // Also at the edge of large things with such a color.
            for x in [kept, 251, 290, 360, 50, 125] {
                assert_eq!(color(defringe, x), color(nothing, x), "{x}");
            }
        }
    }

    /// What [`Draw`] puts into the window has to be the same as if it was worked out in each frame.
    #[test]
    fn a_photo_is_shown_again_only_if_nothing_changed() {
        let Ok(gpu) = Gpu::headless() else { return };
        type Way = (([u32; 2], [u32; 4]), View, Edits, Overlay, Target);
        let show = |image: &GpuImage, (place, view, edits, overlay, target): &Way| {
            image.show(&gpu, *place, *view, edits, *overlay, target.clone())
        };
        let pixels = |image: &GpuImage| {
            let texture = image.shown.lock().unwrap().as_ref().unwrap().texture.clone();
            let mut strips = Strips::new(&gpu, texture.width(), 4, texture.height());
            strips.send(&gpu, gpu.device.create_command_encoder(&Default::default()), &texture, texture.height(), |_| Ok(())).unwrap();
            let mut all = Vec::new();
            strips.finish(&gpu, |bytes| {
                all = bytes.to_vec();
                Ok(())
            }).unwrap();
            all
        };
        let clean = || {
            let mut other = frame();
            other.pixels.iter_mut().for_each(|px| px[1] = f16::from_f32(0.3));
            let texture = gpu.texture(other.width, other.height, RAW_FORMAT).unwrap();
            gpu.write_rows(&texture, 0, bytemuck::cast_slice(&other.pixels)).unwrap();
            gpu.fill_mips(&texture);
            texture
        };
        let new = || gpu.with_denoised(&upload(&gpu, &frame()), clean()).unwrap();
        let mask = |x: f32, exposure: f32| {
            let part = Part { how: How::Add, inverted: false, shape: Shape::Linear { full: [x, 0.5], none: [x + 0.3, 0.5] } };
            Mask { parts: vec![part], adjust: Adjust { exposure, ..Default::default() }, ..Default::default() }
        };
        let masks = |masks: Vec<Mask>| Edits { masks: Masks::new(masks), ..Default::default() };
        let display = Display { matrix: [[0.8, 0.2, 0.0], [0.0, 1.0, 0.0], [0.0, 0.1, 0.9]], power: Some(2.2), curve: [[0.0; 4]; display::STEPS] };
        let all = View { min: [0.0; 2], size: [1.0; 2] };
        let place = ([90, 120], [0, 0, 90, 120]);
        let usual: Way = (place, all, Edits::default(), Overlay::Nothing, Target::default());
        let edited = |edits: Edits| Way::clone(&(place, all, edits, Overlay::Nothing, Target::default()));
        let mut style = Style::default();
        style.profile = Name::new("film:kodak_portra_400");
        let ways: Vec<(&str, Way)> = vec![
            ("the start", usual.clone()),
            ("the view", (place, View { min: [0.2, 0.1], size: [0.5; 2] }, Edits::default(), Overlay::Nothing, Target::default())),
            ("the size", (([60, 80], [0, 0, 60, 80]), all, Edits::default(), Overlay::Nothing, Target::default())),
            ("the part of it", (([60, 80], [30, 0, 30, 80]), all, Edits::default(), Overlay::Nothing, Target::default())),
            ("back", usual.clone()),
            ("the exposure", edited(Edits { exposure: 1.0, ..Default::default() })),
            ("the light", edited(Edits { temperature: 50.0, ..Default::default() })),
            ("the grid", edited(Edits { contrast: 50.0, ..Default::default() })),
            ("the film", edited(Edits { style, ..Default::default() })),
            ("the AI", edited(Edits { ai_denoise: 70.0, ..Default::default() })),
            ("the crop", edited(Edits { crop: Crop { angle: 10.0, rect: [0.2, 0.2, 0.8, 0.8], ..Default::default() }, ..Default::default() })),
            ("a mask", edited(masks(vec![mask(0.3, 1.0)]))),
            ("its place", edited(masks(vec![mask(0.5, 1.0)]))),
            ("its strength", edited(masks(vec![mask(0.5, -1.0)]))),
            ("another", edited(masks(vec![mask(0.5, -1.0), mask(0.1, 2.0)]))),
            ("the mask in red", (place, all, masks(vec![mask(0.5, -1.0), mask(0.1, 2.0)]), Overlay::Mask(1), Target::default())),
            ("clipping", (place, all, Edits { exposure: 2.0, ..Default::default() }, Overlay::Clipping, Target::default())),
            ("shadows, which need the lines", edited(Edits { shadows: 80.0, ..Default::default() })),
            ("the monitor", (place, all, Edits::default(), Overlay::Nothing, Target { is_linear: false, display: Some(Arc::new(display)) })),
            ("before", usual.clone()),
        ];
        let image = new();
        let mut last = Vec::new();
        for (what, way) in &ways {
            assert!(show(&image, way), "{what} changes the photo");
            assert!(!show(&image, way) && !show(&image, way), "{what}: once is enough");
            let now = pixels(&image);
            assert!(now != last, "{what} can be seen");
            let fresh = new();
            show(&fresh, way);
            assert!(now == pixels(&fresh), "{what} is up to date");
            last = now;
        }
        // The lines are worked out for the one that is shown next to it, and change the texture of both.
        let image = new();
        let twin = gpu.twin(&image);
        assert!(show(&image, &usual) && !show(&image, &usual));
        assert!(show(&twin, &edited(Edits { shadows: 80.0, ..Default::default() })));
        assert!(show(&image, &usual) && !show(&image, &usual), "the lines");
        // The pixels of the photo itself, also for both.
        assert!(show(&twin, &usual));
        let before = pixels(&twin);
        let spot = Spot { dabs: Arc::new(vec![[0.5, 0.5]]), radius: 0.2, repair: Repair::Clone, source: Some([0.3, 0.0]), opacity: 100.0, ..Default::default() };
        let spots = Spots::new(vec![spot]);
        image.heal(&gpu, &spots).unwrap();
        for image in [&image, &twin] {
            assert!(show(image, &usual) && !show(image, &usual), "healing");
        }
        assert!(pixels(&twin) != before);
        // Drawing the same photo for something else in between.
        let again = pixels(&image);
        gpu.render(&image, &Edits { contrast: -80.0, spots, ..Default::default() }).unwrap();
        show(&image, &usual);
        assert!(pixels(&image) == again);
    }

    #[test]
    fn only_the_photo_is_drawn() {
        let widget = [100, 50, 1000, 500];
        let all = [0, 0, 1200, 700];
        // An upright photo in the middle, with the margin of the shader.
        let view = View { min: [-1.0, 0.0], size: [3.0, 1.0] };
        let [x, y, width, height] = view.covers(widget, all).unwrap();
        assert!((432..=433).contains(&x) && (767..=768).contains(&(x + width)), "{x} {width}");
        assert!((49..=50).contains(&y) && (550..=551).contains(&(y + height)), "{y} {height}");
        // Magnified, it fills all that can be seen, and next to it there is nothing.
        let near = View { min: [0.4, 0.4], size: [0.1, 0.1] };
        assert_eq!(near.covers(widget, [150, 60, 200, 100]), Some([150, 60, 200, 100]));
        assert_eq!(View { min: [2.0, 0.0], size: [1.0, 1.0] }.covers(widget, all), None);
    }

    #[test]
    fn the_grid_only_changes_with_the_light_for_camera_profiles() {
        let Ok(gpu) = Gpu::headless() else { return };
        let image = upload(&gpu, &frame());
        let mut film = Edits::default();
        film.style.profile = Name::new("film:kodak_portra_400");
        for edits in [Edits::default(), film] {
            let grid = |edits: &Edits| {
                gpu.render(&image, edits).unwrap();
                let made_with = image.colors_for.lock().unwrap().clone().unwrap().0;
                made_with
            };
            let before = grid(&edits);
            assert!(grid(&Edits { temperature: 40.0, tint: -20.0, ..edits.clone() }) == before);
            assert!(grid(&Edits { contrast: 40.0, ..edits.clone() }) != before);
        }
    }

    #[test]
    fn new_masks_keep_the_layers_of_the_others() {
        let Ok(gpu) = Gpu::headless() else { return };
        let mask = |x: f32| {
            let radial = Radial { center: [x, 0.5], radii: [0.2, 0.2], angle: 0.0, feather: 50.0 };
            let part = Part { how: How::Add, inverted: false, shape: Shape::Radial(radial) };
            let adjust = Adjust { exposure: 1.0, ..Default::default() };
            Mask { parts: vec![part], adjust, ..Default::default() }
        };
        let with = |count: usize| {
            let mut edits = Edits::default();
            edits.masks.edit().extend((0..count).map(|i| mask(i as f32 / 6.0)));
            edits
        };
        let image = upload(&gpu, &frame());
        for count in [1, 2, 5, 6, 3] {
            let expected = gpu.render(&upload(&gpu, &frame()), &with(count)).unwrap();
            assert!(gpu.render(&image, &with(count)).unwrap() == expected, "{count}");
        }
    }

    /// For each file with a version of image.wgsl, like `LATENT_SHADERS="src/image.wgsl|FILE"`. DirectX takes the
    /// longest, and at every start: `WGPU_BACKEND=dx12`.
    #[test]
    #[ignore = "measures"]
    fn how_long_the_shader_takes_to_compile() {
        let gpu = Gpu::headless().unwrap();
        for path in std::env::var("LATENT_SHADERS").unwrap().split('|') {
            // The second one only has another format, and wgpu knows the shader already.
            for format in [wgpu::TextureFormat::Bgra8Unorm, EXPORT_FORMAT] {
                let source = std::fs::read_to_string(path).unwrap();
                let source = wgpu::ShaderSource::Wgsl(source.into());
                let start = Instant::now();
                let shader = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source });
                gpu.drawing(&shader, "fs", format);
                println!("{path}, {format:?}: {} ms", start.elapsed().as_millis());
            }
        }
    }

    /// Opens a graphics card of its own, which tests at the same time shouldn't.
    #[test]
    #[ignore = "opens a second device"]
    fn errors_of_the_graphics_card_dont_end_the_program() {
        let gpu = Gpu::open().unwrap();
        let (tx, said) = mpsc::channel();
        gpu.keep_going(move |why| tx.send(why).unwrap());
        let too_large = || {
            let size = wgpu::Extent3d { width: 1 << 20, height: 4, depth_or_array_layers: 1 };
            let _ = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: RAW_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
        };
        too_large();
        too_large();
        let all: Vec<String> = said.try_iter().collect();
        assert!(all.len() == 1 && all[0].starts_with("The graphics card can't do this"), "once in a while: {all:?}");
        assert!(gpu.checked(|| Ok(too_large())).is_err(), "and files aren't made of it");
        assert!(said.try_recv().is_err());
        // It still works.
        gpu.render(&upload(&gpu, &frame()), &Edits::default()).unwrap();
    }

    #[test]
    fn shader_matches_the_cpu() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let frame = frame();
        let strong = Edits {
            exposure: 0.7,
            contrast: 30.0,
            highlights: -80.0,
            shadows: 60.0,
            whites: 20.0,
            blacks: -30.0,
            temperature: 25.0,
            tint: -15.0,
            vibrance: 40.0,
            saturation: 10.0,
            ..Default::default()
        };
        let opposite = Edits {
            exposure: -1.0,
            highlights: 70.0,
            shadows: -50.0,
            blacks: 40.0,
            vibrance: -60.0,
            ..Default::default()
        };
        let mut colorful = Edits {
            dehaze: 30.0,
            ..Default::default()
        };
        colorful.mixer.hue[1] = 60.0;
        colorful.mixer.luminance[5] = -50.0;
        colorful.calibration.hue = [30.0, -40.0, -80.0];
        colorful.calibration.saturation = [-20.0, 10.0, 30.0];
        colorful.grading.shadows.hue = 200.0;
        colorful.grading.shadows.saturation = 40.0;
        let mut points = Edits::default();
        points.point_colors = vec![crate::edits::PointColor {
            color: [0.3, 0.5, 0.6],
            hue: 100.0,
            saturation: 60.0,
            luminance: -50.0,
            range: 60.0,
        }];
        // Masks that do a lot of everything, on top of settings for the whole photo.
        let mask = |shape, adjust| Mask {
            parts: vec![Part { how: How::Add, inverted: false, shape }],
            adjust,
            ..Default::default()
        };
        let mut masked = Edits { highlights: -50.0, contrast: 10.0, ..Default::default() };
        masked.masks = Masks::new(vec![
            mask(
                Shape::Linear { full: [0.1, 0.0], none: [0.9, 0.6] },
                Adjust {
                    exposure: -0.8,
                    highlights: 90.0,
                    shadows: 40.0,
                    temperature: 60.0,
                    tint: 30.0,
                    saturation: 50.0,
                    ..Default::default()
                },
            ),
            mask(
                Shape::Radial(Radial {
                    center: [0.6, 0.4],
                    radii: [0.5, 0.3],
                    angle: 30.0,
                    feather: 80.0,
                }),
                Adjust {
                    contrast: 60.0,
                    whites: 30.0,
                    blacks: -40.0,
                    dehaze: 30.0,
                    saturation: -90.0,
                    ..Default::default()
                },
            ),
        ]);
        // Curves and turned colors, where two masks overlap.
        let through = |points: &[[f32; 2]]| Points::new(points.iter().copied());
        let bright = Curves { all: through(&[[0.0, 0.1], [0.4, 0.55], [1.0, 0.95]]), ..Default::default() };
        let tinted = Curves {
            all: through(&[[0.0, 0.0], [0.5, 0.35], [1.0, 1.0]]),
            red: through(&[[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]),
            blue: through(&[[0.0, 0.2], [1.0, 0.8]]),
            ..Default::default()
        };
        let mut curved = Edits { saturation: 20.0, ..Default::default() };
        curved.masks = Masks::new(vec![
            mask(
                Shape::Linear { full: [0.1, 0.0], none: [0.9, 0.6] },
                Adjust { curves: bright, hue: 70.0, ..Default::default() },
            ),
            mask(
                Shape::Linear { full: [0.9, 0.9], none: [0.2, 0.3] },
                Adjust { curves: tinted, hue: -120.0, saturation: 20.0, ..Default::default() },
            ),
        ]);
        // These look at the photo, but not at what the settings do to it.
        let mut ranges = Edits { exposure: 1.5, saturation: -20.0, ..Default::default() };
        let bright = Brightness { from: 60.0, to: 90.0, soft_below: 40.0, soft_above: 30.0 };
        let samples = vec![[0.1, 0.6, 0.2, 0.7], [0.7, 0.2, 0.75, 0.3]];
        ranges.masks = Masks::new(vec![
            // Nothing that makes a tiny difference in weight visible: the photo they look at has 8
            // bits, and can be off by one.
            mask(Shape::Brightness(bright), Adjust { exposure: -1.0, ..Default::default() }),
            mask(
                Shape::Color(ColorRange { samples, range: 70.0 }),
                Adjust { exposure: 1.0, ..Default::default() },
            ),
        ]);
        let before = Edits { clip_highlights: true, ..strong.clone() };
        let alone = Edits { plain_regions: true, ..strong.clone() };
        let mut film = Edits { contrast: 20.0, saturation: 10.0, ..Default::default() };
        (film.style.profile, film.style.amount) = (crate::edits::Name::new("film:kodak_portra_400"), 80.0);
        // Only the shader has the rest.
        film.style.film = crate::edits::Emulsion { exposure: 1.0, grain: 0.0, glow: 0.0, softness: 0.0 };
        for edits in [Edits::default(), strong, before, alone, opposite, colorful, points, masked, curved, ranges, film] {
            // The CPU looks at one pixel at a time, so it can't sharpen.
            let edits = Edits { plain_sharpness: true, plain_color: true, ..edits };
            let drawn = gpu.render(&upload(&gpu, &frame), &edits).unwrap();
            let expected = frame.render(10_000, &edits);
            assert_eq!(drawn.dimensions(), (48, 64));
            assert_eq!(drawn.dimensions(), expected.dimensions());
            let mut differences: Vec<u8> = drawn
                .iter()
                .zip(expected.iter())
                .map(|(a, b)| a.abs_diff(*b))
                .collect();
            differences.sort_unstable();
            // Between the points of the grid, dehaze is a bit off where it reaches black.
            let limit = if edits.dehaze == 0.0 && edits.masks.is_empty() { 2 } else { 4 };
            if edits.point_colors.is_empty() && edits.style.profile.is_empty() {
                assert!(*differences.last().unwrap() <= limit, "{edits:?}");
            } else {
                // These and films make colors that sRGB just can't show. There a channel ends at 0, and what is
                // left of it next to strong others can be off by more, but nobody sees that:
                // a distance of 0.02 is about the least that can be seen.
                let lab = |px: &image::Rgb<u8>| {
                    let rgb = px.0.map(|v| crate::look::decode(f32::from(v) / 255.0));
                    crate::table::to_oklab(rgb)
                };
                for (a, b) in drawn.pixels().zip(expected.pixels()) {
                    let distance = lab(a).iter().zip(lab(b)).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
                    let limit = if edits.point_colors.is_empty() { 0.015 } else { 0.01 };
                    assert!(distance < limit, "{a:?} {b:?} {distance}");
                }
            }
            // Films bend colors more than anything else, and this photo has only strong ones.
            let share = if edits.style.profile.is_empty() { 99 } else { 95 };
            assert!(differences[differences.len() * share / 100] <= 1, "{edits:?}");
        }
    }

    #[test]
    fn other_color_spaces_match_the_cpu_and_have_more_colors() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let frame = frame();
        let mut colorful = Edits { dehaze: 20.0, saturation: 30.0, ..Default::default() };
        colorful.mixer.hue[1] = 60.0;
        colorful.curves.all = Points::new([[0.0, 0.05], [0.5, 0.6], [1.0, 1.0]]);
        let mut masked = Edits::default();
        let adjust = Adjust { contrast: 40.0, whites: 20.0, hue: 60.0, saturation: 40.0, ..Default::default() };
        let curves = Curves { all: Points::new([[0.0, 0.1], [0.4, 0.5], [1.0, 0.9]]), ..Default::default() };
        let whole = Shape::Linear { full: [0.9, 0.9], none: [0.0, 0.0] };
        masked.masks = Masks::new(vec![Mask {
            parts: vec![Part { how: How::Add, inverted: false, shape: whole }],
            adjust: Adjust { curves, ..adjust },
            ..Default::default()
        }]);
        for edits in [Edits::default(), Edits { highlights: -80.0, ..Default::default() }, colorful, masked] {
            let edits = Edits { plain_sharpness: true, plain_color: true, ..edits };
            for space in [Space::P3, Space::ProPhoto] {
                let image = upload(&gpu, &frame);
                let drawn = gpu.render_in(&image, &edits, space).unwrap();
                let expected = frame.render_in(10_000, &edits, space);
                // What is left of a color next to strong others can be off by more, but nobody sees that.
                let lab = |px: &image::Rgb<u8>| {
                    crate::table::to_oklab(px.0.map(|v| crate::look::decode(f32::from(v) / 255.0)))
                };
                let mut distances: Vec<f32> = drawn
                    .pixels()
                    .zip(expected.pixels())
                    .map(|(a, b)| lab(a).iter().zip(lab(b)).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt())
                    .collect();
                distances.sort_unstable_by(f32::total_cmp);
                let at = |share: usize| distances[(distances.len() - 1) * share / 1000];
                eprintln!("{space:?}: {:.4} {:.4} {:.4} {:.4}", at(500), at(950), at(990), at(1000));
                // Most of the frame is colors that no camera sees, and masks make the errors of the grid larger.
                let (most, worst) = if edits == (Edits { plain_sharpness: true, plain_color: true, ..Default::default() }) { (0.01, 0.02) } else { (0.025, 0.07) };
                assert!(at(950) < 0.007 && at(990) < most && at(1000) < worst, "{space:?} {edits:?}");
                // The same photo, limited to sRGB before the last step.
                let display = space.display().unwrap();
                let limited = gpu.render(&image, &edits).unwrap();
                let is_more = |(a, b): (&image::Rgb<u8>, &image::Rgb<u8>)| {
                    let b = display.show(b.0.map(|v| f32::from(v) / 255.0)).map(|v| (v * 255.0) as u8);
                    a.0.iter().zip(b).any(|(a, b)| a.abs_diff(b) > 8)
                };
                let more = drawn.pixels().zip(limited.pixels()).filter(|pair| is_more(*pair)).count();
                assert!(more > 500, "{space:?} {more}");
            }
        }
    }

    /// A photo with a texture, and spots that have to do with each other.
    fn spotted(gpu: &Gpu) -> (GpuImage, Vec<Spot>) {
        let (width, height) = (240u32, 160u32);
        let pixels: Vec<[f16; 4]> = (0..width * height)
            .map(|i| {
                let (x, y) = ((i % width) as f32, (i / width) as f32);
                let v = 0.2 + 0.0005 * x + 0.05 * (x * 0.7 + y * 0.3).sin() * (y * 0.5).cos();
                [v, v * 0.8, v * 0.6, 0.0].map(f16::from_f32)
            })
            .collect();
        let photo = RawFrame { width, height, pixels, ..frame() };
        let spot = |x: f32, y: f32, repair| Spot {
            repair,
            dabs: Arc::new(vec![[x, y], [x + 0.01, y]]),
            radius: 0.03,
            ..Default::default()
        };
        let spots = vec![
            spot(0.3, 0.3, Repair::Remove),
            spot(0.35, 0.33, Repair::Heal),
            spot(0.8, 0.8, Repair::Clone),
            spot(0.33, 0.36, Repair::Remove),
            Spot { source: Some([0.2, 0.1]), ..spot(0.6, 0.7, Repair::Heal) },
            spot(3.0, 3.0, Repair::Remove), // not on the photo
        ];
        (upload(gpu, &photo), spots)
    }

    #[test]
    fn spots_can_be_changed_in_any_order_and_taken_back() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let (image, all) = spotted(&gpu);
        let shown = |image: &GpuImage, spots: &[Spot]| {
            // The surroundings of a spot change with it.
            let edits = Edits { spots: Spots::new(spots.to_vec()), shadows: 80.0, ..Default::default() };
            gpu.render(image, &edits).unwrap()
        };
        let untouched = shown(&image, &[]);
        let once = |spots: &[Spot]| shown(&spotted(&gpu).0, spots);
        let expected = once(&all);
        assert!(expected != untouched);
        assert_eq!(image.healed().failed, 0);
        assert!(shown(&image, &all) == expected);
        // Whatever is changed, it looks like it was made that way.
        for gone in 0..all.len() {
            let mut fewer = all.clone();
            fewer.remove(gone);
            assert!(shown(&image, &fewer) == once(&fewer), "without {gone}");
            let mut other = all.clone();
            other[gone].radius = 0.05;
            assert!(shown(&image, &other) == once(&other), "larger {gone}");
            assert!(shown(&image, &all) == expected, "back to all {gone}");
        }
        assert!(shown(&image, &[]) == untouched);
    }

    #[test]
    fn the_photo_without_noise_gets_the_same_spots() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let (image, all) = spotted(&gpu);
        // Less is done about noise where the AI was.
        let edits = Edits { spots: Spots::new(all), ai_denoise: 100.0, shadows: 80.0, ..Default::default() };
        let edits = Edits { plain_sharpness: true, plain_color: true, ..edits };
        let expected = gpu.render(&image, &edits).unwrap();
        // The same pixels again, once with the spots there already and once before them.
        for heal_first in [true, false] {
            let (image, _) = spotted(&gpu);
            let clean = spotted(&gpu).0.texture;
            if heal_first {
                image.heal(&gpu, &edits.spots).unwrap();
            }
            let both = gpu.with_denoised(&image, clean).unwrap();
            assert!(gpu.render(&both, &edits).unwrap() == expected);
            // For an export, which starts with the photo as it was.
            let copy = both.clean_copy(&gpu).unwrap().unwrap();
            let export = gpu.with_denoised(&spotted(&gpu).0, copy).unwrap();
            let none = Edits { spots: Spots::default(), ..edits.clone() };
            let without = gpu.render(&export, &none).unwrap();
            assert!(without != expected);
            assert!(without == gpu.render(&spotted(&gpu).0, &none).unwrap());
            assert!(gpu.render(&export, &edits).unwrap() == expected);
            assert!(gpu.render(&both, &none).unwrap() == without);
            assert!(image.clean_copy(&gpu).unwrap().is_none(), "this one is only the photo");
        }
    }

    #[test]
    fn the_lens_moves_the_photo_and_its_masks_to_where_the_tools_expect_them() {
        let Ok(gpu) = Gpu::headless() else { return };
        // Upright, the photo is 400 x 600. The dot is small and bright, the rest gray.
        let (width, height) = (600, 400);
        let orientation = Flips { transpose: true, horizontal: false, vertical: true };
        let dot = [0.8, 0.15];
        let stored = orientation.upright_to_stored(dot);
        let pixels = (0..width * height).map(|i| {
            let x = (i % width) as f32 + 0.5 - stored[0] * width as f32;
            let y = (i / width) as f32 + 0.5 - stored[1] * height as f32;
            [if x.hypot(y) < 5.0 { 0.9 } else { 0.05 }; 4].map(f16::from_f32)
        });
        let frame = RawFrame { width, height, pixels: pixels.collect(), orientation, ..frame() };
        let frame = RawFrame { color: ColorParams { scene_linear: true, ..ColorParams::PICTURE }, ..frame };
        let mut image = upload(&gpu, &frame);
        let curve = crate::lens::Curve::new(|r| [1.0 - 0.15 * r * r; 3], |_| 1.0).around([0.48, 0.53]);
        image.lenses = Arc::new(Lenses::new(Default::default(), Some(curve)));

        let mark = [0.3, 0.6];
        let radial = Radial { center: mark, radii: [0.03, 0.02], angle: 0.0, feather: 0.0 };
        let part = Part { how: How::Add, inverted: false, shape: Shape::Radial(radial) };
        let adjust = Adjust { exposure: 4.0, ..Default::default() };
        let mask = Mask { parts: vec![part], adjust, ..Default::default() };
        let edits = Edits { masks: Masks::new(vec![mask]), ..Default::default() };
        let lens = image.upright_lens(&edits).unwrap();
        let picture = gpu.render(&image, &edits).unwrap();
        assert_eq!(picture.dimensions(), (400, 600));
        for (what, place) in [("dot", dot), ("mask", mark)] {
            let expected = lens.corrected(place).map(|v| v as f64);
            let moved = (expected[0] - f64::from(place[0])).hypot(expected[1] - f64::from(place[1]));
            assert!(moved > 0.005, "{what} hardly moves");
            // The middle of what is bright around there.
            let (mut sum, mut total) = ([0.0; 2], 0.0);
            for (x, y, pixel) in picture.enumerate_pixels() {
                let at = [(f64::from(x) + 0.5) / 400.0, (f64::from(y) + 0.5) / 600.0];
                if pixel[1] > 150 && (at[0] - expected[0]).abs() < 0.15 && (at[1] - expected[1]).abs() < 0.15 {
                    sum = [sum[0] + at[0], sum[1] + at[1]];
                    total += 1.0;
                }
            }
            let found = sum.map(|v| v / total);
            let off = ((found[0] - expected[0]) * 400.0).hypot((found[1] - expected[1]) * 600.0);
            assert!(off < 0.7, "{what}: {found:?} instead of {expected:?}");
        }
    }

    #[test]
    fn moving_sliders_keeps_the_masks_and_the_guide() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let image = upload(&gpu, &frame());
        let has_guide = || image.masks.lock().unwrap().guide.is_some();
        let bright = Brightness { from: 60.0, to: 90.0, soft_below: 40.0, soft_above: 30.0 };
        let part = Part { how: How::Add, inverted: false, shape: Shape::Brightness(bright) };
        let mask = Mask { parts: vec![part], ..Default::default() };
        let mut edits = Edits { masks: Masks::new(vec![mask]), ..Default::default() };
        let before = gpu.render(&image, &edits).unwrap();
        assert!(has_guide());
        assert_eq!(before, gpu.render(&image, &Edits::default()).unwrap(), "it does nothing yet");
        // Like when the user holds Before.
        assert!(!has_guide());
        edits.exposure = 1.0;
        edits.masks.edit()[0].adjust.exposure = -1.0;
        let changed = gpu.render(&image, &edits).unwrap();
        assert!(!has_guide(), "the weights are still there");
        assert_eq!(changed, gpu.render(&upload(&gpu, &frame()), &edits).unwrap());
        edits.masks.edit().clear();
        gpu.render(&image, &edits).unwrap();
        assert!(!has_guide());
    }

    #[test]
    fn noise_reduction_smooths_flat_areas_and_keeps_edges() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let mut seed = 1u32;
        let photo = image::RgbImage::from_fn(256, 256, |x, _| {
            let clean = if x < 128 { 80 } else { 170 };
            image::Rgb([0; 3].map(|_: u8| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                clean + (seed >> 24) as u8 % 30 - 15
            }))
        });
        let image = gpu.upload_picture(photo.into()).unwrap();
        let render = |noise| {
            let edits = Edits {
                noise,
                color_noise: noise,
                ..Default::default()
            };
            gpu.render(&image, &edits).unwrap()
        };
        // Mean and standard deviation of green in some columns.
        let stats = |photo: &image::RgbImage, columns: std::ops::Range<u32>| {
            let all = columns.flat_map(|x| (20..236).map(move |y| (x, y)));
            let values: Vec<f32> = all
                .map(|(x, y)| photo.get_pixel(x, y).0[1].into())
                .collect();
            let mean = values.iter().sum::<f32>() / values.len() as f32;
            let squares = values.iter().map(|v| (v - mean).powi(2)).sum::<f32>();
            (mean, (squares / values.len() as f32).sqrt())
        };
        let (before, after) = (render(0.0), render(50.0));
        // A mask over everything does the same, and one below zero takes it back.
        let masked = |all: f32, here: f32| {
            let shape = Shape::Linear { full: [2.0, 0.0], none: [3.0, 0.0] };
            let adjust = Adjust { noise: here, color_noise: here, ..Default::default() };
            let mask = Mask { parts: vec![Part { how: How::Add, inverted: false, shape }], adjust, ..Default::default() };
            let edits = Edits { noise: all, color_noise: all, masks: Masks::new(vec![mask]), ..Default::default() };
            gpu.render(&image, &edits).unwrap()
        };
        assert!(masked(0.0, 50.0) == after && masked(50.0, -50.0) == before);
        let (noisy, clean) = (stats(&before, 20..108), stats(&after, 20..108));
        assert!(clean.1 < noisy.1 / 3.0, "{noisy:?} {clean:?}");
        assert!((clean.0 - noisy.0).abs() < 1.5, "{noisy:?} {clean:?}");
        let (left, right) = (stats(&after, 126..127), stats(&after, 129..130));
        assert!(right.0 - left.0 > 80.0, "{left:?} {right:?}");
    }

    /// A raw with a soft edge and noise on both sides of it, and how strong the noise is in the pixels.
    fn soft_and_noisy(gpu: &Gpu) -> GpuImage {
        let (width, height) = (256u32, 128u32);
        let mut seed = 1u32;
        let mut random = || {
            // The sum of a few is like real noise.
            let one = |_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 16) as f32 / 65535.0 - 0.5
            };
            (0..6).map(one).sum::<f32>() * 2f32.sqrt()
        };
        let pixels = (0..width * height).map(|i| {
            let edge = ((i % width) as f32 - 127.5) / 0.6;
            let light = 0.1 + 0.15 / (1.0 + (-edge).exp());
            [0.5, 1.0, 0.7].map(|v| v * light + 0.004 * (v * light).sqrt() * random())
        });
        let pixels = pixels.map(|[r, g, b]| [r, g, b, 0.0].map(f16::from_f32)).collect();
        let mut image = upload(gpu, &RawFrame { width, height, pixels, orientation: Flips::default(), ..frame() });
        image.noise = [0.004; 2];
        image
    }

    #[test]
    fn raws_start_a_little_sharper_without_colored_spots() {
        let Ok(gpu) = Gpu::headless() else { return };
        let image = soft_and_noisy(&gpu);
        let plain = Edits { plain_sharpness: true, plain_color: true, ..Default::default() };
        // How steep the edge is, and how much brightness and color vary next to it.
        let measure = |edits: &Edits| {
            let picture = gpu.render(&image, edits).unwrap();
            let column = |x: u32| (0..128).map(|y| f32::from(picture.get_pixel(x, y).0[1])).sum::<f32>() / 128.0;
            let varies = |of: &dyn Fn([f32; 3]) -> f32| {
                let places = (150..250).flat_map(|x| (5..120).map(move |y| (x, y)));
                let all: Vec<f32> = places.map(|(x, y)| of(picture.get_pixel(x, y).0.map(f32::from))).collect();
                let mean = all.iter().sum::<f32>() / all.len() as f32;
                (all.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / all.len() as f32).sqrt()
            };
            let bright = |[r, g, b]: [f32; 3]| 0.3 * r + 0.6 * g + 0.1 * b;
            [column(128) - column(127), varies(&bright), varies(&|px| px[0] - px[1])]
        };
        let (before, after) = (measure(&plain), measure(&Edits::default()));
        eprintln!("{before:?} {after:?}");
        assert!(after[0] > before[0] * 1.05, "sharper");
        assert!(after[1] < before[1] * 1.1, "without more noise");
        assert!(after[2] < before[2] * 0.5, "in one color");
        // The sliders say the same, except that they don't look out for noise.
        let numbers = Edits { sharpness: Basics::SHARPNESS, color_noise: Basics::COLOR_NOISE, ..plain.clone() };
        let same = measure(&numbers);
        assert!((same[0] - after[0]).abs() < 0.1 * after[0] && (same[2] - after[2]).abs() < 0.1 * after[2], "{same:?}");
        // And go on from there.
        let more = measure(&Edits { sharpness: 50.0, color_noise: 100.0, ..Default::default() });
        assert!(more[0] > after[0] * 1.03 && more[2] < after[2] * 1.05, "{more:?}");
    }

    /// Something gray and dark with something red and brighter on its right, and noise like at a high ISO, or this
    /// share of it.
    fn at_high_iso(gpu: &Gpu, share: f32) -> GpuImage {
        let (width, height) = (512u32, 256u32);
        let mut seed = 1u32;
        let mut random = || {
            let one = |_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 16) as f32 / 65535.0 - 0.5
            };
            (0..6).map(one).sum::<f32>() * 2f32.sqrt()
        };
        let pixels = (0..width * height).map(|i| {
            let light = if i % width < 256 { [0.01, 0.02, 0.014] } else { [0.12, 0.06, 0.04] };
            light.map(|v: f32| v + share * 0.06 * (v + 0.001).sqrt() * random())
        });
        let pixels = pixels.map(|[r, g, b]| [r, g, b, 0.0].map(f16::from_f32)).collect();
        gpu.upload_frame(&RawFrame { width, height, pixels, orientation: Flips::default(), ..frame() }).unwrap()
    }

    #[test]
    fn raws_at_high_iso_start_clean_and_others_as_before() {
        let Ok(gpu) = Gpu::headless() else { return };
        let old = Edits { fixed_basics: true, ..Default::default() };
        let quiet = at_high_iso(&gpu, 0.05);
        assert!(quiet.noise[1] < 0.004, "{:?}", quiet.noise);
        let [before, after] = [&old, &Edits::default()].map(|edits| gpu.render(&quiet, edits).unwrap());
        assert!(before == after, "at low ISO every pixel stays");

        let noisy = at_high_iso(&gpu, 0.7);
        assert!((0.02..0.03).contains(&noisy.noise[1]), "{:?}", noisy.noise);
        let measure = |edits: &Edits| {
            let picture = gpu.render(&noisy, edits).unwrap();
            let varies = |columns: std::ops::Range<u32>, of: fn([f32; 3]) -> f32| {
                let places = columns.flat_map(|x| (10..246).map(move |y| (x, y)));
                let all: Vec<f32> = places.map(|(x, y)| of(picture.get_pixel(x, y).0.map(f32::from))).collect();
                let mean = all.iter().sum::<f32>() / all.len() as f32;
                (mean, (all.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / all.len() as f32).sqrt())
            };
            let red = |[r, g, _]: [f32; 3]| r - g;
            let bright = |[r, g, b]: [f32; 3]| 0.3 * r + 0.6 * g + 0.1 * b;
            // How red it is far from the edge and next to it, then how much color and brightness vary.
            let redness = [20..230, 250..254, 258..262, 282..492].map(|columns| varies(columns, red).0);
            // Compared to how bright it is, or grain would count as well where there is a color.
            let hue = |[r, g, b]: [f32; 3]| 100.0 * (r - g) / (r + g + b + 1.0);
            let spots = [varies(20..230, hue).1, varies(282..492, hue).1];
            (redness, spots, [varies(20..230, bright).1, varies(282..492, bright).1])
        };
        let (before, after) = (measure(&old), measure(&Edits::default()));
        println!("{:?}\nbefore {before:?}\nafter  {after:?}", noisy.noise);
        // The brightness of red changes its hue a little on the screen, so grain counts there.
        for (side, least) in [(0, 4.0), (1, 2.5)] {
            assert!(after.1[side] < before.1[side] / least, "colored spots");
            assert!(after.2[side] < before.2[side] * 0.8, "less grain");
            assert!(after.2[side] > before.2[side] * 0.2, "but some of it");
        }
        let [dark, dark_edge, red_edge, red] = after.0;
        assert!(dark_edge - dark < 0.15 * (red - dark) && red_edge - dark > 0.85 * (red - dark), "the edge stays: {:?}", after.0);
        // Dark places are as bright as without noise, in every channel.
        let light = |image: &GpuImage| {
            let picture = gpu.render(image, &Edits::default()).unwrap();
            let places = (20..230).flat_map(|x| (10..246).map(move |y| (x, y)));
            let sum = places.fold([0.0; 3], |sum: [f32; 3], (x, y)| {
                let px = picture.get_pixel(x, y).0;
                std::array::from_fn(|c| sum[c] + f32::from(px[c]) / (210.0 * 236.0))
            });
            sum
        };
        let (real, cleaned) = (light(&at_high_iso(&gpu, 0.0)), light(&noisy));
        println!("light  {real:?} {cleaned:?}");
        assert!((0..3).all(|c| (real[c] - cleaned[c]).abs() < 1.5), "{real:?} {cleaned:?}");
        // The switch still leaves all of it out.
        let off = measure(&Edits { plain_color: true, plain_sharpness: true, ..Default::default() });
        assert!(off.1[0] > after.1[0] * 4.0, "{off:?}");
    }

    /// What the sensor clipped is as bright in all channels, which is magenta after white balance. That color
    /// must not get into what is next to it.
    #[test]
    fn color_noise_reduction_leaves_the_edges_of_a_blown_sky_alone() {
        let Ok(gpu) = Gpu::headless() else { return };
        let (width, height) = (240u32, 120u32);
        // Dark branches of all widths in front of a white sky, a little soft.
        let is_sky = |x: i32| (x.rem_euclid(48) / 2) > x.rem_euclid(240) / 24;
        let pixels = (0..width * height).map(|i| {
            let x = (i % width) as i32;
            let sky = [x - 1, x, x, x + 1].iter().filter(|x| is_sky(**x)).count() as f32 / 4.0;
            // In front of the sensor, both are gray.
            [0.5, 1.0, 0.7].map(|v| ((0.05 + 3.0 * sky) * v).min(1.0))
        });
        let pixels = pixels.map(|[r, g, b]| [r, g, b, 0.0].map(f16::from_f32)).collect();
        let mut photo = RawFrame { width, height, pixels, orientation: Flips::default(), ..frame() };
        photo.color.wb = [2.0, 1.0, 1.0 / 0.7, 1.0];
        let mut image = upload(&gpu, &photo);
        for noise in [0.002, 0.01] {
            image.noise = [noise; 2];
            let magenta = |color_noise: f32| {
                let edits = Edits { color_noise, plain_sharpness: true, plain_color: true, ..Default::default() };
                let picture = gpu.render(&image, &edits).unwrap();
                let one = |px: &image::Rgb<u8>| i32::from(px.0[0].min(px.0[2])) - i32::from(px.0[1]);
                picture.pixels().map(one).max().unwrap()
            };
            let before = magenta(0.0);
            for color_noise in [Basics::COLOR_NOISE, 50.0, 100.0] {
                let after = magenta(color_noise);
                eprintln!("{noise} {color_noise}: {before} {after}");
                assert!(after <= before + 6, "{noise} {color_noise}: {before} {after}");
            }
        }
    }

    #[test]
    fn pictures_start_as_they_are() {
        let Ok(gpu) = Gpu::headless() else { return };
        let picture = image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([(x * 4) as u8, (y * 4) as u8, ((x ^ y) * 4) as u8]));
        let image = gpu.upload_picture(picture.into()).unwrap();
        let plain = Edits { plain_sharpness: true, plain_color: true, ..Default::default() };
        assert!(gpu.render(&image, &plain).unwrap() == gpu.render(&image, &Edits::default()).unwrap());
    }

    #[test]
    fn deep_exports_look_like_the_others() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let photo = image::RgbImage::from_fn(200, 1500, |x, y| {
            image::Rgb([x as u8, (y / 8) as u8, 90])
        });
        let image = gpu.upload_picture(photo.into()).unwrap();
        let shape = Shape::Linear { full: [0.1, 0.0], none: [0.9, 0.6] };
        let part = Part { how: How::Add, inverted: false, shape };
        let adjust = Adjust { exposure: 1.0, ..Default::default() };
        let mask = Mask { parts: vec![part], adjust, ..Default::default() };
        let edits = Edits {
            highlights: -60.0,
            shadows: 80.0,
            clarity: 30.0,
            sharpness: 40.0,
            grain: Grain { amount: 50.0, ..Default::default() },
            masks: Masks::new(vec![mask]),
            crop: Crop { angle: 2.0, rect: [0.2, 0.1, 0.8, 0.9], ..Default::default() },
            ..Default::default()
        };
        let expected = gpu.render(&image, &edits).unwrap();
        let mut deep = Vec::new();
        let keep = |rows: &[u16]| {
            deep.extend_from_slice(rows);
            Ok(())
        };
        gpu.render_deep(&image, &edits, Space::Srgb, keep).unwrap();
        assert_eq!(deep.len(), expected.len());
        let apart = expected.iter().zip(&deep).map(|(a, b)| (f32::from(*a) - f32::from(*b) / 257.0).abs());
        let apart = apart.fold(0.0, f32::max);
        assert!(apart < 2.0, "{apart}");
    }

    #[test]
    fn lines_are_worked_out_once_and_only_if_something_needs_them() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let count = |image: &GpuImage| image.lines.changes.load(Ordering::Relaxed);
        let masked = |shadows: f32, on: bool, amount: f32| {
            let part = Part { how: How::Add, inverted: false, shape: Shape::Linear { full: [0.2, 0.5], none: [0.8, 0.5] } };
            let adjust = Adjust { exposure: 0.5, shadows, ..Default::default() };
            Edits { masks: Masks::new(vec![Mask { parts: vec![part], adjust, on, amount, ..Default::default() }]), ..Default::default() }
        };
        let (_, spots) = spotted(&gpu);
        let spots = Spots::new(spots);
        let strong = Edits { highlights: -80.0, shadows: 80.0, ..Default::default() };

        let image = spotted(&gpu).0;
        for edits in [
            Edits { exposure: 1.0, contrast: 30.0, clarity: 50.0, ..Default::default() },
            Edits { plain_regions: true, ..strong.clone() },
            masked(0.0, true, 100.0),
            masked(80.0, false, 100.0),
            masked(80.0, true, 0.0),
            Edits { spots: spots.clone(), ..Default::default() },
        ] {
            gpu.render(&image, &edits).unwrap();
            gpu.render(&gpu.twin(&image), &edits).unwrap();
            gpu.render_deep(&image, &edits, Space::Srgb, |_| Ok(())).unwrap();
            assert_eq!(count(&image), 0, "{edits:?}");
        }

        // Bright and dark enough for each.
        let highlights = Edits { exposure: 1.0, highlights: -80.0, ..Default::default() };
        let shadows = Edits { exposure: -3.0, shadows: 80.0, ..Default::default() };
        let in_a_mask = Edits { exposure: -3.0, ..masked(80.0, true, 100.0) };
        for edits in [strong.clone(), highlights, shadows, in_a_mask] {
            // The same as with lines that were there before.
            let ready = spotted(&gpu).0;
            ready.lines.fill(&gpu, &ready.texture, &ready.color).unwrap();
            let expected = gpu.render(&ready, &edits).unwrap();
            let image = spotted(&gpu).0;
            assert!(gpu.render(&image, &edits).unwrap() == expected, "{edits:?}");
            assert!(gpu.render(&gpu.twin(&image), &edits).unwrap() == expected, "{edits:?}");
            assert_eq!((count(&ready), count(&image)), (1, 1), "{edits:?}");
            // They do something here.
            let plain = gpu.render(&image, &Edits { plain_regions: true, ..edits.clone() }).unwrap();
            assert!(plain != expected, "{edits:?}");
        }

        // Healing before and after.
        let healed = Edits { spots, ..strong.clone() };
        let first = spotted(&gpu).0;
        first.heal(&gpu, &healed.spots).unwrap();
        assert_eq!(count(&first), 0);
        let expected = gpu.render(&first, &healed).unwrap();
        assert_eq!(count(&first), 1);
        let later = spotted(&gpu).0;
        gpu.render(&later, &strong).unwrap();
        assert!(gpu.render(&later, &healed).unwrap() == expected);
        assert_eq!(count(&later), 2);

        // Several threads at the same moment, each with its own parameters.
        let image = spotted(&gpu).0;
        let expected = gpu.render(&later, &strong).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| assert!(gpu.render(&gpu.twin(&image), &strong).unwrap() == expected));
            }
        });
        assert_eq!(count(&image), 1);

        // Nobody looks at the camera's picture for that.
        let small = image::DynamicImage::from(image::RgbImage::from_fn(60, 40, |x, y| image::Rgb([x as u8 * 4, y as u8 * 6, 90])));
        let preview = gpu.upload_preview(small, Flips::default()).unwrap();
        let shown = gpu.render(&preview, &strong).unwrap();
        assert!(shown == gpu.render(&preview, &Edits { plain_regions: true, ..strong }).unwrap());
    }

    #[test]
    fn surroundings_have_no_seams_in_tall_exports() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        // Taller than several strips, with a texture, slow changes and an edge. More pixels than the small copy,
        // which leaves out the last few.
        let (width, height) = (203u32, 1501u32);
        let pixels = (0..width * height).map(|i| {
            let (x, y) = ((i % width) as f32, (i / width) as f32);
            let texture = 0.4 * (x * 0.5).sin() * (y * 0.4).cos();
            let edge = if y > 700.0 + x { 2.5 } else { 0.0 };
            let v = (texture + edge - 6.0 + (y / 300.0).sin()).exp2();
            [v * 0.5, v, v * 0.7, 0.0].map(f16::from_f32)
        });
        let frame = RawFrame { width, height, pixels: pixels.collect(), orientation: Flips::default(), ..frame() };
        let image = upload(&gpu, &frame);
        let edits = Edits { highlights: -100.0, shadows: 100.0, plain_sharpness: true, plain_color: true, ..Default::default() };
        let expected = frame.render(10_000, &edits);
        let drawn = gpu.render(&image, &edits).unwrap();
        let most = drawn.iter().zip(expected.iter()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(most <= 2, "{most}");
        let old = gpu.render(&image, &Edits { plain_regions: true, ..edits }).unwrap();
        assert!(old.iter().zip(expected.iter()).any(|(a, b)| a.abs_diff(*b) > 10), "it does something");
    }

    /// A photo with this light at each place, and a film with this much grain, glow and softness.
    fn on_film(gpu: &Gpu, key: &str, size: [u32; 2], on_film: f32, [grain, glow, softness]: [f32; 3], light: impl Fn(u32, u32) -> f32) -> image::RgbImage {
        let pixels = (0..size[0] * size[1]).map(|i| [light(i % size[0], i / size[0]); 4].map(f16::from_f32));
        let white = ColorParams { wb: [1.0; 4], cam_to_srgb: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]], ..frame().color };
        let frame = RawFrame { width: size[0], height: size[1], pixels: pixels.collect(), color: white, orientation: Flips::default(), camera: String::new() };
        let mut edits = Edits { plain_sharpness: true, plain_color: true, ..Default::default() };
        edits.style.profile = Name::new(key);
        edits.style.film = crate::edits::Emulsion { exposure: 0.0, grain, glow, softness };
        gpu.render(&GpuImage { on_film, ..upload(gpu, &frame) }, &edits).unwrap()
    }

    #[test]
    fn grain_is_as_strong_as_the_makers_measured() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        const GRAY: f32 = look::MID_GRAY / look::BASE_GAIN;
        // Pixels like the circles of the measurement, and then like those of a camera. Counted is what one layer
        // does to one color, which others change, too. So this is about right, and `film.rs` tests the rest.
        let size = [900, 600];
        for pixel in [42.5, 6.0] {
            let mut strengths = Vec::new();
            for (key, published) in [("kodak_vision3_50d", 4.9), ("kodak_vision3_500t", 7.5), ("fujifilm_provia_100f", 11.6)] {
                let key = format!("film:{key}");
                let render = |grain, light: f32| on_film(&gpu, &key, size, pixel, [grain, 0.0, 0.0], |_, _| light);
                let mean = |picture: &image::RgbImage| {
                    picture.pixels().map(|px| f32::from(px[1])).sum::<f32>() / (size[0] * size[1]) as f32
                };
                let even = render(0.0, GRAY);
                assert!(even.iter().zip(even.iter().skip(3)).all(|(a, b)| a.abs_diff(*b) <= 1), "{key}");
                let grained = render(100.0, GRAY);
                assert!((mean(&grained) - mean(&even)).abs() < 1.5, "{key}: {} {}", mean(&grained), mean(&even));
                let of = |picture: &image::RgbImage| {
                    let mean = mean(picture);
                    let sum: f32 = picture.pixels().map(|px| (f32::from(px[1]) - mean).powi(2)).sum();
                    (sum / (size[0] * size[1]) as f32).sqrt()
                };
                let by_stop = (mean(&render(0.0, GRAY * 1.19)) - mean(&render(0.0, GRAY / 1.19))) / 0.5;
                // From stops back to density, for circles of 48 micrometers.
                let film = film::film(&key).unwrap();
                let slope = film.slope(1, 0.0) * std::f32::consts::LOG10_2;
                let found = of(&grained) / by_stop * slope * 1000.0 * pixel / 42.5;
                println!("{key} {pixel:.0}: {found:.1} for {published}, {:.1} steps of 255", of(&grained));
                strengths.push(of(&grained));
                // Clumps are about as large as small pixels, which then have less than these would.
                let range = if pixel > 10.0 { 0.55..1.2 } else { 0.3..0.9 };
                assert!(range.contains(&(found / published)), "{key}: {found} instead of {published}");
            }
            assert!(strengths[1] > 1.3 * strengths[0], "{strengths:?}");
        }
        // None in black and white.
        for light in [0.0, 1.0] {
            let picture = on_film(&gpu, "film:kodak_portra_800", [300, 200], 6.0, [200.0, 0.0, 0.0], |_, _| light);
            let (least, most) = picture.iter().fold((255, 0), |(a, b), v| (a.min(*v), b.max(*v)));
            assert!(most - least <= 1, "{light}: {least} to {most}");
        }
    }

    #[test]
    #[ignore = "measures"]
    fn how_long_a_film_takes() {
        let gpu = Gpu::headless().unwrap();
        let frame = frame();
        let (width, height) = (3000, 2000);
        let pixels = (0..width * height).map(|i| frame.pixels[(i % width / 50 + i / width / 50 * 64) % 3072]).collect();
        let image = upload(&gpu, &RawFrame { width: width as u32, height: height as u32, pixels, ..frame });
        for (name, film) in [("without", [0.0; 3]), ("grain", [100.0, 0.0, 0.0]), ("glow", [0.0, 100.0, 0.0]), ("softness", [0.0, 0.0, 100.0]), ("all", [100.0; 3])] {
            let mut edits = Edits::default();
            edits.style.profile = Name::new("film:kodak_portra_400");
            edits.style.film = crate::edits::Emulsion { exposure: 0.0, grain: film[0], glow: film[1], softness: film[2] };
            let best = (0..6).map(|_| {
                let start = std::time::Instant::now();
                gpu.render(&image, &edits).unwrap();
                start.elapsed().as_secs_f32() * 1000.0
            }).fold(f32::MAX, f32::min);
            println!("{name}: {best:.1} ms");
        }
    }

    #[test]
    #[ignore = "measures"]
    fn how_long_highlights_and_shadows_take() {
        let gpu = Gpu::headless().unwrap();
        let frame = frame();
        let (width, height) = (6000, 4000);
        let pixels = (0..width * height).map(|i| frame.pixels[(i % width / 100 + i / width / 100 * 64) % 3072]).collect();
        let image = upload(&gpu, &RawFrame { width: width as u32, height: height as u32, pixels, ..frame });
        let best = |work: &dyn Fn()| {
            let times = (0..12).map(|_| {
                let start = std::time::Instant::now();
                work();
                gpu.wait().unwrap();
                start.elapsed().as_secs_f32() * 1000.0
            });
            times.fold(f32::MAX, f32::min)
        };
        println!("surroundings: {:.1} ms", best(&|| gpu.write_lines(&image.lines.texture, &image.texture, &image.color).unwrap()));
        let shadows = Edits { shadows: 50.0, ..Default::default() };
        // The histogram, for each step of a slider.
        for (name, edits) in [("without", Edits::default()), ("with surroundings", shadows.clone())] {
            let times = (0..12).map(|_| {
                let proxy = gpu.proxy(&image).unwrap();
                [0, 1].map(|_| {
                    let start = std::time::Instant::now();
                    std::hint::black_box(proxy.histogram(&edits));
                    start.elapsed().as_secs_f32() * 1000.0
                })
            });
            let [first, next] = times.fold([f32::MAX; 2], |best, ms| [0, 1].map(|i| best[i].min(ms[i])));
            println!("histogram {name}: {first:.1} ms the first time, then {next:.1} ms");
        }
        for (name, edits) in [
            ("without", Edits::default()),
            ("by itself", Edits { plain_regions: true, ..shadows.clone() }),
            ("with surroundings", shadows),
        ] {
            let ms = best(&|| drop(gpu.render_at(&image, &edits, [2560, 1440], Space::Srgb).unwrap()));
            println!("{name}: {ms:.1} ms for 2560 x 1440 and reading it back");
        }
    }

    #[test]
    #[ignore = "measures"]
    fn how_long_noise_reduction_takes() {
        let gpu = Gpu::headless().unwrap();
        let frame = frame();
        let (width, height) = (6000, 4000);
        let pixels = (0..width * height).map(|i| frame.pixels[(i % width / 100 + i / width / 100 * 64) % 3072]).collect();
        let photo = RawFrame { width: width as u32, height: height as u32, pixels, orientation: Flips::default(), ..frame };
        let mut image = upload(&gpu, &photo);
        // Each pixel of the photo is one on the screen.
        let crop = Crop { rect: [0.2, 0.2, 0.2 + 2560.0 / 6000.0, 0.2 + 1440.0 / 4000.0], ..Default::default() };
        for (name, noise) in [("low ISO", 0.002), ("ISO 3200", 0.0077), ("ISO 32000", 0.024)] {
            image.noise = [0.05, noise];
            for (kind, fixed_basics) in [("before", true), ("now", false)] {
                let edits = Edits { fixed_basics, crop, ..Default::default() };
                let times = (0..12).map(|_| {
                    let start = std::time::Instant::now();
                    let picture = gpu.render(&image, &edits).unwrap();
                    assert_eq!(picture.dimensions(), (2560, 1440));
                    start.elapsed().as_secs_f32() * 1000.0
                });
                println!("{name}, {kind}: {:.1} ms for 2560 x 1440 and reading it back", times.fold(f32::MAX, f32::min));
            }
        }
    }

    #[test]
    fn films_glow_red_around_lamps_and_are_soft() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        // 24 micrometers per pixel, so the ring is about 10 pixels away.
        let lamp = |x: u32, y: u32| if x.abs_diff(300) < 10 && y.abs_diff(200) < 10 { 1.0 } else { 0.03 };
        // On average all around the lamp, this many pixels from its middle.
        let around = |key: &str, glow: f32, away: f32| -> Vec<[i32; 3]> {
            let picture = on_film(&gpu, key, [600, 400], 24.0, [0.0, glow, 0.0], lamp);
            let at = |i: i32| (i as f32 * std::f32::consts::TAU / 24.0).sin_cos();
            (0..24).map(|i| picture.get_pixel((300.0 + away * at(i).1) as u32, (200.0 + away * at(i).0) as u32).0.map(i32::from)).collect()
        };
        let at = |key: &str, glow: f32, away: f32| {
            let all = around(key, glow, away);
            [0, 1, 2].map(|c| all.iter().map(|px| px[c]).sum::<i32>() / all.len() as i32)
        };
        let [gold, portra, nothing] = [("kodak_gold_200", 100.0), ("kodak_portra_160", 100.0), ("kodak_gold_200", 0.0)]
            .map(|(key, glow)| at(&format!("film:{key}"), glow, 18.0));
        println!("{gold:?} {portra:?} {nothing:?}");
        let reds = around("film:kodak_gold_200", 100.0, 20.0).into_iter().map(|px| px[0]);
        let uneven = reds.clone().max().unwrap() - reds.min().unwrap();
        println!("uneven by {uneven}");
        if let Ok(folder) = std::env::var("LATENT_LOOK") {
            on_film(&gpu, "film:kodak_gold_200", [600, 400], 6.0, [0.0, 100.0, 0.0], |x, y| if x.abs_diff(300).pow(2) + y.abs_diff(200).pow(2) < 900 { 1.0 } else { 0.01 }).save(format!("{folder}/lamp.png")).unwrap();
        }
        assert!(gold[0] > nothing[0] + 15 && gold[0] - nothing[0] > 2 * (gold[1] - nothing[1]), "{gold:?} {nothing:?}");
        assert!((gold[2] - nothing[2]).abs() <= 6, "{gold:?} {nothing:?}");
        assert!(gold[0] > portra[0] + 5, "a better layer against it: {gold:?} {portra:?}");
        assert_eq!(at("film:kodak_gold_200", 100.0, 190.0), at("film:kodak_gold_200", 0.0, 190.0), "far away there is none");

        // Lines of 2 pixels of 6 micrometers: 42 of them in a millimeter.
        let contrast = |key: &str, softness: f32| {
            let lines = |x: u32, _: u32| if x / 2 % 2 == 0 { 0.12 } else { 0.06 };
            let picture = on_film(&gpu, key, [400, 32], 6.0, [0.0, 0.0, softness], lines);
            let row: Vec<[f32; 3]> = (200..300).map(|x| picture.get_pixel(x, 16).0.map(f32::from)).collect();
            [0, 2].map(|c| row.iter().map(|px| px[c]).fold(0.0, f32::max) - row.iter().map(|px| px[c]).fold(255.0, f32::min))
        };
        let (sharp, soft) = (contrast("film:kodak_ektachrome_100", 0.0), contrast("film:kodak_ektachrome_100", 100.0));
        println!("{sharp:?} {soft:?}");
        // The maker says 32% in red and 57% in blue there.
        let [red, blue] = [soft[0] / sharp[0], soft[1] / sharp[1]];
        assert!((0.25..0.6).contains(&red) && (0.45..0.8).contains(&blue) && red < blue, "{red} {blue}");
    }

    #[test]
    fn a_cropped_and_turned_export_has_the_right_pixels() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let photo = image::RgbImage::from_fn(40, 1500, |x, y| {
            image::Rgb([x as u8 * 6, (y % 256) as u8, (y / 256) as u8 * 40])
        });
        let crop = Crop {
            rect: [0.25, 0.1, 0.75, 0.9],
            ..Default::default()
        };
        let expected = image::imageops::crop_imm(&photo, 10, 150, 20, 1200).to_image();
        let image = gpu.upload_picture(photo.into()).unwrap();
        let render = |crop| {
            gpu.render(
                &image,
                &Edits {
                    crop,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let same = |a: &image::RgbImage, b: &image::RgbImage| {
            assert_eq!(a.dimensions(), b.dimensions());
            assert!(a.iter().zip(b.iter()).all(|(a, b)| a.abs_diff(*b) <= 1));
        };
        same(&render(crop), &expected); // taller than one strip
        let turned = image::imageops::rotate90(&expected);
        same(&render(crop.turned(true)), &turned);
    }

    /// Removes round spots at random places of real photos, in both ways, and compares with what the photo shows
    /// there: `LATENT_PHOTOS="FILE|FILE"`. Prints for each radius how far off the colors are (blurred a little, of
    /// 255), how much of the detail there is, and the milliseconds. `LATENT_RADII` takes other sizes in pixels,
    /// `LATENT_TO` a folder for pictures: the photo, the first way and the new one.
    #[test]
    #[ignore = "needs photos"]
    fn how_close_removals_are() {
        use crate::{heal::Placed, inpaint::Method};
        const EACH: usize = 3;
        let gpu = Gpu::headless().unwrap();
        let radii = std::env::var("LATENT_RADII").unwrap_or_else(|_| "5,10,20,40".into());
        let radii: Vec<f32> = radii.split(',').map(|v| v.parse().unwrap()).collect();
        let to = std::env::var("LATENT_TO").map(std::path::PathBuf::from).ok();
        to.iter().for_each(|to| std::fs::create_dir_all(to).unwrap());
        let mut all = vec![Vec::new(); radii.len()];
        let mut state = 7u32;
        let mut random = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as f32 / (1 << 24) as f32
        };
        for photo in std::env::var("LATENT_PHOTOS").unwrap().split('|').map(std::path::Path::new) {
            let name = photo.file_stem().unwrap().to_string_lossy();
            let (_, image) = crate::open::develop(&gpu, photo, &|| true).unwrap().unwrap();
            let size = [image.texture.width(), image.texture.height()];
            let long = size[0].max(size[1]) as f32;
            for (radius, all) in radii.iter().zip(&mut all) {
                for number in 0..EACH {
                    let place = [0.1 + 0.8 * random(), 0.1 + 0.8 * random()];
                    let one = |method| {
                        let spot = Spot { dabs: Arc::new(vec![place]), radius: radius / long, method, ..Default::default() };
                        let placed = Placed::new(&spot, size, Flips::default()).unwrap();
                        let piece = crate::healing::piece(&gpu, &image.texture, image.color.wb, placed.reads).unwrap();
                        let start = std::time::Instant::now();
                        let plan = placed.plan(&piece, crate::healing::shown(&image.color)).unwrap();
                        let new = plan.apply(&piece);
                        let time = start.elapsed().as_secs_f32() * 1000.0;
                        let (w, h) = (placed.writes.width() as usize, placed.writes.height() as usize);
                        let first = (placed.writes.top - placed.reads.top) as usize * piece.width
                            + (placed.writes.left - placed.reads.left) as usize;
                        let old: Vec<_> = (0..w * h).map(|i| piece.pixels[first + i / w * piece.width + i % w]).collect();
                        let changed: Vec<bool> = plan.untouched().iter().map(|same| !same).collect();
                        let reach = (radius / 12.0).ceil().max(1.0) as usize;
                        let blurred = |pixels: &[[f32; 4]], i: usize| {
                            let (x, y) = (i % w, i / w);
                            let (mut sum, mut count) = ([0.0; 3], 0.0);
                            for y in y.saturating_sub(reach)..(y + reach + 1).min(h) {
                                for x in x.saturating_sub(reach)..(x + reach + 1).min(w) {
                                    (0..3).for_each(|c| sum[c] += pixels[y * w + x][c]);
                                    count += 1.0;
                                }
                            }
                            sum.map(|v| v / count)
                        };
                        let detail = |pixels: &[[f32; 4]]| -> f32 {
                            let inside = (1..w * h).filter(|i| i % w > 0 && changed[*i] && changed[*i - 1]);
                            inside.map(|i| (pixels[i][1] - pixels[i - 1][1]).abs()).sum()
                        };
                        let inside: Vec<usize> = (0..w * h).filter(|i| changed[*i]).collect();
                        let off = |i: &usize| {
                            let (a, b) = (blurred(&old, *i), blurred(&new, *i));
                            (0..3).map(|c| (a[c] - b[c]).abs()).sum::<f32>() / 3.0
                        };
                        let off = inside.iter().map(off).sum::<f32>() / inside.len() as f32 * 255.0;
                        let picture = |hole: Option<&[[f32; 4]]>| {
                            let mut pixels = piece.pixels.clone();
                            for (i, px) in hole.into_iter().flatten().enumerate() {
                                pixels[first + i / w * piece.width + i % w] = *px;
                            }
                            let byte = |v: f32| (crate::look::encode((v * v - 0.004).clamp(0.0, 1.0)) * 255.0).round() as u8;
                            pixels.into_iter().map(|px| [byte(px[0]), byte(px[1]), byte(px[2])]).collect::<Vec<_>>()
                        };
                        let pictures = to.is_some().then(|| [picture(None), picture(Some(&new))]);
                        ([off, detail(&new) / detail(&old).max(1e-6), time], piece.width, pictures)
                    };
                    let (first, width, before) = one(Method::First);
                    let (edges, _, after) = one(Method::Edges);
                    all.push([first, edges]);
                    if let (Some(to), Some([old, before]), Some([_, after])) = (&to, before, after) {
                        let rows = old.chunks(width).zip(before.chunks(width)).zip(after.chunks(width));
                        let bytes: Vec<u8> = rows.flat_map(|((a, b), c)| [a, b, c].concat()).flatten().collect();
                        let height = old.len() / width;
                        let picture = image::RgbImage::from_raw(3 * width as u32, height as u32, bytes).unwrap();
                        let file = format!("{radius:03}-{name}-{number}-{:.1}-{:.1}.png", first[0], edges[0]);
                        picture.save(to.join(file)).unwrap();
                    }
                }
            }
        }
        for (radius, all) in radii.iter().zip(&all) {
            let mean = |way: usize, what: usize| all.iter().map(|v| v[way][what]).sum::<f32>() / all.len() as f32;
            let median = |way: usize| {
                let mut times: Vec<f32> = all.iter().map(|v| v[way][2]).collect();
                times.sort_by(f32::total_cmp);
                times[times.len() / 2]
            };
            let count = |is: fn(f32, f32) -> bool| all.iter().filter(|v| is(v[0][0], v[1][0])).count();
            println!(
                "{radius:4} px, {} spots: off {:.2} -> {:.2}, detail {:.2} -> {:.2}, {} better, {} worse, {} the same, \
                 {:.0} -> {:.0} ms (median {:.1} -> {:.1})",
                all.len(), mean(0, 0), mean(1, 0), mean(0, 1), mean(1, 1),
                count(|a, b| b < a * 0.9), count(|a, b| b > a * 1.1), count(|a, b| a == b),
                mean(0, 2), mean(1, 2), median(0), median(1),
            );
        }
    }

    /// Pictures of photos as the window shows them, and how long the graphics card takes for one:
    /// `LATENT_PHOTOS="FILE|FILE" LATENT_TO=FOLDER`. All of it, and pixel by pixel in the middle and in a
    /// corner, with and without the lens corrected. To compare before and after changing the shader.
    /// `LATENT_EDITS` takes any settings, like `probe --edits`.
    #[test]
    #[ignore = "needs photos"]
    fn what_the_window_shows() {
        const SIZE: [u32; 2] = [2560, 1440];
        let gpu = Gpu::headless().unwrap();
        let to = std::path::PathBuf::from(std::env::var("LATENT_TO").unwrap());
        std::fs::create_dir_all(&to).unwrap();
        let target = gpu.texture(SIZE[0], SIZE[1], EXPORT_FORMAT).unwrap();
        let target = target.create_view(&wgpu::TextureViewDescriptor { mip_level_count: Some(1), ..Default::default() });
        let edits = std::env::var("LATENT_EDITS").map_or_else(|_| Edits::default(), |json| serde_json::from_str(&json).unwrap());
        for photo in std::env::var("LATENT_PHOTOS").unwrap().split('|').map(std::path::Path::new) {
            let name = photo.file_stem().unwrap().to_string_lossy();
            let (_, image) = crate::open::develop(&gpu, photo, &|| true).unwrap().unwrap();
            let full = image.size();
            let part = |i: usize| SIZE[i] as f32 / full[i];
            let fit = (part(0) / part(1)).max(1.0);
            let fit = [fit, (part(1) / part(0)).max(1.0)];
            let views = [
                ("fit", fit.map(|size| (1.0 - size) / 2.0), fit),
                ("middle", [0.5 - part(0) / 2.0, 0.5 - part(1) / 2.0], [part(0), part(1)]),
                ("corner", [0.0; 2], [part(0), part(1)]),
            ];
            for (lens, is_on) in [("lens", true), ("plain", false)] {
                let edits = Edits { lens: crate::edits::Lens { on: is_on, ..Default::default() }, ..edits.clone() };
                for (what, min, size) in views {
                    let view = View { min, size };
                    let shown = if what == "fit" {
                        gpu.render_small(&image, &edits, 1600).unwrap()
                    } else {
                        let rect = [min[0].max(0.0), min[1].max(0.0), (min[0] + size[0]).min(1.0), (min[1] + size[1]).min(1.0)];
                        gpu.render(&image, &Edits { crop: Crop { rect, ..Default::default() }, ..edits.clone() }).unwrap()
                    };
                    shown.save(to.join(format!("{name}-{lens}-{what}.png"))).unwrap();
                    image.prepare(&gpu, view, &edits, Overlay::Nothing, Target::default()).1.unwrap();
                    let mut times = [(); 5].map(|()| {
                        const FRAMES: u32 = 20;
                        let mut encoder = gpu.device.create_command_encoder(&Default::default());
                        for _ in 0..FRAMES {
                            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                    view: &target,
                                    depth_slice: None,
                                    resolve_target: None,
                                    ops: wgpu::Operations::default(),
                                })],
                                ..Default::default()
                            });
                            pass.set_pipeline(&gpu.pipelines.draw);
                            pass.set_bind_group(0, &image.masks.lock().unwrap().draw_group, &[]);
                            pass.draw(0..3, 0..1);
                        }
                        gpu.wait().unwrap();
                        let start = std::time::Instant::now();
                        gpu.queue.submit([encoder.finish()]);
                        gpu.wait().unwrap();
                        start.elapsed().as_secs_f32() * 1000.0 / FRAMES as f32
                    });
                    times.sort_by(f32::total_cmp);
                    // As in the window: the first frame, and one in which nothing changed.
                    let area = view.covers([0, 0, SIZE[0] as i32, SIZE[1] as i32], [0, 0, SIZE[0] as i32, SIZE[1] as i32]).unwrap();
                    let frame = |edits: &Edits| {
                        gpu.wait().unwrap();
                        let start = std::time::Instant::now();
                        image.show(&gpu, (SIZE, area), view, edits, Overlay::Nothing, Target::default());
                        gpu.wait().unwrap();
                        start.elapsed().as_secs_f32() * 1000.0
                    };
                    let least = |all: Vec<f32>| all.into_iter().fold(f32::INFINITY, f32::min);
                    let new = least((1..20).map(|i| frame(&Edits { exposure: i as f32 * 0.01, ..edits.clone() })).collect());
                    let again = least((0..20).map(|_| frame(&edits)).collect());
                    println!("{name:<40} {lens:<6} {what:<7} {:.2}ms, in the window {new:.2}ms, again {again:.2}ms", times[0]);
                }
            }
        }
    }
}
