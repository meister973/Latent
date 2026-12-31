//! Making and deleting versions of photos, and merging photos, in the window.

use super::*;

impl App {
    /// One more of each selected photo. Goes on with the one of the open photo.
    pub(super) fn new_version(&mut self, ctx: &egui::Context) {
        self.finish_crop(Done::Keep);
        self.commit();
        let Some(open) = self.document.as_ref().map(|document| document.path.clone()) else { return };
        let (mut next, mut made, mut result) = (None, Vec::new(), Ok(()));
        let photos = self.targets();
        for (photo, version) in photos.iter().zip(self.library.new_versions(&photos)) {
            match version {
                Ok(version) => {
                    self.collection.catalog.add_version(photo, &version);
                    if *photo == open {
                        next = Some(version.clone());
                    }
                    made.push(version);
                }
                Err(e) => result = result.and(Err(e)),
            }
        }
        let count = made.len();
        self.strip.insert(made);
        let next = next.map(|path| (folder::name(&path), path));
        if let Some((name, path)) = next {
            self.turn_to(ctx, path);
            self.say(if count == 1 { format!("This is {name}") } else { format!("Made {count} versions") }, false);
        }
        self.report(result);
    }

    /// Asks first.
    pub(super) fn open_version(&mut self) {
        if self.is_busy() {
            return self.say("Wait until the other work is done", false);
        }
        self.commit();
        if let Some(path) = self.document.as_ref().map(|document| document.path.clone()) {
            self.page = Some(Page::Version(self.library.stamp(&path)));
        }
    }

    /// `stamp` says what the version was like when the dialog was opened.
    pub(super) fn ask_about_version(&mut self, ctx: &egui::Context, stamp: Option<u64>) {
        let version = self.document.as_ref().map(|document| document.path.clone());
        let Some(version) = version.filter(|path| versions::number(path).is_some()) else {
            self.page = None;
            return;
        };
        let answer = versions::ask(ctx, &version);
        if answer.is_some() {
            self.page = None;
        }
        if answer == Some(true) {
            self.delete_version(ctx, &version, stamp);
        }
    }

    fn delete_version(&mut self, ctx: &egui::Context, version: &Path, stamp: Option<u64>) {
        let name = folder::name(version);
        if let Err(e) = self.library.delete_version(version, stamp) {
            return self.report(Err(e));
        }
        // The one before it, which is the photo itself if there are no others.
        let next = self.strip.photos().iter().take_while(|path| *path != version);
        let next = next.last().filter(|path| versions::file(path) == versions::file(version)).cloned();
        let next = next.unwrap_or_else(|| versions::file(version).into_owned());
        self.pinned.take_if(|pinned| pinned.path == version);
        self.go_to(ctx, next);
        self.strip.remove(version);
        self.collection.catalog.remove_version(version);
        self.trashing.since = self.library.changes();
        self.say(format!("Deleted {name}"), false);
    }

    /// The files to merge. Says why if it can't be done now.
    fn to_merge(&mut self, is_possible: fn(&[PathBuf]) -> bool, needed: String) -> Option<Vec<PathBuf>> {
        if self.export.is_some() {
            self.say("Wait until the photos are saved", false);
            return None;
        }
        self.finish_crop(Done::Keep);
        self.commit();
        let mut photos: Vec<PathBuf> = self.targets().iter().map(|path| versions::file(path).into_owned()).collect();
        photos.sort();
        photos.dedup();
        if !is_possible(&photos) {
            self.say(needed, false);
            return None;
        }
        if photos.iter().any(|photo| crate::ingest::card_of(photo).is_some()) {
            self.say(format!("The new photo would be next to these. {}", library::ON_CARD), true);
            return None;
        }
        Some(photos)
    }

    /// Makes one photo out of the selected ones, with the light of all.
    pub(super) fn merge_hdr(&mut self, ctx: &egui::Context) {
        let needed = format!("Select 2 to {} photos of the same thing with different exposures first", merge::MOST_PHOTOS);
        if let Some(photos) = self.to_merge(merge::is_possible, needed) {
            self.start_merge(ctx, "Merging to HDR…", photos, merge::hdr);
        }
    }

    /// Asks for the shape first.
    pub(super) fn open_panorama(&mut self) {
        let needed = format!("Select 2 to {} photos that overlap first", panorama::MOST_PHOTOS);
        if self.to_merge(panorama::is_possible, needed).is_some() {
            self.page = Some(Page::Panorama);
        }
    }

