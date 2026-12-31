//! Copying from a camera's card, in the window.

use super::*;
use crate::{
    card::{Ask, Card, Purpose},
    ingest::{self, Found},
};

/// The dialog, and who is looking at a card for it.
#[derive(Default)]
pub(super) struct Copying {
    pub card: Card,
    /// Stops looking at a card that isn't wanted anymore.
    look: Arc<AtomicBool>,
    /// Counts the looks.
    number: u64,
    /// What to show when it is done.
    result: Option<PathBuf>,
}

/// From the background.
pub(super) enum Event {
    /// These are connected.
    Cards(u64, Vec<PathBuf>),
    /// This is on one of them.
    Looked(u64, Result<Found>),
    Picked(Purpose, Option<PathBuf>),
    Copied(PathBuf, Result<()>),
}

impl App {
    pub(super) fn open_card(&mut self, ctx: &egui::Context) {
        if self.export.is_some() {
            return self.say("Wait until the photos are saved", false);
        }
        self.page = Some(Page::Card);
        if self.copying.card.options.to.is_none() {
            self.copying.card.options.to = self.collection.first_folder();
        }
        self.copying.card.look_at(None);
        let number = self.next_look();
        let (send, ctx) = (self.sender(ctx), ctx.clone());
        // A drive that sleeps can take a while.
        thread::spawn(move || {
            // Tests don't look at real ones.
            let cards = if cfg!(test) { Vec::new() } else { ingest::cards() };
            send(Event::Cards(number, cards));
            // For the list of presets. Finding them takes a moment the first time.
            shelf::items();
            ctx.request_repaint();
        });
    }

    /// Whatever is still going on is for nothing from now on.
    fn next_look(&mut self) -> u64 {
        self.copying.look.store(true, Ordering::Relaxed);
        self.copying.look = Arc::default();
        self.copying.number += 1;
        self.copying.number
    }

    fn sender(&self, ctx: &egui::Context) -> impl Fn(Event) + Send + 'static {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        move |event| {
            let _ = tx.send(Message::Copying(event));
            ctx.request_repaint();
        }
    }

    pub(super) fn look_at_card(&mut self, ctx: &egui::Context, from: PathBuf) {
        self.copying.card.look_at(Some(from.clone()));
        let number = self.next_look();
        let (send, stop) = (self.sender(ctx), self.copying.look.clone());
        let known = self.collection.known(&from);
        thread::spawn(move || {
            let look = AssertUnwindSafe(|| ingest::look(&from, &known, &stop));
            let found = catch_unwind(look).unwrap_or_else(|_| Err(anyhow!("unexpected error")));
            send(Event::Looked(number, found));
        });
    }

    pub(super) fn show_card(&mut self, ctx: &egui::Context) {
        match self.copying.card.show(ctx) {
            None => {}
            Some(Ask::Close) => {
                self.page = None;
                self.next_look();
                self.copying.card.look_at(None);
                self.keep_preferences();
            }
            Some(Ask::Look(card)) => self.look_at_card(ctx, card),
            Some(Ask::Pick(purpose)) => self.pick_for_card(ctx, purpose),
            Some(Ask::Copy) => self.copy_card(ctx),
        }
    }

    fn pick_for_card(&mut self, ctx: &egui::Context, purpose: Purpose) {
        if self.picking {
            return;
        }
        self.picking = true;
        let (send, dialog) = (self.sender(ctx), self.dialog.clone());
        thread::spawn(move || send(Event::Picked(purpose, dialog.pick_folder())));
    }

    fn copy_card(&mut self, ctx: &egui::Context) {
        let Some(job) = self.copying.card.job().filter(|job| job.problem().is_none()) else { return };
        let Some(to) = job.options.to.clone() else { return };
        self.page = None;
        self.next_look();
        self.copying.card.look_at(None);
        self.copying.result = crate::card::result_of(&job);
        self.keep_preferences();
        let mut progress = batch::Progress::copying(job.items.len());
        progress.start(Instant::now());
        let stop = progress.stop.clone();
        (self.export, self.exported) = (Some(progress), None);
        let (send, tx) = (self.sender(ctx), self.tx.clone());
        let ctx = ctx.clone();
        thread::spawn(move || {
            let tell = |result| {
                let _ = tx.send(Message::Exported(result));
                ctx.request_repaint();
            };
            let run = AssertUnwindSafe(|| job.run(&stop, &tell));
            let result = catch_unwind(run).unwrap_or_else(|_| Err(anyhow!("unexpected error")));
            send(Event::Copied(to, result));
        });
    }

    pub(super) fn copying_event(&mut self, ctx: &egui::Context, event: Event) {
        match event {
            Event::Cards(number, cards) if number == self.copying.number => {
                let first = cards.first().cloned();
                self.copying.card.cards = cards;
                if let Some(first) = first {
                    self.look_at_card(ctx, first);
                }
            }
            Event::Looked(number, found) if number == self.copying.number => {
                self.copying.card.found = Some(found.map_err(|e| format!("{e:#}")));
            }
            Event::Cards(..) | Event::Looked(..) => {}
            Event::Picked(purpose, picked) => {
                self.picking = false;
                let options = &mut self.copying.card.options;
                match (purpose, picked) {
                    (_, None) => {}
                    (Purpose::From, Some(from)) => self.look_at_card(ctx, from),
                    (Purpose::To, picked) => options.to = picked,
                    (Purpose::Backup, picked) => options.backup = picked,
                }
            }
            Event::Copied(to, result) => {
                // Nobody should miss this.
                self.closing &= result.is_ok();
                let any = self.export.as_ref().is_some_and(|export| export.done > 0);
                self.export_finished(ctx, Some(to.clone()));
                self.report(result);
                let place = self.copying.result.take();
                if any && !self.closing {
                    self.show_copies(ctx, &to, place);
                }
            }
        }
    }
}
