//! In which order photos are shown. The library knows everything about its photos. For a folder that is open
//! by itself, dates are read in the background, so its photos are shown by name until then.

use std::{cmp::Reverse, collections::HashMap};


use super::*;
use crate::{catalog::{self, Order}, versions};

/// Later than this after opening a folder, the open photo doesn't change by itself anymore.
const FIRST: Duration = Duration::from_secs(1);

/// Of the photos of a folder.
pub(super) struct Sorting {
    pub order: Order,
    /// Something changed since they were sorted. Ratings don't count: nobody wants a photo to jump away
    /// as soon as it gets a star.
    due: bool,
    /// When each file was taken.
    dates: HashMap<PathBuf, i64>,
    /// Stops the one who reads them.
    reader: Option<Arc<AtomicBool>>,
    /// Latent opened this one because it was the first by name.
    first: Option<PathBuf>,
}

impl Default for Sorting {
    fn default() -> Self {
        Self { order: Order::Name, due: false, dates: HashMap::new(), reader: None, first: None }
    }
}

impl Sorting {
    /// Another folder is open, and this photo of it if nobody asked for another one.
    pub fn start(&mut self, first: Option<PathBuf>) {
        if let Some(reader) = self.reader.take() {
            reader.store(true, Ordering::Relaxed);
        }
        *self = Self { order: self.order, due: self.order != Order::Name, first, ..Self::default() };
    }

    pub fn dated(&mut self, dates: Vec<(PathBuf, i64)>) {
        self.reader = None;
        self.dates.extend(dates);
    }

    /// Of these photos, the files whose date isn't known.
    fn unknown(&self, photos: &[PathBuf]) -> Vec<PathBuf> {
        let mut files: Vec<_> = photos.iter().map(|path| versions::file(path)).filter(|file| !self.dates.contains_key(&**file)).collect();
        files.sort();
        files.dedup();
        files.into_iter().map(|file| file.into_owned()).collect()
    }
}

impl App {
    /// Of what is shown now.
    pub(super) fn order(&self) -> Order {
        if self.collection.is_shown() { self.collection.order } else { self.sorting.order }
    }

    pub(super) fn sort(&mut self, order: Order) {
        if self.collection.is_shown() {
            self.collection.sort(order);
        } else {
            (self.sorting.order, self.sorting.due, self.sorting.first) = (order, true, None);
        }
        self.strip.reveal();
        self.keep_preferences();
    }

    /// What is in the open folder now.
    pub(super) fn refresh_folder(&mut self, photos: Vec<PathBuf>, current: &Path) {
        if self.sorting.order == Order::Name {
            return self.strip.refresh(photos, current);
        }
        // Everything stays where it is until the new ones can be sorted in.
        let mut new: HashSet<PathBuf> = photos.iter().cloned().collect();
        let mut all: Vec<_> = self.strip.photos().iter().filter(|path| new.remove(*path)).cloned().collect();
        self.sorting.due |= !new.is_empty();
        all.extend(photos.into_iter().filter(|path| new.contains(path)));
        self.strip.refresh(all, current);
    }

    /// Sort the photos of the folder as soon as everything for that is known.
    pub(super) fn sort_folder(&mut self, ctx: &egui::Context) {
        if !self.sorting.due || self.collection.is_shown() {
            return;
        }
        let mut photos = self.strip.photos().to_vec();
        let name = |path: &PathBuf| folder::name(path);
        let by_name = |a: &PathBuf, b: &PathBuf| folder::natural_order(&name(a), &name(b));
        match self.sorting.order {
            Order::Name => photos.sort_by(by_name),
            Order::Rated => {
                if self.library.is_reading() {
                    return;
                }
                photos.sort_by(by_name);
                photos.sort_by_key(|path| Reverse(self.library.summary(path).mark.rating));
            }
            order @ (Order::Newest | Order::Oldest) => {
                let unknown = self.sorting.unknown(&photos);
                if !unknown.is_empty() {
                    return self.read_dates(ctx, unknown);
                }
                photos.sort_by(by_name);
                photos.sort_by_key(|path| self.sorting.dates[&*versions::file(path)]);
                if order == Order::Newest {
                    photos.reverse();
                }
            }
        }
        self.sorting.due = false;
        let first = photos.first().cloned();
        self.strip.show_photos(photos, true);
        let opened = self.sorting.first.take();
        let is_open = opened.is_some() && opened.as_ref() == self.document.as_ref().map(|document| &document.path);
        if is_open && first != opened && self.selected.is_empty() && self.listed.elapsed() < FIRST {
            self.commit();
            self.go_to(ctx, first.expect("there is an open one"));
        }
    }

    fn read_dates(&mut self, ctx: &egui::Context, files: Vec<PathBuf>) {
        if self.sorting.reader.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.sorting.reader = Some(stop.clone());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let date = |file: PathBuf| {
                let is_wanted = !stop.load(Ordering::Relaxed);
                // One that can't be read has to have some date, or it would be read again and again.
                let taken = is_wanted.then(|| catch_unwind(|| catalog::taken(&file)).unwrap_or(0));
                (file, taken.unwrap_or(0))
            };
            // Not on the threads that are needed for the open photo.
            let readers = rayon::ThreadPoolBuilder::new().num_threads(catalog::READERS).build();
            let dates = match readers {
                Ok(readers) => readers.install(|| files.into_par_iter().map(date).collect()),
                Err(_) => files.into_iter().map(date).collect(),
            };
            if !stop.load(Ordering::Relaxed) {
                let _ = tx.send(Message::Dated(dates));
                ctx.request_repaint();
            }
        });
    }
}

/// The button with the list of orders. Returns the one that was chosen.
pub(super) fn order_button(ui: &mut egui::Ui, order: Order) -> Option<Order> {
    let now = Order::ALL.iter().find(|(one, _)| *one == order).map_or("", |(_, name)| name);
    let button = controls::icon_button(ui, Icon::Sort, false, &format!("Order of the photos: {now}"));
    let mut chosen = None;
    egui::Popup::menu(&button).show(|ui| {
        ui.set_width(150.0);
        for (one, name) in Order::ALL {
            if ui.selectable_label(one == order, name).clicked() {
                chosen = Some(one);
                ui.close();
            }
        }
    });
    chosen
}
