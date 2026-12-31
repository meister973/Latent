//! Puts a mask of one photo on the same thing in others: what runs in the background for that, the
//! dialog before it, and what the window says about it. [`crate::again`] does the finding.
//!
//! Masks that belong together have the same number, see [`Found`]. Those the user made, changed or
//! approved are the examples of what the thing looks like.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result};
use eframe::egui::{self, Color32, Frame, Layout, Modal, vec2};
use image::RgbImage;

use crate::{
    again::{Examples, Eye, Sight},
    batch::Failure,
    controls::{cross, hint, primary, segments},
    folder,
    gpu::Gpu,
    library,
    look::Edits,
    mask::{self, Guide, Mask, Part, Picture, Pixels, Shape},
    open, raw, select,
    select_ai::{EDGE, Model, OBJECT_MASK},
};

/// More hardly help, and each takes a second.
const MOST_EXAMPLES: usize = 6;

/// What to look for, and where.
pub struct Job {
    /// See [`crate::mask::Found::of`].
    pub of: u64,
    /// Photos that may have a mask with that number, the most important ones first. Without edits, those
    /// next to the photo count.
    pub examples: Vec<(PathBuf, Option<Edits>)>,
    pub targets: Vec<PathBuf>,
    /// Look also at photos that have such a mask. Otherwise they only get its settings.
    pub again: bool,
}

/// What Latent saw in a photo.
pub enum Seeing {
    /// Where it is, and how sure that is.
    Found(Part, f32),
    Nothing,
    /// It has such a mask already.
    Known,
}

/// What happened in the background.
pub enum News {
    /// The share of the AI model that has arrived.
    Getting(f32),
    /// Now it looks at the photos.
    Started,
    Looked(PathBuf, Result<Seeing, Failure>),
    Done(Result<()>),
}

/// Until everything is done, or `stop`.
pub fn run(gpu: &Gpu, job: &Job, stop: &AtomicBool, tell: &dyn Fn(News)) -> Result<()> {
    if !Model::Object.is_here() {
        let result = Model::Object.download(stop, |done| tell(News::Getting(done)));
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        result?;
    }
    tell(News::Started);
    let eye = Eye::open()?;
    let mut examples = Examples::default();
    let mut kind = None;
    let mut left = MOST_EXAMPLES;
    for (path, edits) in &job.examples {
        if left == 0 || stop.load(Ordering::Relaxed) {
            break;
        }
        let edits = match edits {
            Some(edits) => edits.clone(),
            None => library::saved_edits(path).unwrap_or_default(),
        };
        let is_example = |mask: &&Mask| mask.found.is_some_and(|found| found.of == job.of && found.sure >= 1.0);
        let Some(mask) = edits.masks.iter().find(is_example) else { continue };
        let kind = kind.get_or_insert_with(|| Kind::of(&mask.parts));
        learn(gpu, &eye, path, &mask.parts, kind.is_background(), &mut examples).with_context(|| folder::name(path))?;
        left -= 1;
    }
    let kind = kind.filter(|_| !examples.is_empty());
    let kind = kind.context("The mask is too small to look for the same in other photos")?;
    for path in &job.targets {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let failure = |e| Failure { name: folder::name(path), why: format!("{e:#}") };
        let known = !job.again && library::saved_edits(path).is_ok_and(|edits| edits.masks.of(job.of).is_some());
        let seeing = if known { Ok(Seeing::Known) } else { look(gpu, &eye, path, &kind, &examples) };
        tell(News::Looked(path.clone(), seeing.map_err(failure)));
    }
    Ok(())
}

/// What the masks in the other photos have in common with the first one, as the mask screen shows it.
struct Kind {
    name: String,
    inverted: bool,
}

impl Kind {
    fn of(parts: &[Part]) -> Self {
        match parts.first() {
            Some(part) if matches!(&part.shape, Shape::Picture(_)) => {
                Self { name: part.shape.name().to_owned(), inverted: part.inverted }
            }
            _ => Self { name: "Subject".into(), inverted: false },
        }
    }

    /// Whether the mask is everything but something. A background looks different in each photo, but what
    /// is in front of it doesn't, so that is what to look for.
    fn is_background(&self) -> bool {
        (self.name == "Background") != self.inverted
    }

