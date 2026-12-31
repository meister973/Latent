//! Exports many photos. While the graphics card draws one, the processor reads the next and
//! compresses the last. Also what the window shows about it.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use eframe::{
    egui::{
        self, Align2, Area, Color32, Frame, Id, Layout, Margin, Modal, Order, Rect, RichText, Stroke, pos2, vec2,
    },
    wgpu,
};

use crate::{
    controls::{cross, hint},
    denoise::Denoiser,
    export::{self, Draft, Drawn, Job, Loaded, Options},
    folder,
    gpu::Gpu,
    library,
    look::Edits,
    system,
    theme::{self, ACCENT, BRIGHT, RAISED},
};

/// Where the photos go.
pub enum To {
    /// The user chose this name, for the only photo.
    File(PathBuf),
    /// Each gets a name that is free there.
    Folder(PathBuf),
}

impl To {
    pub fn path(&self) -> &Path {
        match self {
            Self::File(path) | Self::Folder(path) => path,
        }
    }
}

/// A photo that couldn't be exported.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub name: String,
    pub why: String,
}

/// Export `photos` in this order. Without edits, those next to the photo count. `done` hears about each
/// photo, but not about those that are left out because of `stop`.
pub fn export(
    gpu: &Gpu,
    photos: &[(PathBuf, Option<Edits>)],
    to: &To,
    options: &Options,
    stop: &AtomicBool,
    done: &(dyn Fn(Result<(), Failure>) + Sync),
) {
    export_with(gpu, photos, None, to, options, stop, done);
}

/// `clean`: the first photo without noise, if the AI has made that already.
pub fn export_with(
    gpu: &Gpu,
    photos: &[(PathBuf, Option<Edits>)],
    clean: Option<wgpu::Texture>,
    to: &To,
    options: &Options,
    stop: &AtomicBool,
    done: &(dyn Fn(Result<(), Failure>) + Sync),
) {
    let work = Export { gpu, photos, to, options, stop, denoiser: Mutex::new(None), clean: Mutex::new(clean) };
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let workers = workers(cores, system::little_memory().is_some());
    run(&work, photos.len(), workers, stop, &|i, result| {
        let failure = |e| Failure { name: folder::name(&photos[i].0), why: format!("{e:#}") };
        done(result.map_err(failure));
    });
}

/// How many photos are in memory at most, each as sensor data or as a finished picture. While one is
/// read and one is compressed, the third one keeps the graphics card busy.
fn workers(cores: usize, little_memory: bool) -> usize {
    if cores < 8 || little_memory { 2 } else { 3 }
}

/// What has to be done for each photo.
trait Steps: Sync {
    type Loaded;
    type Drawn;
    type Draft;
    fn load(&self, i: usize) -> Result<Self::Loaded>;
    /// Never called twice at the same time.
    fn draw(&self, i: usize, loaded: Self::Loaded) -> Result<Self::Drawn>;
    fn finish(&self, i: usize, drawn: Self::Drawn) -> Result<Self::Draft>;
    /// In the order of the photos, one after the other, so names come out as if there was only one worker.
    fn keep(&self, i: usize, draft: Self::Draft) -> Result<()>;
}

/// Each worker takes one photo from its start to its end, so there are never more of them in memory than
/// there are workers.
fn run<S: Steps>(
    steps: &S,
    count: usize,
    workers: usize,
    stop: &AtomicBool,
    done: &(dyn Fn(usize, Result<()>) + Sync),
) {
    let next = Mutex::new(0);
    let drawing = Mutex::new(());
    let (turn, turned) = (Mutex::new(0), Condvar::new());
    let work = || {
        loop {
            // Reading is quick and uses all cores, so one at a time.
            let mut waiting = lock(&next);
            let i = *waiting;
            if i == count || stop.load(Ordering::Relaxed) {
                return;
            }
            *waiting += 1;
            let loaded = guarded(|| steps.load(i));
            drop(waiting);
            let drawn = loaded.and_then(|loaded| {
                let _only_one = lock(&drawing);
                guarded(|| steps.draw(i, loaded))
            });
            let draft = drawn.and_then(|drawn| guarded(|| steps.finish(i, drawn)));

            let now = turned.wait_while(lock(&turn), |turn| *turn != i);
            let mut now = now.unwrap_or_else(|e| e.into_inner());
            match draft.and_then(|draft| guarded(|| steps.keep(i, draft))) {
                Err(_) if stop.load(Ordering::Relaxed) => {} // that's why
                result => done(i, result),
            }
            *now += 1;
            turned.notify_all();
        }
    };
    thread::scope(|scope| {
        for _ in 0..workers.min(count) {
            scope.spawn(work);
        }
    });
}