    pub(super) fn ask_about_panorama(&mut self, ctx: &egui::Context) {
        const SHAPES: [(Option<Shape>, &str, &str); 4] = [
            (None, "Automatic", "Chooses one of the others by how much is in the photos."),
            (Some(Shape::Flat), "Flat", "Like one photo with a wide lens. Straight lines stay straight, but the sides get large. Good for buildings."),
            (Some(Shape::Cylinder), "Cylinder", "For one long row of photos. Upright lines stay straight, others bend."),
            (Some(Shape::Sphere), "Sphere", "For several rows, or all around. Everything keeps its size."),
        ];
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("panorama")).backdrop_color(egui::Color32::from_black_alpha(140));
        let shown = modal.frame(egui::Frame::window(&ctx.global_style())).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.horizontal(|ui| {
                ui.heading(format!("Merge {} photos to a panorama", self.selected.len().max(1)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if controls::cross(ui, "Close (Esc)").clicked() {
                        answer = Some(false);
                    }
                });
            });
            ui.add_space(12.0);
            let chosen = SHAPES.iter().position(|(shape, ..)| *shape == self.shape).unwrap_or(0);
            if let Some(i) = controls::segments(ui, &SHAPES.map(|(_, name, _)| name), Some(chosen)) {
                self.shape = SHAPES[i].0;
            }
            ui.add_space(6.0);
            controls::hint(ui, SHAPES[chosen].2);
            ui.add_space(8.0);
            controls::hint(ui, "Makes a new raw next to the photos. They stay as they are.");
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(controls::primary("Merge").min_size(egui::vec2(96.0, 30.0))).on_hover_text("Enter").clicked() {
                    answer = Some(true);
                }
                if ui.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 30.0))).clicked() {
                    answer = Some(false);
                }
            });
        });
        // With the Tab key on something, Enter is for that.
        if ctx.memory(|memory| memory.focused().is_none()) && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
            answer = answer.or(Some(true));
        }
        if shown.should_close() {
            answer = Some(false);
        }
        let Some(yes) = answer else { return };
        self.page = None;
        if yes && let Some(photos) = self.to_merge(panorama::is_possible, String::new()) {
            let shape = self.shape;
            self.start_merge(ctx, "Merging to a panorama…", photos, move |photos, stop, progress| panorama::merge(photos, shape, stop, progress));
        }
    }

    fn start_merge(
        &mut self,
        ctx: &egui::Context,
        what: &'static str,
        photos: Vec<PathBuf>,
        merge: impl Fn(&[PathBuf], &AtomicBool, &dyn Fn(f32)) -> Result<Option<Merged>> + Send + 'static,
    ) {
        let mut progress = batch::Progress::making(what);
        progress.start(Instant::now());
        let stop = progress.stop.clone();
        (self.export, self.exported) = (Some(progress), None);
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let send = |message| {
                let _ = tx.send(message);
                ctx.request_repaint();
            };
            let run = AssertUnwindSafe(|| merge(&photos, &stop, &|done| send(Message::Merging(done))));
            let result = catch_unwind(run).unwrap_or_else(|_| Err(anyhow!("unexpected error")));
            send(Message::Merged(photos, result));
        });
    }

    pub(super) fn merged(&mut self, ctx: &egui::Context, photos: &[PathBuf], result: Result<Option<Merged>>) {
        self.export = None;
        let merged = match result {
            Ok(merged) => merged,
            Err(e) => {
                self.closing = false;
                return self.report(Err(e.context("The photos couldn’t be merged")));
            }
        };
        if let Some(Merged { path, edits, moved, called }) = merged {
            let photo = self.library.photo(&path);
            photo.edits = edits;
            photo.call_it(called);
            let result = photo.commit(&path);
            // Those who went on to something else want to stay there.
            let is_near = self.document.as_ref().is_some_and(|open| photos.iter().any(|path| *path == versions::file(&open.path)));
            // It has the name of one of them.
            let stem = |path: &Path| path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            if let Some(near) = photos.iter().find(|photo| stem(&path).starts_with(&stem(photo))) {
                self.strip.insert_after(near, path.clone());
            }
            let hint = if moved { ". What moved is from only one photo" } else { "" };
            let text = format!("Merged {} photos to {}{hint}", photos.len(), folder::name(&path));
            if is_near && !self.closing {
                self.turn_to(ctx, path);
            } else {
                self.list_again(ctx);
            }
            self.say(text, false);
            self.report(result);
        } else {
            self.say("Stopped. Nothing was saved", false);
        }
        if std::mem::take(&mut self.closing) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