    /// The mask for a photo where the thing to look for has these `weights`.
    fn part(&self, mut weights: Vec<u8>, size: [u32; 2]) -> Result<Part> {
        if self.name == "Background" {
            invert(&mut weights);
        }
        let pixels = Arc::new(Pixels::new(size, &weights)?);
        let picture = Picture { name: self.name.clone(), place: [0.0, 0.0, 1.0, 1.0], pixels };
        Ok(Part { inverted: self.inverted, ..Part::picture(picture) })
    }
}

fn invert(weights: &mut [u8]) {
    weights.iter_mut().for_each(|v| *v = 255 - *v);
}

fn learn(gpu: &Gpu, eye: &Eye, path: &Path, parts: &[Part], inverse: bool, examples: &mut Examples) -> Result<()> {
    let need_guide = mask::need_guide(parts);
    let (photo, sight, guide) = see(gpu, eye, path, need_guide)?;
    let size = [photo.width(), photo.height()];
    let mut weights = mask::draw(parts, size, Default::default(), guide.as_ref());
    if inverse {
        invert(&mut weights);
    }
    examples.add(&sight, &weights, size.map(|v| v as usize));
    Ok(())
}

fn look(gpu: &Gpu, eye: &Eye, path: &Path, kind: &Kind, examples: &Examples) -> Result<Seeing> {
    let (photo, sight, _) = see(gpu, eye, path, false)?;
    let Some(found) = eye.find(&sight, examples)? else { return Ok(Seeing::Nothing) };
    let weights = select::refine(&photo, &found.weights, [OBJECT_MASK as u32; 2]);
    let part = kind.part(weights, [photo.width(), photo.height()])?;
    // Of 1, the user would be the one who says so.
    Ok(Seeing::Found(part, found.sure.min(0.99)))
}

/// The whole photo, upright, and neither too dark nor too bright to recognize things. And how it was
/// recorded, if masks for a brightness or a color need that.
fn see(gpu: &Gpu, eye: &Eye, path: &Path, need_guide: bool) -> Result<(RgbImage, Sight, Option<Guide>)> {
    let image = match raw::open_picture(path) {
        Some(picture) => gpu.upload_picture(picture?)?,
        None => open::develop(gpu, path, &|| true)?.context("The photo couldn't be read")?.1,
    };
    let look = Edits::as_recorded();
    let exposure = gpu.proxy(&image)?.tone(&look).exposure;
    let photo = gpu.render_small(&image, &Edits { exposure, ..look }, EDGE)?;
    let guide = need_guide.then(|| gpu.render_small(&image, &Edits::as_recorded(), EDGE)).transpose()?;
    drop(image); // the graphics card holds only one of them at a time
    let sight = eye.see(&photo)?;
    Ok((photo, sight, guide.map(Guide::new)))
}

/// What is chosen in the dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choice {
    /// Of the open photo.
    pub mask: usize,
    /// Every photo that is shown, not only the selected ones.
    pub all: bool,
    /// The settings for the whole photo go along, too.
    pub settings: bool,
}