/// Whatever happens in there, the others go on.
fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("unexpected error")))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct Export<'a> {
    gpu: &'a Gpu,
    photos: &'a [(PathBuf, Option<Edits>)],
    to: &'a To,
    options: &'a Options,
    stop: &'a AtomicBool,
    /// Kept for the next photo.
    denoiser: Mutex<Option<Denoiser>>,
    clean: Mutex<Option<wgpu::Texture>>,
}

impl Export<'_> {
    /// Where a photo goes if nothing is there yet.
    fn path(&self, folder: &Path, i: usize) -> PathBuf {
        self.options.path(folder, &self.photos[i].0, i + 1)
    }

    fn with_job<T>(&self, i: usize, work: impl FnOnce(&Job) -> Result<T>) -> Result<T> {
        let beside = match self.to {
            To::File(path) => path.clone(),
            To::Folder(folder) => self.path(folder, i),
        };
        let wanted = || !self.stop.load(Ordering::Relaxed);
        work(&Job { options: self.options, beside: &beside, wanted: &wanted })
    }
}

impl Steps for Export<'_> {
    type Loaded = (Loaded, Edits);
    type Drawn = Drawn;
    type Draft = Draft;

    fn load(&self, i: usize) -> Result<Self::Loaded> {
        let (photo, edits) = &self.photos[i];
        if let To::File(to) = self.to {
            export::keep_original(photo, to)?;
        }
        let edits = match edits {
            Some(edits) => edits.clone(),
            None => library::saved_edits(photo)?,
        };
        let clean = if i == 0 { lock(&self.clean).take() } else { None };
        let mut loaded = self.with_job(i, |job| job.load(photo))?;
        loaded.clean = clean;
        Ok((loaded, edits))
    }

    fn draw(&self, i: usize, (loaded, edits): Self::Loaded) -> Result<Drawn> {
        self.with_job(i, |job| job.draw(self.gpu, &mut lock(&self.denoiser), loaded, &edits))
    }

    fn finish(&self, i: usize, drawn: Drawn) -> Result<Draft> {
        self.with_job(i, |job| job.finish(drawn))
    }

    fn keep(&self, i: usize, draft: Draft) -> Result<()> {
        match self.to {
            To::File(to) => draft.keep(to),
            To::Folder(folder) => draft.keep_free(&self.path(folder, i), self.options.format).map(|_| ()),
        }
    }
}

/// How far an export is. Exists from the moment the user is asked where to export to.
pub struct Progress {
    total: usize,
    pub done: usize,
    /// Of the work, if that isn't about counting photos.
    pub share: Option<f32>,
    failed: Vec<Failure>,
    /// What to say while it goes on: for one photo, and before the number of many.
    says: [&'static str; 2],
    /// Files from a card, not an export.
    is_copy: bool,
    /// When it started, and when the last photo was done. Nothing while the user still chooses where to.
    times: Option<(Instant, Instant)>,
    /// For [`export`].
    pub stop: Arc<AtomicBool>,
}

impl Progress {
    pub fn new(total: usize) -> Self {
        Self::saying(["Exporting…", "Exported"], total)
    }

