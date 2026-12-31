//! The library in the window: which of its photos the grid shows, and what the sidebar does.

use std::collections::BTreeMap;

use super::*;
use crate::{
    catalog::{self, Catalog, Order, Overview, Place},
    ingest,
    library::{Kind, Labels, Relabel},
    sidebar::{self, Ask, Has, Label, Sidebar, Typed},
    thumbs::Store,
};

/// While folders are looked through, new photos show up this often.
const PAUSE: Duration = Duration::from_millis(400);
/// Between looks through all folders.
const SCAN_PAUSE: Duration = Duration::from_secs(120);
/// How long the files of an album may hold the window at a time.
pub(super) const SLICE: Duration = Duration::from_millis(8);

/// An album gets another name or goes away, photo by photo.
struct Renaming {
    old: String,
    change: Relabel,
    photos: Vec<PathBuf>,
    result: Result<()>,
}

/// Which photos of the library are shown.
#[derive(Default)]
struct View {
    place: Place,
    text: String,
    /// The state of the catalog it was made from. `None`: something else was asked for.
    made_for: Option<u64>,
}

pub(super) struct Collection {
    pub(super) catalog: Catalog,
    /// `None` while a folder is open by itself.
    view: Option<View>,
    pub order: Order,
    sidebar: Sidebar,
    overview: Option<(u64, Overview)>,
    renaming: Option<Renaming>,
    /// Stops the scan that is going on.
    scan: Option<Arc<AtomicBool>>,
    /// Counts the scans.
    number: u64,
    scanned: Option<Instant>,
    shown: Instant,
    /// The state that the index was saved with.
    saved: u64,
    /// Small pictures of its photos.
    store: Option<Arc<Store>>,
    typed: Typed,
    /// The photos the dialog is about, and their albums and keywords. `None` once those have changed.
    has: Option<(HashSet<PathBuf>, [Vec<(String, usize)>; 2])>,
}

/// About the library, from the background.
pub(super) enum Event {
    /// Of the scan with this number.
    News(u64, catalog::News),
    /// A folder was chosen, or not.
    Add(Option<PathBuf>),
    /// Where a folder of the library is now.
    Moved(PathBuf, Option<PathBuf>),
}

impl Collection {
    pub fn new(catalog: Catalog) -> Self {
        Self {
            saved: catalog.changes(),
            catalog,
            view: None,
            order: Order::default(),
            sidebar: Sidebar::default(),
            overview: None,
            renaming: None,
            scan: None,
            number: 0,
            scanned: None,
            shown: Instant::now(),
            store: None,
            typed: Typed::default(),
            has: None,
        }
    }

    pub fn is_shown(&self) -> bool {
        self.view.is_some()
    }

    /// The keywords in the dialog.
    #[cfg(test)]
    pub fn known_labels(&self) -> Option<&[(String, usize)]> {
        self.has.as_ref().map(|(_, [_, keywords])| &keywords[..])
    }

    #[cfg(test)]
    pub fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }

    /// Whether there is a library at all.
    pub fn is_used(&self) -> bool {
        !self.catalog.is_empty()
    }

    /// The sidebar belongs to the grid.
    pub fn has_sidebar(&self) -> bool {
        self.is_shown() || self.is_used()
    }

    pub fn sort(&mut self, order: Order) {
        self.order = order;
        self.view.iter_mut().for_each(|view| view.made_for = None);
    }

    /// A folder was opened by itself.
    pub fn leave(&mut self) {
        self.view = None;
    }

    /// Why this photo can't be opened now.
    pub fn is_away(&self, path: &Path) -> bool {
        self.catalog.is_away(path)
    }

    /// Where new photos go if the user hasn't said it yet.
    pub fn first_folder(&self) -> Option<PathBuf> {
        self.catalog.roots().first().cloned()
    }

    /// To recognize what is on this card.
    pub fn known(&self, card: &Path) -> ingest::Known {
        self.catalog.known(card)
    }

    fn overview(&mut self) -> &Overview {
        let changes = self.catalog.changes();
        if self.overview.as_ref().is_none_or(|(made_for, _)| *made_for != changes) {
            self.overview = Some((changes, self.catalog.overview()));
        }
        &self.overview.as_ref().expect("just made").1
    }

    /// Only for a library that is kept.
    fn update_store(&self) {
        if let Some(store) = &self.store {
            store.set_roots(self.catalog.roots());
        }
    }

    /// What to say when there is nothing to show.
    fn nothing(&self) -> &'static str {
        match &self.view {
            _ if !self.is_used() => "",
            Some(_) if self.scan.is_some() => "Looking for photos…",
            Some(view) if !view.text.trim().is_empty() => "Nothing found",
            Some(View { place: Place::Album(_), .. }) => "No photos in this album yet. Select some, then press Ctrl+K",
            _ => "No photos here",
        }
    }
}

