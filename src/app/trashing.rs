//! Photos go to the trash. The window forgets them at once, and the files move in the background.

use super::*;
use crate::trash::{self, Outcome, Plan};

#[derive(Default)]
pub(super) struct Trashing {
    /// What the dialog asks about.
    plan: Option<Plan>,
    running: Option<thread::JoinHandle<()>>,
    /// The state of the library when photos went the last time. Lists of a folder that are older still
    /// have them.
    pub since: u64,
}

impl Trashing {
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Whether a list of a folder, started at this state of the library, is right.
    pub fn allows(&self, changes: u64) -> bool {
        !self.is_running() && changes >= self.since
    }
}

impl App {
    /// Something in the background still has results for photos. If one of them were deleted now, its edits would
    /// be written again.
    pub(super) fn is_busy(&self) -> bool {
        let is_busy = self.export.is_some() || self.following.is_some() || self.leveling.is_some() || self.importing.is_some();
        is_busy || self.trashing.is_running()
    }

    /// The selected photos, or all that are rejected, also those that the filter hides.
    pub(super) fn open_trash(&mut self, rejected: bool) {
        if self.is_busy() {
            return self.say("Wait until the other work is done", false);
        }
        self.finish_crop(Done::Keep);
        self.commit();
        let is_rejected = |path: &&PathBuf| self.library.summary(path).mark.flag == Flag::Reject;
        let photos = match rejected {
            true => self.strip.photos().iter().filter(is_rejected).cloned().collect(),
            false => self.targets(),
        };
        if photos.is_empty() {
            return self.say("No photo here is rejected. X rejects the open one", false);
        }
        if photos.iter().any(|path| self.collection.is_away(path)) {
            return self.say("Some of these photos are on a drive that isn’t connected", true);
        }
        let plan = Plan::new(&photos, rejected);
        if plan.is_empty() {
            return self.say("All rejected photos here have versions that aren’t rejected", false);
        }
        self.trashing.plan = Some(plan);
        self.page = Some(Page::Trash);
    }

    pub(super) fn ask_about_trash(&mut self, ctx: &egui::Context) {
        let answer = match &self.trashing.plan {
            Some(plan) => trash::ask(ctx, plan),
            None => Some(false),
        };
        if let Some(yes) = answer {
            self.page = None;
            if let Some(plan) = self.trashing.plan.take().filter(|_| yes) {
                self.trash(ctx, plan);
            }
        }
    }

    fn trash(&mut self, ctx: &egui::Context, plan: Plan) {
        // Nothing may still be on its way into their files.
        self.finish_renaming();
        self.library.finish();
        let going: HashSet<PathBuf> = plan.all().cloned().collect();
        self.pinned.take_if(|pinned| going.contains(&pinned.path));
        self.leave_for(ctx, &going);
        self.strip.remove_all(&going);
        self.selected.retain(|path| !going.contains(path));
        self.forget(&going);
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        self.trashing.running = Some(thread::spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| plan.run())).unwrap_or_default();
            let _ = tx.send(Message::Trashed(going, outcome));
            ctx.request_repaint();
        }));
    }

    /// Go to the next photo that stays, if the open one doesn't.
    fn leave_for(&mut self, ctx: &egui::Context, going: &HashSet<PathBuf>) {
        let Some(open) = self.document.as_ref().map(|document| &document.path).filter(|path| going.contains(*path)) else {
            return;
        };
        let shown: Vec<_> = self.strip.shown().collect();
        let place = shown.iter().position(|path| *path == open).unwrap_or(0);
        let (before, after) = shown.split_at(place);
        let next = after.iter().chain(before.iter().rev()).find(|path| !going.contains(**path)).map(|path| (*path).clone());
        // The filter may hide all others.
        let next = next.or_else(|| self.strip.photos().iter().find(|path| !going.contains(*path)).cloned());
        match next {
            Some(next) => self.go_to(ctx, next),
            None => self.close_photo(ctx),
        }
    }

    /// There is nothing to show anymore.
    pub(super) fn close_photo(&mut self, ctx: &egui::Context) {
        if self.full_screen {
            self.command(ctx, Command::FullScreen);
        }
        self.document = None;
        self.unloaded = None;
        self.latest.fetch_add(1, Ordering::Relaxed);
        self.selected.clear();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title("Latent".into()));
    }

    fn forget(&mut self, gone: &HashSet<PathBuf>) {
        self.library.forget(gone.iter().map(PathBuf::as_path));
        self.trashing.since = self.library.changes();
        gone.iter().for_each(|path| self.collection.catalog.remove_version(path));
    }

    pub(super) fn trashed(&mut self, ctx: &egui::Context, going: &HashSet<PathBuf>, outcome: Outcome) {
        self.trashing.running = None;
        let gone: HashSet<PathBuf> = outcome.gone.into_iter().collect();
        // A look through the folders may have found some of them again before they were gone.
        self.forget(&gone);
        if gone.len() < going.len() {
            self.find_again(ctx);
        }
        let photos = |n: usize| if n == 1 { "1 photo".to_owned() } else { format!("{n} photos") };
        match &outcome.failed[..] {
            [] if gone.len() < going.len() => self.say("Not all photos could be moved", true),
            [] => self.say(format!("Moved {} to the {}", photos(gone.len()), system::TRASH), false),
            [first, rest @ ..] => {
                let others = if rest.is_empty() { String::new() } else { format!(", and {} more", rest.len()) };
                self.say(format!("{} couldn’t be moved{others}: {}", first.name, first.why), true);
            }
        }
    }

    /// Those that stayed after all.
    fn find_again(&mut self, ctx: &egui::Context) {
        if self.collection.is_shown() {
            self.scan(ctx);
        } else if self.document.is_some() {
            self.listing = false;
            self.list_now(ctx);
        } else if let Some(folder) = self.folders.first().cloned() {
            self.open(ctx, folder);
        }
    }

    /// Before the program ends.
    pub(super) fn finish_trash(&mut self) {
        if let Some(running) = self.trashing.running.take() {
            let _ = running.join();
        }
    }
}