    /// For something else than an export.
    pub fn saying(says: [&'static str; 2], total: usize) -> Self {
        Self { total, done: 0, share: None, failed: Vec::new(), says, is_copy: false, times: None, stop: Arc::default() }
    }

    /// Making one photo out of several.
    pub fn making(what: &'static str) -> Self {
        Self { share: Some(0.0), ..Self::saying([what; 2], 1) }
    }

    /// From a card.
    pub fn copying(total: usize) -> Self {
        Self { is_copy: true, ..Self::saying(["Copying…", "Copied"], total) }
    }

    pub fn start(&mut self, now: Instant) {
        self.times = Some((now, now));
    }

    pub fn one_done(&mut self, result: Result<(), Failure>, now: Instant) {
        self.done += 1;
        self.failed.extend(result.err());
        if let Some((_, last)) = &mut self.times {
            *last = now;
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Nothing until a few photos have shown how long one takes.
    fn time_left(&self, now: Instant) -> Option<Duration> {
        const ENOUGH: usize = 3;
        let (start, last) = self.times.filter(|_| self.done >= ENOUGH)?;
        let all = (last - start).mul_f64(self.total.saturating_sub(self.done) as f64 / self.done as f64);
        Some(all.saturating_sub(now.saturating_duration_since(last)))
    }

    /// `closing`: the window closes afterwards.
    fn text(&self, closing: bool, now: Instant) -> String {
        if self.is_stopping() {
            return "Stopping…".to_owned();
        }
        let mut text = match self.total {
            1 => self.says[0].to_owned(),
            total => format!("{} {} of {total}", self.says[1], self.done),
        };
        if let Some(left) = self.time_left(now) {
            text += &format!(", {} left", roughly(left));
        }
        if closing {
            text += ". Latent closes after that";
        }
        text
    }

    /// Once nothing is going on anymore.
    pub fn finished(self, to: PathBuf) -> Summary {
        let stopped = self.is_stopping() && self.done < self.total;
        let saved = self.done - self.failed.len();
        Summary { total: self.total, saved, stopped, failed: self.failed, to, is_copy: self.is_copy, listed: false }
    }
}

fn roughly(time: Duration) -> String {
    let seconds = time.as_secs_f64().ceil() as u64;
    let minutes = seconds.div_ceil(60);
    match (seconds, minutes) {
        (..=9, _) => "a few seconds".to_owned(),
        (..=50, _) => format!("about {} seconds", seconds.next_multiple_of(10)),
        (_, 1) => "about 1 minute".to_owned(),
        (_, ..=59) => format!("about {minutes} minutes"),
        _ => format!("about {} h {} min", minutes / 60, minutes % 60),
    }
}

/// How an export went.
pub struct Summary {
    total: usize,
    saved: usize,
    pub stopped: bool,
    pub failed: Vec<Failure>,
    to: PathBuf,
    is_copy: bool,
    /// The user wants to know which ones failed.
    pub listed: bool,
}

impl Summary {
    /// Whether there is more to say than fits in one line.
    pub fn has_list(&self) -> bool {
        self.total > 1 && !self.failed.is_empty()
    }

    pub fn text(&self) -> String {
        let Self { total, saved, failed, .. } = self;
        let to = self.to.display();
        let (what, how) = if self.is_copy { ("files", "copied") } else { ("photos", "exported") };
        match (self.stopped, failed.as_slice()) {
            (false, [Failure { name, why }]) if *total == 1 => format!("{name} couldn’t be {how}: {why}"),
            (false, []) if *total == 1 && self.is_copy => format!("Copied and checked 1 file in {to}"),
            (false, []) if *total == 1 => format!("Saved {to}"),
            (false, []) if self.is_copy => format!("Copied and checked {saved} files in {to}"),
            (false, []) => format!("Saved {saved} photos in {to}"),
            (false, failed) => format!("Saved {saved} of {total} {what}, {} failed", failed.len()),
            (true, []) if *saved == 0 => "Stopped. Nothing was saved".to_owned(),
            (true, []) => format!("Stopped. Saved {saved} of {total} {what} in {to}"),
            (true, failed) => format!("Stopped. Saved {saved} of {total} {what}, {} failed", failed.len()),
        }
    }
}

/// How far the export is, on the lower end of the photo, with a cross to stop it. Returns the room that is
/// left above.
pub fn show_progress(ctx: &egui::Context, id: &str, canvas: Rect, progress: &Progress, closing: bool) -> Rect {
    if progress.times.is_none() {
        return canvas;
    }
    ctx.request_repaint_after(Duration::from_secs(1)); // for the time
    let text = progress.text(closing, Instant::now());
    let share = progress.share.unwrap_or(progress.done as f32 / progress.total.max(1) as f32);
    let (area, _) = bar(ctx, id, canvas, &text, 30.0, Some(share), |ui| {
        let hint = if progress.share.is_some() { "Stop" } else { "Stop. Photos that are finished stay" };
        if !progress.is_stopping() && cross(ui, hint).clicked() {
            progress.stop.store(true, Ordering::Relaxed);
        }
    });
    area
}

/// What failed, until the user has seen it. Returns the room that is left above.
pub fn show_summary(ctx: &egui::Context, canvas: Rect, shown: &mut Option<Summary>) -> Rect {
    let Some(summary) = shown else { return canvas };
    let (area, closed) = bar(ctx, "exported", canvas, &summary.text(), 90.0, None, |ui| {
        summary.listed |= ui.button("Show").on_hover_text("Which ones, and why").clicked();
        cross(ui, "Close").clicked()
    });
    if closed || (summary.listed && list(ctx, summary)) {
        *shown = None;
    }
    area
}

/// Returns true once the user is done with it.
fn list(ctx: &egui::Context, summary: &Summary) -> bool {
    let modal = Modal::new(Id::unique("not exported")).backdrop_color(Color32::from_black_alpha(140));
    let shown = modal.frame(Frame::window(&ctx.global_style())).show(ctx, |ui| {
        ui.set_width(460.0);
        let count = summary.failed.len();
        ui.heading(match (summary.is_copy, count) {
            (true, 1) => "1 file couldn’t be copied".to_owned(),
            (true, _) => format!("{count} files couldn’t be copied"),
            (false, 1) => "1 photo couldn’t be exported".to_owned(),
            (false, _) => format!("{count} photos couldn’t be exported"),
        });
        if summary.saved > 0 {
            hint(ui, &format!("{} saved in {}", summary.saved, summary.to.display()));
        }
        ui.add_space(12.0);
        let room = (ctx.content_rect().height() - 220.0).clamp(80.0, 360.0);
        egui::ScrollArea::vertical().id_salt("not exported").max_height(room).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for Failure { name, why } in &summary.failed {
                ui.add(egui::Label::new(RichText::new(name).font(theme::strong(13.5)).color(BRIGHT)).wrap());
                hint(ui, why);
                ui.add_space(8.0);
            }
        });
        ui.add_space(12.0);
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(egui::Button::new("Close").min_size(vec2(80.0, 30.0))).clicked()
        })
        .inner
    });
    shown.inner || shown.should_close()
}