impl App {
    /// Show the library from the start, if there is one.
    pub(super) fn start_library(&mut self, ctx: &egui::Context, home: Option<PathBuf>) {
        let order = self.collection.order;
        self.collection = Collection { order, ..Collection::new(Catalog::load(home.clone())) };
        if let Some(home) = home {
            let store = Arc::new(Store::new(home.join("thumbnails"), self.collection.catalog.roots()));
            self.strip.set_store(store.clone());
            self.collection.store = Some(store.clone());
            thread::spawn(move || store.tidy());
        }
        if let Some(problem) = self.collection.catalog.problem() {
            self.say(problem.to_owned(), true);
        }
        if self.collection.is_used() {
            self.scan(ctx);
        }
    }

    pub(super) fn show_library(&mut self, ctx: &egui::Context) {
        if !self.collection.is_shown() || self.grid {
            self.show_place(ctx, Place::All);
        } else {
            self.show_grid(ctx, true);
        }
    }

    pub(super) fn search_library(&mut self, ctx: &egui::Context) {
        if !self.collection.is_shown() || !self.grid {
            self.show_library(ctx);
        }
        self.panels = true; // the field is in one of them
        self.collection.sidebar.focus_search = true;
    }

    fn show_place(&mut self, ctx: &egui::Context, place: Place) {
        // What was searched for before is usually not in there.
        self.collection.view = Some(View { place, ..Default::default() });
        self.collection.sidebar.focus_search = false;
        if !self.grid {
            self.show_grid(ctx, true);
        }
        self.rescan(ctx);
    }

    /// Look for new photos, unless that was done a moment ago.
    pub(super) fn rescan(&mut self, ctx: &egui::Context) {
        let library = &self.collection;
        if library.is_used() && library.scan.is_none() && library.scanned.is_none_or(|last| last.elapsed() > SCAN_PAUSE) {
            self.scan(ctx);
        }
    }

    /// Without waiting for the pause.
    #[cfg(test)]
    pub(super) fn start_library_scan(&mut self) {
        self.scan(&egui::Context::default());
    }