/// `selected` and `shown` are numbers of photos besides the open one. Returns true to start and false to
/// leave.
pub fn ask(ctx: &egui::Context, choice: &mut Choice, selected: usize, shown: usize) -> Option<bool> {
    let mut answer = None;
    let modal = Modal::new(egui::Id::unique("follow")).backdrop_color(Color32::from_black_alpha(140));
    let modal = modal.frame(Frame::window(&ctx.global_style())).show(ctx, |ui| {
        ui.set_width(400.0);
        ui.horizontal(|ui| {
            ui.heading("Find it in other photos");
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if cross(ui, "Close (Esc)").clicked() {
                    answer = Some(false);
                }
            });
        });
        ui.add_space(10.0);
        hint(ui, "Latent looks for what this mask shows, and makes the same mask there.");
        ui.add_space(10.0);
        choice.all |= selected == 0;
        let names = [format!("Selected ({selected})"), format!("All shown ({shown})")];
        if selected == 0 {
            ui.label(match shown {
                1 => "Looks at the other photo".to_owned(),
                _ => format!("Looks at all {shown} other photos that are shown"),
            });
        } else if let Some(i) = segments(ui, &names.each_ref().map(String::as_str), Some(usize::from(choice.all))) {
            choice.all = i == 1;
        }
        ui.add_space(8.0);
        ui.checkbox(&mut choice.settings, "Also use the other settings of this photo")
            .on_hover_text("Light, color, effects and so on. Not crop, healing or other masks");
        if !Model::Object.is_here() {
            let megabytes = (Model::Object.download_bytes() as f64 / 1e6).round();
            ui.add_space(8.0);
            hint(ui, &format!("This needs an AI model, a download of {megabytes} MB. Only once."));
        }
        ui.add_space(18.0);
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            let enabled = shown > 0;
            let start = ui.add_enabled(enabled, primary("Find it").min_size(vec2(96.0, 30.0)));
            if start.on_hover_text("Enter").clicked() {
                answer = Some(true);
            }
            if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 30.0))).clicked() {
                answer = Some(false);
            }
        });
    });
    // With the Tab key on something, Enter is for that.
    let enter = ctx.memory(|memory| memory.focused().is_none()) && ctx.input(|i| i.key_pressed(egui::Key::Enter));
    if enter && shown > 0 {
        answer = answer.or(Some(true));
    }
    if modal.should_close() {
        answer = Some(false);
    }
    answer
}

/// How it went.
#[derive(Default)]
pub struct Outcome {
    pub of: u64,
    pub total: usize,
    pub found: usize,
    pub missing: usize,
    pub stopped: bool,
    pub failed: Vec<Failure>,
    /// Those that got something new, to take it back, and the state of the library after that.
    /// With the settings they had before, as they are saved. Undo steps are forgotten after many photos.
    pub changed: Vec<(PathBuf, Vec<u8>)>,
    pub changes: u64,
}

impl Outcome {
    /// `unsure`: how many someone should look at.
    pub fn text(&self, unsure: usize) -> String {
        let mut text = if self.stopped { "Stopped. ".to_owned() } else { String::new() };
        text += &match (self.found, self.total) {
            (0, 1) => "It isn’t in the other photo".to_owned(),
            (0, _) => "Found it in none of the photos".to_owned(),
            (1, 1) => "Found it in the other photo".to_owned(),
            (found, total) if found == total => format!("Found it in all {total} photos"),
            (found, total) => format!("Found it in {found} of {total} photos"),
        };
        if unsure > 0 {
            text += &format!(". {unsure} to check");
        }
        match self.failed.as_slice() {
            [] => {}
            [Failure { name, why }] => text += &format!(". {name} couldn’t be read: {why}"),
            failed => text += &format!(". {} couldn’t be read", failed.len()),
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_in_other_photos_are_of_the_same_kind() {
        let part = |name: &str, inverted| {
            let pixels = Arc::new(Pixels::new([1, 1], &[255]).unwrap());
            [Part { inverted, ..Part::picture(Picture { name: name.into(), place: [0.0, 0.0, 1.0, 1.0], pixels }) }]
        };
        // The left pixel has the thing that was looked for.
        for (name, inverted, selected) in [
            ("Object", false, [255, 0]),
            ("Object", true, [0, 255]),
            ("Background", false, [0, 255]),
            ("Background", true, [255, 0]),
        ] {
            let kind = Kind::of(&part(name, inverted));
            assert_eq!(kind.is_background(), selected == [0, 255], "{name} {inverted}");
            let there = kind.part(vec![255, 0], [2, 1]).unwrap();
            assert_eq!((there.shape.name(), there.inverted), (name, inverted));
            assert_eq!(mask::draw(&[there], [2, 1], Default::default(), None), selected, "{name} {inverted}");
        }
        assert!(!Kind::of(&[]).is_background());
    }

    #[test]
    fn the_outcome_is_said_in_one_line() {
        let of = |found, total| Outcome { found, total, ..Default::default() };
        assert_eq!(of(12, 12).text(0), "Found it in all 12 photos");
        assert_eq!(of(10, 12).text(3), "Found it in 10 of 12 photos. 3 to check");
        assert_eq!(of(0, 12).text(0), "Found it in none of the photos");
        let stopped = Outcome { stopped: true, ..of(2, 5) };
        assert_eq!(stopped.text(0), "Stopped. Found it in 2 of 5 photos");
    }
}