/// Looks like the notices of the app, but with something to click on. `room` is the width of that. Several can
/// be there at the same time, so each needs its own `id`.
#[expect(clippy::too_many_arguments)]
pub fn bar<T>(
    ctx: &egui::Context,
    id: &str,
    canvas: Rect,
    text: &str,
    room: f32,
    share: Option<f32>,
    buttons: impl FnOnce(&mut egui::Ui) -> T,
) -> (Rect, T) {
    let area = Area::new(Id::unique(("bar", id)))
        .order(Order::Middle)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(pos2(canvas.center().x, canvas.bottom() - 22.0));
    let frame = Frame::new()
        .fill(RAISED)
        .stroke(Stroke::new(1.0, theme::EDGE))
        .corner_radius(9)
        .inner_margin(Margin { left: 16, right: 10, top: 8, bottom: 9 });
    let shown = area.show(ctx, |ui| {
        // Usually as wide as this, so that the cross doesn't move away from the mouse while the text changes.
        const WIDTH: f32 = 290.0;
        let whole = ui.painter().layout_no_wrap(text.to_owned(), theme::font(13.5), BRIGHT);
        let most = (canvas.width() - 80.0).clamp(140.0, 560.0) - room;
        let width = whole.size().x.ceil().max(WIDTH).min(most);
        let shown = frame.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.allocate_ui(vec2(width, 20.0), |ui| {
                    ui.set_width(width);
                    ui.add(egui::Label::new(RichText::new(text).size(13.5).color(BRIGHT)).wrap());
                });
                buttons(ui)
            })
            .inner
        });
        if let Some(share) = share {
            let area = shown.response.rect;
            let line = Rect::from_min_max(area.left_bottom() + vec2(16.0, -5.0), area.right_bottom() + vec2(-16.0, -3.0));
            ui.painter().rect_filled(line, 1.0, theme::CHOSEN);
            let done = line.with_max_x(line.left() + line.width() * share.min(1.0));
            ui.painter().rect_filled(done, 1.0, ACCENT);
        }
        shown.inner
    });
    (canvas.with_max_y(shown.response.rect.top() + 12.0), shown.inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::Format;
    use image::{Rgb, RgbImage};
    use std::sync::atomic::AtomicUsize;

    /// Counts what is in memory instead of exporting something.
    #[derive(Default)]
    struct Counted {
        now: AtomicUsize,
        most: AtomicUsize,
        drawing: AtomicUsize,
        kept: Mutex<Vec<usize>>,
    }

    struct Held<'a>(&'a Counted);

    impl Counted {
        fn hold(&self) -> Held<'_> {
            self.most.fetch_max(self.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            Held(self)
        }
    }

    impl Drop for Held<'_> {
        fn drop(&mut self) {
            self.0.now.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn wait(ms: usize) {
        thread::sleep(Duration::from_millis(ms as u64));
    }

    #[test]
    fn small_computers_work_on_fewer_photos() {
        assert_eq!([workers(20, false), workers(20, true), workers(4, false), workers(4, true)], [3, 2, 2, 2]);
    }

    impl<'a> Steps for &'a Counted {
        type Loaded = Held<'a>;
        type Drawn = Held<'a>;
        type Draft = usize;

        fn load(&self, i: usize) -> Result<Held<'a>> {
            if i % 10 == 3 {
                panic!("a broken photo");
            }
            Ok(self.hold())
        }

        fn draw(&self, i: usize, loaded: Held<'a>) -> Result<Held<'a>> {
            assert_eq!(self.drawing.fetch_add(1, Ordering::SeqCst), 0, "one at a time");
            wait(1);
            self.drawing.fetch_sub(1, Ordering::SeqCst);
            anyhow::ensure!(i % 10 != 7, "no memory");
            Ok(loaded)
        }

        fn finish(&self, i: usize, _drawn: Held<'a>) -> Result<usize> {
            wait(i * 7 % 13); // so that later ones are often done first
            Ok(i)
        }

        fn keep(&self, i: usize, draft: usize) -> Result<()> {
            assert_eq!(i, draft);
            lock(&self.kept).push(i);
            Ok(())
        }
    }

    #[test]
    fn many_photos_keep_their_order_and_only_a_few_are_in_memory() {
        for workers in [1, 2, 3] {
            let counted = Counted::default();
            let heard = Mutex::new(Vec::new());
            let done = |i, result: Result<()>| lock(&heard).push((i, result.map_err(|e| e.to_string())));
            run(&&counted, 60, workers, &AtomicBool::new(false), &done);
            let expected: Vec<_> = (0..60)
                .map(|i| match i % 10 {
                    3 => (i, Err("unexpected error".to_owned())),
                    7 => (i, Err("no memory".to_owned())),
                    _ => (i, Ok(())),
                })
                .collect();
            assert_eq!(heard.into_inner().unwrap(), expected);
            let saved: Vec<_> = (0..60).filter(|i| ![3, 7].contains(&(i % 10))).collect();
            assert_eq!(counted.kept.into_inner().unwrap(), saved);
            assert_eq!(counted.most.into_inner(), workers, "all of them work, and no more");
            assert_eq!(counted.now.into_inner(), 0);
        }
    }

    #[test]
    fn stopping_starts_no_more_photos_and_doesnt_report_them_as_failed() {
        let counted = Counted::default();
        let stop = AtomicBool::new(false);
        let heard = AtomicUsize::new(0);
        run(&&counted, 1000, 3, &stop, &|i, _| {
            heard.fetch_add(1, Ordering::Relaxed);
            stop.fetch_or(i == 20, Ordering::Relaxed);
        });
        // Those that were being worked on may still come to their end.
        let heard = heard.into_inner();
        assert!((21..=23).contains(&heard), "{heard}");
        assert!(counted.kept.into_inner().unwrap().is_sorted());
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("latent-batch-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn files(&self) -> Vec<(String, Vec<u8>)> {
            let files = std::fs::read_dir(&self.0).unwrap().map(|file| file.unwrap().path());
            let mut files: Vec<_> = files.map(|file| (folder::name(&file), std::fs::read(&file).unwrap())).collect();
            files.sort();
            files
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Pictures with different sizes and colors, so that the small ones are done sooner.
    fn pictures(folder: &Folder, names: &[&str]) -> Vec<(PathBuf, Option<Edits>)> {
        let make = |(i, name): (usize, &&str)| {
            let path = folder.0.join(name);
            let side = [900, 40, 500, 60][i % 4];
            RgbImage::from_fn(side, 300, |x, y| Rgb([(i * 30) as u8, (x * y) as u8, y as u8])).save(&path).unwrap();
            (path, (i % 2 == 0).then(Edits::default))
        };
        names.iter().enumerate().map(make).collect()
    }

    #[test]
    fn files_and_names_are_the_same_as_one_by_one() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let from = Folder::new("from");
        // They all want to be a.jpg or a-2.jpg, on Windows even A.jpg.
        let mut photos = pictures(&from, &["a.png", "a.jpg", "A-2.png", "a-2.jpg", "b.png", "a-3.png", "c.png"]);
        std::fs::write(from.0.join("a.jpeg"), b"broken").unwrap();
        photos.insert(1, (from.0.join("a.jpeg"), None)); // takes no name away
        for format in Format::ALL {
            let options = Options { format, long_edge: Some(400), ..Default::default() };
            let results = [1, 3].map(|workers| {
                let folder = Folder::new(&format!("to-{workers}"));
                std::fs::write(folder.0.join("c.jpg"), b"was there before").unwrap();
                let (to, stop) = (To::Folder(folder.0.clone()), AtomicBool::new(false));
                let work = Export {
                    gpu: &gpu,
                    photos: &photos,
                    to: &to,
                    options: &options,
                    stop: &stop,
                    denoiser: Mutex::new(None),
                    clean: Mutex::new(None),
                };
                let failed = Mutex::new(Vec::new());
                run(&work, photos.len(), workers, &stop, &|i, result| lock(&failed).extend(result.err().map(|_| i)));
                assert_eq!(failed.into_inner().unwrap(), [1]);
                folder.files()
            });
            assert_eq!(results[0].len(), 8);
            assert!(results[0] == results[1]);
        }
    }

    #[test]
    fn stopping_leaves_only_finished_files() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let from = Folder::new("stop");
        let names: Vec<String> = (0..12).map(|i| format!("{i}.png")).collect();
        let photos = pictures(&from, &names.iter().map(String::as_str).collect::<Vec<_>>());
        for format in Format::ALL {
            let folder = Folder::new("stopped");
            let (stop, count) = (AtomicBool::new(false), AtomicUsize::new(0));
            let options = Options { format, ..Default::default() };
            export(&gpu, &photos, &To::Folder(folder.0.clone()), &options, &stop, &|result| {
                result.unwrap();
                // Others may still be finished after that, and must not take it back.
                stop.fetch_or(count.fetch_add(1, Ordering::Relaxed) == 3, Ordering::Relaxed);
            });
            let files = folder.files();
            assert!(count.into_inner() == files.len() && (4..=6).contains(&files.len()));
            assert!(files.iter().all(|(name, _)| !name.contains("tmp")));
        }
    }

    #[test]
    fn the_original_is_never_replaced() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped: no graphics card");
            return;
        };
        let folder = Folder::new("original");
        let photos = pictures(&folder, &["a.jpg"]);
        let before = folder.files();
        let failed = Mutex::new(Vec::new());
        let to = To::File(photos[0].0.clone());
        export(&gpu, &photos, &to, &Options::default(), &AtomicBool::new(false), &|result| {
            lock(&failed).extend(result.err());
        });
        assert!(failed.into_inner().unwrap()[0].why.contains("original"));
        assert!(before == folder.files());
    }

    #[test]
    fn the_time_left_follows_from_the_photos_so_far() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut progress = Progress::new(100);
        progress.start(start);
        progress.one_done(Ok(()), after(6));
        progress.one_done(Ok(()), after(8));
        assert_eq!(progress.text(false, after(8)), "Exported 2 of 100");
        for i in 3..=10 {
            progress.one_done(Ok(()), after(i * 3));
        }
        assert_eq!(progress.text(false, after(30)), "Exported 10 of 100, about 5 minutes left");
        assert_eq!(progress.time_left(after(40)), Some(Duration::from_secs(260)), "goes on between photos");
        assert_eq!(progress.time_left(after(4000)), Some(Duration::ZERO));
        assert!(progress.text(true, after(30)).ends_with(". Latent closes after that"));
        progress.stop.store(true, Ordering::Relaxed);
        assert_eq!(progress.text(false, after(40)), "Stopping…");
        for (seconds, expected) in [
            (4, "a few seconds"),
            (31, "about 40 seconds"),
            (55, "about 1 minute"),
            (61, "about 2 minutes"),
            (3600, "about 1 h 0 min"),
            (4900, "about 1 h 22 min"),
        ] {
            assert_eq!(roughly(Duration::from_secs(seconds)), expected);
        }
    }

    #[test]
    fn the_summary_says_what_was_saved_and_what_failed() {
        let summary = |total, saved, failed, stop| {
            let mut progress = Progress::new(total);
            progress.start(Instant::now());
            (0..saved).for_each(|_| progress.one_done(Ok(()), Instant::now()));
            for i in 0..failed {
                let failure = Failure { name: format!("{i}.ARW"), why: "too dark".into() };
                progress.one_done(Err(failure), Instant::now());
            }
            progress.stop.store(stop, Ordering::Relaxed);
            let summary = progress.finished("out".into());
            (summary.text(), summary.has_list())
        };
        let is = |text: &str, has_list| (text.to_owned(), has_list);
        assert_eq!(summary(1, 1, 0, false), is("Saved out", false));
        assert_eq!(summary(1, 0, 1, false), is("0.ARW couldn’t be exported: too dark", false));
        assert_eq!(summary(9, 9, 0, false), is("Saved 9 photos in out", false));
        assert_eq!(summary(9, 7, 2, false), is("Saved 7 of 9 photos, 2 failed", true));
        assert_eq!(summary(9, 0, 0, true), is("Stopped. Nothing was saved", false));
        assert_eq!(summary(9, 4, 0, true), is("Stopped. Saved 4 of 9 photos in out", false));
        assert_eq!(summary(9, 4, 1, true), is("Stopped. Saved 4 of 9 photos, 1 failed", true));
        assert_eq!(summary(9, 9, 0, true), is("Saved 9 photos in out", false), "too late to stop");
    }
}