    pub(super) fn scan(&mut self, ctx: &egui::Context) {
        let library = &mut self.collection;
        if let Some(old) = library.scan.take() {
            old.store(true, Ordering::Relaxed);
        }
        library.number += 1;
        let (number, stop) = (library.number, Arc::new(AtomicBool::new(false)));
        library.scan = Some(stop.clone());
        let scan = library.catalog.scan();
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let tell = |news| {
                let _ = tx.send(Message::Library(Event::News(number, news)));
                ctx.request_repaint();
            };
            if catch_unwind(AssertUnwindSafe(|| scan.run(&stop, &tell))).is_err() {
                tell(catalog::News::Done);
            }
        });
    }

    pub(super) fn library_event(&mut self, ctx: &egui::Context, event: Event) {
        match event {
            Event::News(number, news) if number == self.collection.number => {
                let library = &mut self.collection;
                let before = library.catalog.changes();
                let is_same = library.view.as_ref().is_some_and(|view| {
                    view.made_for == Some(before) && !library.catalog.concerns(&news, &view.place, &view.text)
                });
                let is_over = library.catalog.receive(news);
                if let Some(view) = library.view.as_mut().filter(|_| is_same) {
                    view.made_for = Some(library.catalog.changes());
                }
                if is_over {
                    (self.collection.scan, self.collection.scanned) = (None, Some(Instant::now()));
                    self.save_index();
                }
            }
            Event::News(..) => {}
            Event::Add(folder) => {
                self.picking = false;
                if let Some(folder) = folder {
                    self.add_to_library(ctx, &folder);
                }
            }
            Event::Moved(root, to) => {
                self.picking = false;
                if let Some(to) = to {
                    self.move_in_library(ctx, &root, &to);
                }
            }
        }
    }

    pub(super) fn add_to_library(&mut self, ctx: &egui::Context, folder: &Path) {
        let is_first = !self.collection.is_used();
        match self.collection.catalog.add(folder) {
            Ok(()) => {
                self.collection.update_store();
                self.show_place(ctx, if is_first { Place::All } else { Place::Folder(folder.to_owned()) });
                self.scan(ctx);
            }
            Err(e) => self.report(Err(e)),
        }
    }

    /// Photos came from a card to this folder.
    pub(super) fn show_copies(&mut self, ctx: &egui::Context, to: &Path, place: Option<PathBuf>) {
        if !self.collection.catalog.roots().iter().any(|root| to.starts_with(root)) {
            let result = self.collection.catalog.add(to);
            self.report(result);
            self.collection.update_store();
        }
        // Not in the middle of something else.
        if let Some(place) = place.filter(|_| self.grid || self.document.is_none()) {
            self.show_place(ctx, Place::Folder(place));
        }
        self.scan(ctx);
    }

    fn move_in_library(&mut self, ctx: &egui::Context, root: &Path, to: &Path) {
        let (found, looked) = self.collection.catalog.compare(root, to);
        // A few may have been deleted or changed since.
        if found * 2 < looked || looked == 0 {
            let name = folder::name(root);
            self.say(format!("That isn’t the same folder: {found} of {looked} photos of {name} are there"), true);
            return;
        }
        let result = self.collection.catalog.move_to(root, to);
        let is_ok = result.is_ok();
        self.report(result);
        if is_ok {
            self.collection.update_store();
            self.show_place(ctx, Place::Folder(to.to_owned()));
            self.scan(ctx);
        }
    }

    /// Only a copy, so it isn't worth a message if that fails.
    pub(super) fn save_index(&mut self) {
        let library = &mut self.collection;
        if library.saved != library.catalog.changes() && library.catalog.save_index().is_ok() {
            library.saved = library.catalog.changes();
        }
    }

    /// What was saved since the last time.
    fn tell_catalog(&mut self) {
        for (path, (summary, labels)) in self.library.news() {
            self.collection.catalog.saved(&path, summary, labels);
        }
    }

    /// Bring the index and the grid up to date with what has changed.
    pub(super) fn update_library(&mut self, ctx: &egui::Context) {
        if self.collection.renaming.is_some() {
            self.go_on_renaming(SLICE);
            ctx.request_repaint();
        }
        self.tell_catalog();
        let library = &mut self.collection;
        self.strip.nothing = if library.is_shown() { library.nothing() } else { "No photo passes the filter" };
        let changes = library.catalog.changes();
        let Some(view) = &mut library.view else { return };
        if view.made_for == Some(changes) {
            return;
        }
        let is_new = view.made_for.is_none();
        if !is_new {
            // Nobody wants photos to come and go while working on one.
            if !self.grid {
                return;
            }
            if (library.scan.is_some() || library.renaming.is_some())
                && let Some(left) = PAUSE.checked_sub(library.shown.elapsed())
            {
                ctx.request_repaint_after(left);
                return;
            }
        }
        view.made_for = Some(changes);
        library.shown = Instant::now();
        let found = library.catalog.find(&view.place, &view.text, library.order);
        let (mut photos, summaries): (Vec<_>, Vec<_>) = found.into_iter().unzip();
        // Nobody wants a photo to jump away as soon as it gets a star.
        let before = self.strip.photos();
        if !is_new && library.order == Order::Rated && photos.len() == before.len() {
            let all: HashSet<&PathBuf> = photos.iter().collect();
            if before.iter().all(|path| all.contains(path)) {
                photos = before.to_vec();
            }
        }
        self.commit();
        self.library.know_all(photos.iter().zip(summaries));

        let open = self.document.as_ref().map(|document| document.path.clone());
        let before = open.as_ref().and_then(|open| self.strip.photos().iter().position(|path| path == open));
        let next = match &open {
            Some(open) if photos.contains(open) => None,
            _ if is_new => photos.first().cloned(),
            // The one that took its place.
            _ => photos.get(before.unwrap_or(0).min(photos.len().saturating_sub(1))).cloned(),
        };
        // People can't see what isn't shown, so nothing may happen to it.
        if !self.selected.is_empty() {
            let shown: HashSet<&PathBuf> = photos.iter().collect();
            self.selected.retain(|path| shown.contains(path));
        }
        let is_empty = photos.is_empty();
        self.strip.show_photos(photos, is_new || next.is_some());
        if let Some(next) = next {
            self.pinned = None;
            self.go_to(ctx, next);
        } else if is_empty && open.is_some() {
            self.close_photo(ctx);
        }
    }

    pub(super) fn show_sidebar(&mut self, ui: &mut egui::Ui, area: Rect) {
        // Those that aren't shown can't be selected.
        let targets = if self.selected.is_empty() { usize::from(self.document.is_some()) } else { self.selected.len() };
        let library = &mut self.collection;
        library.overview();
        let (Some((_, overview)), view) = (&library.overview, library.view.as_ref()) else { return };
        let state = sidebar::State {
            overview,
            place: view.map(|view| &view.place),
            text: view.map_or("", |view| &view.text),
            scanning: library.scan.is_some(),
            targets,
        };
        let ask = library.sidebar.show(ui, area, &state);
        if let Some(ask) = ask {
            let ctx = ui.ctx().clone();
            self.do_ask(&ctx, ask);
        }
    }

    pub(super) fn do_ask(&mut self, ctx: &egui::Context, ask: Ask) {
        let library = &mut self.collection;
        match ask {
            Ask::Show(place) => self.show_place(ctx, place),
            Ask::Search(text) => {
                let view = library.view.get_or_insert_default();
                // Everywhere: the words may be an album or a folder, too.
                (view.place, view.text, view.made_for) = (Place::All, text, None);
            }
            Ask::AddFolder => self.pick_for_library(ctx, None),
            Ask::Card => self.open_card(ctx),
            Ask::Locate(root) => self.pick_for_library(ctx, Some(root)),
            Ask::RemoveFolder(root) => {
                let result = library.catalog.remove(&root);
                library.update_store();
                self.report(result);
                self.show_place(ctx, Place::All);
                if self.collection.scan.is_some() {
                    self.scan(ctx); // without it
                }
                self.say(format!("{} isn’t in the library anymore. Its files are where they were", folder::name(&root)), false);
            }
            Ask::NewAlbum(name) => {
                let result = library.catalog.new_album(&name);
                self.report(result);
                // Those that were selected before are what it is for.
                if self.selected.len() > 1 {
                    self.label(&Relabel::add(Kind::Album, &name));
                }
            }
            Ask::Rename(old, new) => {
                let result = library.catalog.new_album(&new);
                self.report(result);
                self.change_album(&old, Some(&new));
                if self.collection.view.as_ref().is_some_and(|view| view.place == Place::Album(old)) {
                    self.show_place(ctx, Place::Album(new));
                }
            }
            Ask::Delete(name) => {
                self.change_album(&name, None);
                if self.collection.view.as_ref().is_some_and(|view| view.place == Place::Album(name)) {
                    self.show_place(ctx, Place::All);
                }
            }
            Ask::AddTo(name) => self.label(&Relabel::add(Kind::Album, &name)),
            Ask::TakeOut(name) => self.label(&Relabel::remove(Kind::Album, &name)),
        }
    }

    /// Another name for an album, or none.
    fn change_album(&mut self, old: &str, new: Option<&str>) {
        self.finish_renaming();
        self.tell_catalog(); // or it would find the album as it was before
        let photos = self.collection.catalog.find(&Place::Album(old.to_owned()), "", Order::Name);
        let photos = photos.into_iter().rev().map(|(path, _)| path).collect();
        let change = Relabel { kind: Kind::Album, remove: Some(old.to_owned()), add: new.map(str::to_owned) };
        self.collection.renaming = Some(Renaming { old: old.to_owned(), change, photos, result: Ok(()) });
        // Small ones are done at once.
        self.go_on_renaming(SLICE);
    }

    /// Change the next photos of an album, for about as long as this.
    fn go_on_renaming(&mut self, time: Duration) {
        /// They are written side by side.
        const AT_ONCE: usize = 16;
        let start = Instant::now();
        let Some(mut renaming) = self.collection.renaming.take() else { return };
        self.collection.has = None;
        while !renaming.photos.is_empty() {
            if start.elapsed() >= time {
                self.collection.renaming = Some(renaming);
                return;
            }
            let next = renaming.photos.split_off(renaming.photos.len().saturating_sub(AT_ONCE));
            let result = self.library.label(&next, &renaming.change);
            // The first reason is enough.
            renaming.result = renaming.result.and(result);
        }
        self.report(renaming.result);
        let result = self.collection.catalog.forget_album(&renaming.old);
        self.report(result);
    }

    /// Before anything else happens to albums, and before the program ends.
    pub(super) fn finish_renaming(&mut self) {
        self.go_on_renaming(Duration::MAX);
    }

    /// Change albums or keywords of the selected photos.
    fn label(&mut self, change: &Relabel) {
        self.finish_renaming();
        self.commit();
        self.collection.has = None;
        let targets = self.targets();
        let result = self.library.label(&targets, change);
        let is_ok = result.is_ok();
        self.report(result);
        if let (true, Relabel { kind: Kind::Album, add: Some(name), .. }) = (is_ok, change) {
            let what = if targets.len() == 1 { "1 photo".to_owned() } else { format!("{} photos", sidebar::count(targets.len())) };
            self.say(format!("Added {what} to {name}"), false);
        }
    }

    fn pick_for_library(&mut self, ctx: &egui::Context, root: Option<PathBuf>) {
        if self.picking {
            return;
        }
        self.picking = true;
        let (tx, ctx, dialog) = (self.tx.clone(), ctx.clone(), self.dialog.clone());
        thread::spawn(move || {
            let picked = dialog.pick_folder();
            let event = match root {
                Some(root) => Event::Moved(root, picked),
                None => Event::Add(picked),
            };
            let _ = tx.send(Message::Library(event));
            ctx.request_repaint();
        });
    }

    /// Where the grid would be, while the library has no folder.
    pub(super) fn show_first_steps(&mut self, ui: &mut egui::Ui, area: Rect) {
        if self.collection.is_used() || !self.collection.is_shown() {
            return;
        }
        let place = Rect::from_center_size(area.center() - vec2(0.0, 30.0), vec2(380.0, 150.0).min(area.size()));
        let mut add = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(place), |ui| {
            ui.label(egui::RichText::new("All your photos in one place").font(theme::strong(22.0)).color(BRIGHT));
            ui.add_space(4.0);
            let text = "Add the folders where your photos are. They stay there, and nothing is copied or uploaded.";
            ui.add(egui::Label::new(egui::RichText::new(text).color(MUTED).size(14.0)).wrap());
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                add = ui.add(controls::primary("Add a folder…").min_size(vec2(130.0, 34.0))).clicked();
            });
        });
        if add {
            self.pick_for_library(&ui.ctx().clone(), None);
        }
    }

    /// The dialog for albums and keywords of the selected photos.
    pub(super) fn show_labels(&mut self, ctx: &egui::Context) {
        let open = self.document.as_ref().map(|document| &document.path);
        let is_same = self.collection.has.as_ref().is_some_and(|(photos, _)| match self.selected.is_empty() {
            true => photos.len() == 1 && open.is_some_and(|open| photos.contains(open)),
            false => *photos == self.selected,
        });
        if !is_same {
            // Reads the files of those that aren't in the library, so only once.
            let targets = self.targets();
            if targets.is_empty() {
                self.page = None;
                return;
            }
            let mut all = [BTreeMap::<String, usize>::new(), BTreeMap::new()];
            for path in &targets {
                let read;
                let labels: &Labels = match self.collection.catalog.labels(path) {
                    Some(labels) => labels,
                    None => {
                        read = library::about(path).unwrap_or_default().1;
                        &read
                    }
                };
                for (names, all) in [&labels.albums, &labels.keywords].into_iter().zip(&mut all) {
                    names.iter().for_each(|name| *all.entry(name.clone()).or_default() += 1);
                }
            }
            for (name, _) in &self.collection.overview().albums {
                all[0].entry(name.clone()).or_default();
            }
            self.collection.has = Some((targets.into_iter().collect(), all.map(|all| all.into_iter().collect())));
        }
        self.collection.overview();
        let library = &mut self.collection;
        let (Some((photos, [albums, keywords])), Some((_, overview))) = (&library.has, &library.overview) else { return };
        let borrow = |all: &'_ Vec<(String, usize)>| all.iter().map(|(name, count)| (name.clone(), *count)).collect::<Vec<_>>();
        let (albums, keywords) = (borrow(albums), borrow(keywords));
        let mut known: Vec<_> = overview.keywords.iter().collect();
        known.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let has = Has {
            photos: photos.len(),
            albums: albums.iter().map(|(name, count)| (name.as_str(), *count)).collect(),
            keywords: keywords.iter().map(|(name, count)| (name.as_str(), *count)).collect(),
            all_keywords: known.iter().map(|(name, _)| name.as_str()).collect(),
        };
        let (is_open, label) = sidebar::show_labels(ctx, &mut library.typed, &has);
        if !is_open {
            self.page = None;
            self.collection.has = None;
        }
        if let Some(label) = label {
            let (kind, name, on) = match label {
                Label::Album(name, on) => (Kind::Album, name, on),
                Label::Keyword(name, on) => (Kind::Keyword, name, on),
            };
            if kind == Kind::Album && on && self.collection.is_used() {
                let result = self.collection.catalog.new_album(&name);
                self.report(result);
            }
            self.label(&if on { Relabel::add(kind, &name) } else { Relabel::remove(kind, &name) });
        }
    }
}
