//! The thumbnails, in a row below the photo or as a grid that fills the window: which photos are
//! shown, their stars and flags, and the filter.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use eframe::egui::{
    self, Align2, Color32, Popup, PopupCloseBehavior, Rect, Sense, Shape, Stroke, Vec2,
    pos2, vec2,
};

use serde::{Deserialize, Serialize};

use crate::{
    display::Display,
    folder::{self, Thumbnails, Wanted},
    library::{Change, Flag, Library, Mark, Summary},
    menu::{self, Command},
    theme::{self, ACCENT, FAINT, MUTED, RED, TEXT},
    thumbs::Store,
    versions,
};

pub const HEIGHT: f32 = 104.0;
const CELL: Vec2 = vec2(132.0, 88.0);
const CELL_GAP: f32 = 6.0;
/// How wide a cell of the grid can be. Thumbnails have 256 pixels.
pub const GRID_SIZES: std::ops::RangeInclusive<f32> = 140.0..=290.0;
pub const USUAL_GRID_SIZE: f32 = 190.0;
/// For the name and the stars, below each photo of the grid.
const CAPTION: f32 = 24.0;

/// Which photos to show. A photo has to pass all of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    /// At least this many.
    pub stars: u8,
    pub picks: bool,
    pub hide_rejected: bool,
    pub edited: bool,
    /// Only those with a mask that Latent isn't sure about. For now, and not for the next start.
    #[serde(skip)]
    pub unsure: bool,
}

impl Filter {
    fn passes(&self, photo: Summary) -> bool {
        photo.mark.rating >= self.stars
            && (!self.picks || photo.mark.flag == Flag::Pick)
            && (!self.hide_rejected || photo.mark.flag != Flag::Reject)
            && (!self.edited || photo.edited)
            && (!self.unsure || photo.unsure)
    }

    fn is_on(&self) -> bool {
        *self != Self::default()
    }
}

/// A click in the filmstrip.
#[derive(Debug, PartialEq)]
pub enum Click {
    Open(PathBuf),
    /// The second click on a photo in the grid: show it large.
    Enlarge(PathBuf),
    /// With Ctrl: add to the selection or take away.
    Toggle(PathBuf),
    /// With Shift: everything from the open photo to this one.
    Extend(PathBuf),
    /// On a star or flag.
    Mark(PathBuf, Change),
    /// In the menu of a photo.
    Do(PathBuf, Command),
}

pub struct Filmstrip {
    /// Everything in the folder.
    photos: Vec<PathBuf>,
    /// Which of them pass the filter, in order.
    shown: Vec<u32>,
    filter: Filter,
    /// What it was before only masks to check were shown.
    usual: Option<Filter>,
    /// The state of the library that `shown` was made from. `None`: make it again.
    made_for: Option<u64>,
    /// How many have a mask that Latent isn't sure about, once somebody asked.
    unsure: Option<usize>,
    /// Where the photo was that somebody asked for the last time. It's mostly the open one.
    found: Cell<usize>,
    thumbnails: Thumbnails,
    /// Bring the open photo into view on the next frame.
    reveal: bool,
    /// How wide the cells of the grid should be at least.
    pub grid_size: f32,
    /// How many are next to each other.
    columns: usize,
    /// The grid wasn't there in the last frame.
    is_new_grid: bool,
    /// What to say when no photo is shown.
    pub nothing: &'static str,
    /// For the menu of a photo.
    pub about: menu::About,
}

impl Filmstrip {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            photos: Vec::new(),
            shown: Vec::new(),
            filter: Filter::default(),
            usual: None,
            made_for: None,
            unsure: None,
            found: Cell::new(0),
            thumbnails: Thumbnails::new(ctx),
            reveal: false,
            grid_size: USUAL_GRID_SIZE,
            columns: 1,
            is_new_grid: true,
            nothing: "",
            about: Default::default(),
        }
    }

    pub fn set_store(&mut self, store: Arc<Store>) {
        self.thumbnails.set_store(store);
    }

    pub fn set_display(&mut self, display: Option<Arc<Display>>) {
        self.thumbnails.set_display(display);
    }

    pub fn set_photos(&mut self, photos: Vec<PathBuf>) {
        let folder = |photos: &[PathBuf]| photos.first().and_then(|p| Some(p.parent()?.to_owned()));
        if folder(&self.photos) != folder(&photos) {
            self.thumbnails.clear();
        }
        self.photos = photos;
        self.made_for = None;
        self.reveal = true;
    }

    /// Photos from anywhere. With `reveal`, the open one comes into view.
    pub fn show_photos(&mut self, photos: Vec<PathBuf>, reveal: bool) {
        if self.photos != photos {
            self.photos = photos;
            self.made_for = None;
        }
        self.reveal |= reveal;
    }

    /// Another photo is open now.
    pub fn reveal(&mut self) {
        self.reveal = true;
    }

    /// Don't scroll to the open photo, because the user has just seen it.
    pub fn stay(&mut self) {
        self.reveal = false;
    }

    /// What is in the folder now. The open photo stays, even if its file is gone.
    pub fn refresh(&mut self, mut photos: Vec<PathBuf>, current: &Path) {
        if !photos.iter().any(|path| path == current) {
            let place = self.photos.iter().position(|path| path == current).unwrap_or(0);
            photos.insert(place.min(photos.len()), current.to_owned());
        }
        if self.photos != photos {
            self.photos = photos;
            self.made_for = None;
        }
    }

    /// New versions come after the others of their photo.
    pub fn insert(&mut self, versions: Vec<PathBuf>) {
        let mut new: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        for version in versions {
            new.entry(versions::file(&version).into_owned()).or_default().push(version);
        }
        let mut all = Vec::with_capacity(self.photos.len() + new.len());
        for path in std::mem::take(&mut self.photos).into_iter().rev() {
            // Backwards, so the first one that is found is the last of its photo.
            let file = versions::file(&path);
            if let Some(versions) = new.remove(&*file) {
                all.extend(versions.into_iter().rev());
            }
            drop(file);
            all.push(path);
        }
        all.reverse();
        self.photos = all;
        self.made_for = None;
    }

    /// A photo that was made from this one.
    pub fn insert_after(&mut self, photo: &Path, new: PathBuf) {
        if !self.photos.contains(&new) {
            let place = self.photos.iter().position(|path| path == photo).map_or(self.photos.len(), |i| i + 1);
            self.photos.insert(place, new);
            self.made_for = None;
        }
    }

    pub fn remove(&mut self, version: &Path) {
        self.photos.retain(|path| path != version);
        self.made_for = None;
    }

    pub fn remove_all(&mut self, gone: &HashSet<PathBuf>) {
        self.photos.retain(|path| !gone.contains(path));
        self.made_for = None;
    }

    /// Apply the filter again if anything it depends on has changed. Photos that aren't shown
    /// can't stay selected, or people would change photos they don't see.
    pub fn update(&mut self, library: &mut Library, selected: &mut HashSet<PathBuf>) {
        library.receive();
        let changes = library.changes();
        if self.made_for == Some(changes) {
            return;
        }
        self.made_for = Some(changes);
        self.unsure = None;
        let filter = self.filter;
        let passes = |path: &PathBuf| !filter.is_on() || filter.passes(library.summary(path));
        let all = self.photos.iter().zip(0..);
        self.shown = all
            .filter(|(path, _)| passes(path))
            .map(|(_, i)| i)
            .collect();
        selected.retain(passes);
    }

    /// Everything in the folder.
    pub fn photos(&self) -> &[PathBuf] {
        &self.photos
    }

    pub fn shown(&self) -> impl Iterator<Item = &PathBuf> {
        self.shown.iter().map(|i| &self.photos[*i as usize])
    }

    /// How many photos have a mask that Latent isn't sure about.
    pub fn unsure(&mut self, library: &Library) -> usize {
        let count = || self.photos.iter().filter(|path| library.summary(path).unsure).count();
        *self.unsure.get_or_insert_with(count)
    }

    /// Where it is in the folder.
    fn index(&self, path: &Path) -> Option<usize> {
        let last = self.found.get();
        if self.photos.get(last).is_none_or(|there| there != path) {
            self.found.set(self.photos.iter().position(|p| p == path)?);
        }
        Some(self.found.get())
    }

    /// How many photos before `path` are shown. That is its place if it is shown itself.
    fn place(&self, path: &Path) -> Option<(usize, bool)> {
        let index = self.index(path)? as u32;
        Some(match self.shown.binary_search(&index) {
            Ok(place) => (place, true),
            Err(place) => (place, false),
        })
    }

    /// The photo `by` steps from `path`, which doesn't have to be shown itself.
    pub fn step(&self, path: &Path, by: isize) -> Option<&PathBuf> {
        let (place, is_shown) = self.place(path)?;
        // Between two photos, the next one is already at `place`.
        let by = if !is_shown && by > 0 { by - 1 } else { by };
        self.shown().nth(place.checked_add_signed(by)?)
    }

    /// Its place among those that are shown, from 1, and how many there are.
    pub fn count(&self, path: &Path) -> (Option<usize>, usize) {
        let place = self.place(path).filter(|(_, is_shown)| *is_shown);
        (place.map(|(place, _)| place + 1), self.shown.len())
    }

    /// The photo one row below or above in the grid.
    pub fn row(&self, path: &Path, down: bool) -> Option<&PathBuf> {
        let (place, _) = self.place(path)?;
        let last = self.shown.len().checked_sub(1)?;
        let wanted = match down {
            false => place.checked_sub(self.columns)?,
            // The last row may be shorter.
            true if place / self.columns < last / self.columns => (place + self.columns).min(last),
            true => return None,
        };
        self.shown().nth(wanted)
    }

    /// The first or last one.
    pub fn end(&self, last: bool) -> Option<&PathBuf> {
        let i = if last { self.shown.last() } else { self.shown.first() }?;
        Some(&self.photos[*i as usize])
    }

    /// The shown photos from one to the other.
    pub fn between(&self, a: &Path, b: &Path) -> impl Iterator<Item = &PathBuf> {
        let index = |path: &Path| self.photos.iter().position(|p| p == path);
        let range = index(a).zip(index(b)).map(|(a, b)| a.min(b)..=a.max(b));
        let shown = self.shown.iter().map(|i| *i as usize);
        shown
            .filter(move |i| range.as_ref().is_some_and(|range| range.contains(i)))
            .map(|i| &self.photos[i])
    }

    /// Nothing is still loading. For screenshots.
    pub fn is_done(&self, library: &Library) -> bool {
        !library.is_reading() && self.thumbnails.is_done()
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        current: &Path,
        selected: &HashSet<PathBuf>,
        library: &mut Library,
    ) -> Option<Click> {
        let mut clicked = None;
        let step = CELL.x + CELL_GAP;
        self.is_new_grid = true;
        self.say_if_empty(ui);
        // Let an ordinary mouse wheel, which only scrolls vertically, move the strip.
        ui.style_mut().always_scroll_the_only_direction = true;
        // Without names of their own, all scroll areas of the window share one position.
        let area = egui::ScrollArea::horizontal().id_salt("filmstrip");
        let mut area = area.auto_shrink(false);
        if std::mem::take(&mut self.reveal)
            && let Some((place, _)) = self.place(current)
        {
            let middle = place as f32 * step + CELL.x / 2.0;
            area = area.horizontal_scroll_offset((middle - ui.available_width() / 2.0).max(0.0));
        }
        // Only the visible cells are laid out and loaded, so folder size doesn't matter.
        area.show_viewport(ui, |ui, visible| {
            let count = self.shown.len();
            let width = (count as f32 * step - CELL_GAP).max(0.0);
            let (strip, _) = ui.allocate_exact_size(vec2(width, CELL.y), Sense::hover());
            let first = ((visible.left() / step).max(0.0) as usize).min(count);
            let last = ((visible.right() / step).ceil().max(0.0) as usize).min(count);
            let place = |i: usize| {
                Rect::from_min_size(strip.min + vec2(i as f32 * step, 0.0), CELL)
            };
            clicked = self.cells(ui, first..last.max(first), place, false, current, selected, library);
        });
        clicked
    }

    fn say_if_empty(&self, ui: &egui::Ui) {
        if self.shown.is_empty() {
            let text = if self.photos.is_empty() { self.nothing } else { "No photo passes the filter" };
            let middle = ui.max_rect().center();
            ui.painter().text(middle, Align2::CENTER_CENTER, text, theme::font(13.0), MUTED);
        }
    }

    /// Load and draw some of the shown photos.
    #[expect(clippy::too_many_arguments)]
    fn cells(
        &mut self,
        ui: &egui::Ui,
        range: Range<usize>,
        place: impl Fn(usize) -> Rect,
        is_grid: bool,
        current: &Path,
        selected: &HashSet<PathBuf>,
        library: &mut Library,
    ) -> Option<Click> {
        let mut clicked = None;
        let shown = self.shown[range.clone()].iter().map(|i| &self.photos[*i as usize]);
        self.thumbnails.request(shown.clone(), library.changes(), |path| {
            match library.committed(path) {
                _ if !library.summary(path).edited => Wanted::With(None),
                Some(edits) => Wanted::With(Some(edits.clone())),
                // Not here: a disk in the network may take its time.
                None => Wanted::AsSaved,
            }
        });
        for (i, path) in range.zip(shown) {
            let looks = Looks {
                photo: library.summary(path),
                texture: self.thumbnails.get(path).flatten(),
                is_open: path == current,
                is_selected: selected.contains(path),
                is_grid,
                about: self.about,
            };
            clicked = clicked.or(show_cell(ui, place(i), path, &looks));
        }
        clicked
    }

    /// All photos next to and below each other.
    pub fn show_grid(
        &mut self,
        ui: &mut egui::Ui,
        current: &Path,
        selected: &HashSet<PathBuf>,
        library: &mut Library,
    ) -> Option<Click> {
        self.say_if_empty(ui);
        // The scroll bar is on top of the margin on the right.
        let width = ui.available_width() - 14.0;
        let columns = ((width + CELL_GAP) / (self.grid_size + CELL_GAP)).floor().max(1.0);
        let same_columns = self.columns == columns as usize;
        self.columns = columns as usize;
        let cell = ((width + CELL_GAP) / columns - CELL_GAP).floor();
        let cell = vec2(cell, (cell * 0.7).floor() + CAPTION);
        let step = cell + Vec2::splat(CELL_GAP);
        const MARGIN: f32 = 12.0;
        let rows = self.shown.len().div_ceil(self.columns);
        let mut area = egui::ScrollArea::vertical().id_salt("grid").auto_shrink(false);
        let reveal = std::mem::take(&mut self.reveal) || !same_columns;
        let row = self.place(current).map(|(place, _)| MARGIN + (place / self.columns) as f32 * step.y);
        if std::mem::take(&mut self.is_new_grid)
            && let Some(top) = row
        {
            area = area.vertical_scroll_offset((top + (cell.y - ui.available_height()) / 2.0).max(0.0));
        }
        let mut clicked = None;
        area.show_viewport(ui, |ui, visible| {
            let height = (rows as f32 * step.y - CELL_GAP).max(0.0) + 2.0 * MARGIN;
            let (grid, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            if let (true, Some(top)) = (reveal, row) {
                let row = Rect::from_min_size(grid.min + vec2(0.0, top), vec2(width, cell.y)).expand2(vec2(0.0, MARGIN));
                ui.scroll_to_rect_animation(row, None, egui::style::ScrollAnimation::none());
            }
            // Only the visible rows are laid out and loaded.
            let visible = visible.translate(vec2(0.0, -MARGIN));
            let first = ((visible.top() / step.y).max(0.0) as usize).min(rows) * self.columns;
            let last = ((visible.bottom() / step.y).ceil().max(0.0) as usize).min(rows) * self.columns;
            let last = last.min(self.shown.len());
            let columns = self.columns;
            let place = |i: usize| {
                let at = vec2((i % columns) as f32, (i / columns) as f32) * step;
                Rect::from_min_size(grid.min + vec2(0.0, MARGIN) + at, cell)
            };
            clicked = self.cells(ui, first.min(last)..last, place, true, current, selected, library);
        });
        clicked
    }

    /// How many photos are shown.
    fn count_text(&self) -> String {
        match self.photos.len() {
            total if self.filter.is_on() => format!("{} of {total} photos", self.shown.len()),
            1 => "1 photo".to_owned(),
            total => format!("{total} photos"),
        }
    }

    /// The room that [`Self::filter_button`] needs.
    pub fn filter_width(&self, ui: &egui::Ui) -> f32 {
        let text = ui.painter().layout_no_wrap(self.count_text(), theme::font(13.0), TEXT);
        (text.size().x + 2.0 * ui.spacing().button_padding.x).ceil().max(130.0)
    }

    /// The button that opens the filter. Its text says how many photos are shown.
    pub fn filter_button(&mut self, ui: &mut egui::Ui, area: Rect) {
        let text = egui::RichText::new(self.count_text());
        let text = if self.filter.is_on() { text.color(ACCENT) } else { text };
        let button = ui.put(area, egui::Button::new(text).min_size(area.size()));
        let button = button.on_hover_text("Show only some of them");
        let mut filter = self.filter;
        Popup::menu(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(190.0);
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.horizontal(|ui| {
                    ui.label("At least");
                    let (area, _) = ui.allocate_exact_size(vec2(5.0 * 16.0, 18.0), Sense::hover());
                    if let Some(stars) = show_stars(ui, area, filter.stars) {
                        filter.stars = stars;
                    }
                });
                ui.checkbox(&mut filter.picks, "Only picks");
                ui.checkbox(&mut filter.hide_rejected, "Hide rejected");
                ui.checkbox(&mut filter.edited, "Only edited");
                ui.checkbox(&mut filter.unsure, "Only masks to check");
                if ui
                    .add_enabled(filter.is_on(), egui::Button::new("Show all"))
                    .clicked()
                {
                    filter = Filter::default();
                }
            });
        self.set_filter(filter);
    }

    /// Show only photos with masks to check, or what was shown before.
    pub fn show_unsure(&mut self, on: bool) {
        let filter = if on {
            self.usual = self.usual.or(Some(self.usual_filter()));
            Filter { unsure: true, ..Filter::default() }
        } else {
            self.usual_filter()
        };
        self.set_filter(filter);
        self.usual = self.usual.filter(|_| on);
    }

    /// The one to remember.
    pub fn usual_filter(&self) -> Filter {
        self.usual.unwrap_or(Filter { unsure: false, ..self.filter })
    }

    pub fn set_filter(&mut self, filter: Filter) {
        if self.filter != filter {
            self.filter = filter;
            self.made_for = None;
            self.reveal = true;
        }
    }
}

struct Looks<'a> {
    photo: Summary,
    texture: Option<&'a egui::TextureHandle>,
    is_open: bool,
    is_selected: bool,
    is_grid: bool,
    about: menu::About,
}

fn show_cell(ui: &egui::Ui, cell: Rect, path: &Path, looks: &Looks) -> Option<Click> {
    let name = folder::name(path);
    let mut response = ui.interact(cell, ui.scope_id().with(path), Sense::click());
    if !looks.is_grid {
        response = response.on_hover_text(&name);
    }
    // Also while the pointer is on a star.
    let is_hovered = ui.rect_contains_pointer(cell);
    let painter = ui.painter();
    let fill = match (looks.is_selected, is_hovered) {
        (true, _) => theme::CELL_SELECTED,
        (_, true) => theme::CELL_HOVER,
        _ => theme::CELL,
    };
    painter.rect_filled(cell, theme::RADIUS, fill);
    let Mark { rating, flag } = looks.photo.mark;
    if let Some(texture) = looks.texture {
        let size = texture.resolution_vec2();
        let inner = if looks.is_grid { cell.with_max_y(cell.bottom() - CAPTION + 2.0) } else { cell };
        let inner = inner.shrink(if looks.is_grid { 6.0 } else { 4.0 });
        let scale = (inner.width() / size.x).min(inner.height() / size.y);
        let image = Rect::from_center_size(inner.center(), size * scale);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let is_rejected = flag == Flag::Reject;
        let tint = Color32::from_gray(if is_rejected { 90 } else { 255 });
        painter.image(texture.id(), image, uv, tint);
    } else {
        // Still loading, or a format without a preview.
        let short: String = name.chars().take(18).collect();
        let font = theme::font(11.0);
        painter.text(
            cell.center(),
            Align2::CENTER_CENTER,
            short,
            font,
            MUTED,
        );
    }
    if looks.is_grid && looks.texture.is_some() {
        let free = cell.with_min_x(cell.left() + 70.0).with_min_y(cell.bottom() - CAPTION);
        let color = if looks.is_open || looks.is_selected { TEXT } else { MUTED };
        let mut text = egui::text::LayoutJob::simple_singleline(name, theme::font(11.5), color);
        text.wrap = egui::text::TextWrapping::truncate_at_width(free.width() - 8.0);
        let text = painter.layout_job(text);
        painter.galley(pos2(free.right() - 8.0 - text.size().x, free.center().y - text.size().y / 2.0), text, color);
    }
    if looks.is_open {
        let stroke = Stroke::new(2.0, ACCENT);
        painter.rect_stroke(cell, theme::RADIUS, stroke, egui::StrokeKind::Inside);
    }
    if looks.photo.edited {
        let at = cell.right_top() + vec2(-9.0, 9.0);
        painter.circle(at, 4.0, ACCENT, Stroke::new(1.0, Color32::BLACK));
    }

    // Dark behind the symbols, so that they can be seen on a bright photo.
    let shade = |area: Rect| painter.rect_filled(area, 3.0, Color32::from_black_alpha(150));
    let mut change = None;
    let stars = Rect::from_min_size(cell.left_bottom() + vec2(4.0, -18.0), vec2(60.0, 14.0));
    let flags = Rect::from_min_size(cell.min + vec2(4.0, 4.0), vec2(32.0, 14.0));
    let id = ui.scope_id().with(path);
    if is_hovered {
        shade(stars);
        shade(flags);
        change = rate(ui, stars, id, rating).map(Change::Rating);
        change = change.or(set_flag(ui, flags, id, flag).map(Change::Flag));
    } else {
        if rating > 0 {
            let stars = stars.with_max_x(stars.left() + 12.0 * f32::from(rating));
            shade(stars);
            for i in 0..rating {
                star(ui, part(stars, i, rating), TEXT);
            }
        }
        if flag != Flag::None {
            let flags = part(flags, 0, 2);
            shade(flags);
            flag_symbol(ui, flags, flag, None);
        }
    }
    if let Some(number) = versions::number(path) {
        let bottom = if looks.is_grid { cell.bottom() - CAPTION - 4.0 } else { cell.bottom() - 4.0 };
        let badge = Rect::from_min_max(pos2(cell.right() - 24.0, bottom - 16.0), pos2(cell.right() - 6.0, bottom));
        shade(badge);
        painter.text(badge.center(), Align2::CENTER_CENTER, number, theme::strong(11.0), TEXT);
    }
    if let Some(change) = change {
        return Some(Click::Mark(path.to_owned(), change));
    }
    let mut chosen = None;
    response.context_menu(|ui| {
        let about = if looks.is_selected { looks.about } else { menu::About { selected: 1, ..looks.about } };
        chosen = menu::for_photo(ui, about);
    });
    if let Some(command) = chosen {
        return Some(Click::Do(path.to_owned(), command));
    }
    // egui counts a click on another photo a moment before as well, which makes it three.
    let is_second = response.double_clicked() || response.triple_clicked();
    response.clicked().then(|| {
        let keys = ui.input(|i| i.modifiers);
        let path = path.to_owned();
        match (keys.command, keys.shift) {
            (true, _) => Click::Toggle(path),
            (_, true) => Click::Extend(path),
            _ if looks.is_grid && is_second => Click::Enlarge(path),
            _ => Click::Open(path),
        }
    })
}

/// Stars and flags to click on, for the status bar.
pub const MARK_WIDTH: f32 = 130.0;

pub fn show_mark(ui: &egui::Ui, area: Rect, mark: Mark) -> Option<Change> {
    let id = ui.scope_id().with("mark");
    let (flags, stars) = area.split_left_right_at_x(area.left() + 40.0);
    let flag = set_flag(ui, flags, id, mark.flag).map(Change::Flag);
    let stars = stars.with_min_x(stars.left() + 10.0);
    flag.or(rate(ui, stars, id, mark.rating).map(Change::Rating))
}

/// Five stars. Returns the number that was clicked, or 0 if that is how many there were.
pub fn show_stars(ui: &egui::Ui, area: Rect, rating: u8) -> Option<u8> {
    rate(ui, area, ui.scope_id().with("stars"), rating)
}

fn rate(ui: &egui::Ui, area: Rect, id: egui::Id, rating: u8) -> Option<u8> {
    let mut clicked = None;
    for i in 0..5 {
        let part = part(area, i, 5);
        let response = ui
            .interact(part, id.with(i), Sense::click())
            .on_hover_text("Stars (0 to 5)");
        let color = match (i < rating, response.hovered()) {
            (_, true) => ACCENT,
            (true, _) => TEXT,
            _ => FAINT,
        };
        star(ui, part, color);
        if response.clicked() {
            clicked = Some(if rating == i + 1 { 0 } else { i + 1 });
        }
    }
    clicked
}

/// A pick and a reject symbol. Clicking the one that is set takes it away.
fn set_flag(ui: &egui::Ui, area: Rect, id: egui::Id, flag: Flag) -> Option<Flag> {
    let mut clicked = None;
    let choices = [(Flag::Pick, "Pick (Z)"), (Flag::Reject, "Reject (X)")];
    for (i, (choice, hint)) in (0..).zip(choices) {
        let part = part(area, i, 2);
        let response = ui
            .interact(part, id.with(hint), Sense::click())
            .on_hover_text(hint);
        let color = match (flag == choice, response.hovered()) {
            (true, _) => None,
            (_, true) => Some(ACCENT),
            _ => Some(FAINT),
        };
        flag_symbol(ui, part, choice, color);
        if response.clicked() {
            clicked = Some(if flag == choice { Flag::None } else { choice });
        }
    }
    clicked
}

/// One of `count` equal parts side by side.
fn part(area: Rect, i: u8, count: u8) -> Rect {
    let width = area.width() / f32::from(count);
    let min = area.min + vec2(width * f32::from(i), 0.0);
    Rect::from_min_size(min, vec2(width, area.height()))
}

// The font has none of these symbols.

fn star(ui: &egui::Ui, area: Rect, color: Color32) {
    const INNER: f32 = 0.45;
    let radius = (area.width().min(area.height()) / 2.0).min(6.0);
    let at = |turns: f32, reach: f32| {
        let angle = (turns - 0.25) * std::f32::consts::TAU;
        area.center() + Vec2::angled(angle) * radius * reach
    };
    // Every point of the star reaches across the middle, which leaves no gaps between them.
    for i in 0..5 {
        let tip = i as f32 / 5.0;
        let kite = [
            at(tip, 1.0),
            at(tip + 0.1, INNER),
            at(tip + 0.5, INNER),
            at(tip - 0.1, INNER),
        ];
        let shape = Shape::convex_polygon(kite.to_vec(), color, Stroke::NONE);
        ui.painter().add(shape);
    }
}

/// `color`: other than the usual one.
fn flag_symbol(ui: &egui::Ui, area: Rect, flag: Flag, color: Option<Color32>) {
    let (painter, middle) = (ui.painter(), area.center());
    match flag {
        Flag::None => {}
        Flag::Pick => {
            let color = color.unwrap_or(Color32::WHITE);
            let pole = [middle + vec2(-3.5, -5.0), middle + vec2(-3.5, 5.0)];
            painter.line_segment(pole, Stroke::new(1.5, color));
            let cloth = [
                pole[0],
                middle + vec2(4.5, -5.0),
                middle + vec2(4.5, 0.5),
                middle + vec2(-3.5, 0.5),
            ];
            painter.add(Shape::convex_polygon(cloth.to_vec(), color, Stroke::NONE));
        }
        Flag::Reject => {
            let stroke = Stroke::new(2.0, color.unwrap_or(RED));
            for side in [-1.0, 1.0] {
                let arm = vec2(3.5, 3.5 * side);
                painter.line_segment([middle - arm, middle + arm], stroke);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput};

    struct Harness {
        ctx: egui::Context,
        strip: Filmstrip,
        library: Library,
        selected: HashSet<PathBuf>,
        folder: PathBuf,
        time: f64,
    }

    impl Harness {
        fn new(name: &str, photos: usize) -> Self {
            let folder =
                std::env::temp_dir().join(format!("latent-strip-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let ctx = egui::Context::default();
            let mut strip = Filmstrip::new(&ctx);
            strip.set_photos(
                (0..photos)
                    .map(|i| folder.join(format!("{i}.none")))
                    .collect(),
            );
            let mut harness = Self {
                ctx,
                strip,
                library: Library::default(),
                selected: HashSet::new(),
                folder,
                time: 0.0,
            };
            harness.update();
            harness
        }

        fn photo(&self, i: usize) -> PathBuf {
            self.folder.join(format!("{i}.none"))
        }

        fn update(&mut self) {
            self.strip.update(&mut self.library, &mut self.selected);
        }

        fn mark(&mut self, i: usize, change: Change) {
            self.library.mark(&[self.photo(i)], change).unwrap();
            self.update();
        }

        fn filter(&mut self, filter: Filter) {
            self.strip.set_filter(filter);
            self.update();
        }

        fn shown(&self) -> Vec<usize> {
            self.strip.shown().map(|path| number(path)).collect()
        }

        fn step(&self, from: usize, by: isize) -> Option<usize> {
            self.strip
                .step(&self.photo(from), by)
                .map(|path| number(path))
        }

        fn frame(&mut self, events: Vec<Event>) -> Option<Click> {
            self.time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, HEIGHT))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut clicked = None;
            let (strip, library, selected) = (&mut self.strip, &mut self.library, &self.selected);
            let _ = self.ctx.run_ui(input, |ui| {
                clicked = strip.show(ui, Path::new(""), selected, library);
            });
            clicked
        }

        fn click(&mut self, at: Pos2) -> Option<Click> {
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(at)]);
            self.frame(vec![]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)])
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn number(path: &Path) -> usize {
        path.file_stem().unwrap().to_str().unwrap().parse().unwrap()
    }

    #[test]
    fn the_mouse_wheel_scrolls_the_filmstrip() {
        let mut h = Harness::new("wheel", 100);
        let at = pos2(500.0, 50.0);
        h.frame(vec![Event::PointerMoved(at)]);
        h.frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -1380.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
        (0..60).for_each(|_| drop(h.frame(vec![])));
        // A click in the same place must land on a later photo after scrolling down.
        let Some(Click::Open(clicked)) = h.click(at) else {
            panic!("no photo was clicked");
        };
        let index = number(&clicked);
        assert!((12..=15).contains(&index), "{index}");
    }

    #[test]
    fn stars_and_flags_can_be_clicked() {
        let mut h = Harness::new("click", 3);
        h.frame(vec![]);
        // Find out where the first cell is: its middle opens it.
        let origin = (0..40)
            .map(|i| i as f32)
            .find(|x| matches!(h.click(pos2(*x, 50.0)), Some(Click::Open(_))));
        let corner = pos2(origin.unwrap(), 0.0);
        let mut found = Vec::new();
        for y in [12.0, 77.0] {
            for x in [10.0, 28.0, 46.0] {
                if let Some(Click::Mark(path, change)) = h.click(corner + vec2(x, y)) {
                    assert_eq!(number(&path), 0);
                    found.push(change);
                }
            }
        }
        for change in [
            Change::Flag(Flag::Pick),
            Change::Flag(Flag::Reject),
            Change::Rating(1),
            Change::Rating(4),
        ] {
            assert!(
                found.contains(&change),
                "{change:?} is missing in {found:?}"
            );
        }
    }

    #[test]
    fn showing_thumbnails_does_not_read_files_on_the_thread_of_the_window() {
        let mut h = Harness::new("unread", 3);
        let paths = [0, 1, 2].map(|i| h.photo(i));
        h.library.change_together(paths.to_vec(), None, |_, edits| edits.exposure = 1.0).unwrap();
        // Only the index knows them now.
        let summaries = paths.each_ref().map(|path| h.library.summary(path));
        h.library = Library::default();
        h.library.know_all(paths.iter().zip(summaries));
        h.update();
        let ctx = h.ctx.clone();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            h.strip.show(ui, &paths[0], &h.selected, &mut h.library);
        });
        assert!(paths.iter().all(|path| h.library.summary(path).edited && h.library.committed(path).is_none()));
    }

    #[test]
    fn the_filter_needs_everything_to_match() {
        let mut h = Harness::new("filter", 6);
        h.mark(1, Change::Rating(3));
        h.mark(2, Change::Rating(5));
        h.mark(2, Change::Flag(Flag::Pick));
        h.mark(3, Change::Flag(Flag::Pick));
        h.mark(4, Change::Flag(Flag::Reject));
        let path = h.photo(5);
        h.library.photo(&path).edits.exposure = 1.0;
        let none = Filter::default();
        h.filter(Filter {
            edited: true,
            ..none
        });
        assert_eq!(h.shown(), [0usize; 0], "an unfinished change doesn't count");
        h.library.photo(&path).commit(&path).unwrap();
        h.update();
        assert_eq!(h.shown(), [5]);
        h.filter(Filter { stars: 3, ..none });
        assert_eq!(h.shown(), [1, 2]);
        h.filter(Filter {
            picks: true,
            ..none
        });
        assert_eq!(h.shown(), [2, 3]);
        h.filter(Filter {
            stars: 1,
            picks: true,
            ..none
        });
        assert_eq!(h.shown(), [2]);
        h.filter(Filter {
            hide_rejected: true,
            ..none
        });
        assert_eq!(h.shown(), [0, 1, 2, 3, 5]);
        h.filter(none);
        assert_eq!(h.shown().len(), 6);
    }

    #[test]
    fn stepping_skips_what_is_hidden() {
        let mut h = Harness::new("step", 8);
        for i in [2, 4, 6] {
            h.mark(i, Change::Flag(Flag::Pick));
        }
        assert_eq!(h.step(2, 1), Some(3));
        h.filter(Filter {
            picks: true,
            ..Default::default()
        });
        assert_eq!(
            (h.step(2, 1), h.step(4, -1), h.step(2, 2)),
            (Some(4), Some(2), Some(6))
        );
        // From a photo that is hidden itself.
        assert_eq!((h.step(3, 1), h.step(3, -1)), (Some(4), Some(2)));
        assert_eq!((h.step(0, 1), h.step(7, -1)), (Some(2), Some(6)));
        assert_eq!(
            (h.step(6, 1), h.step(2, -1), h.step(7, 1), h.step(0, -1)),
            (None, None, None, None)
        );
        let between: Vec<usize> = h
            .strip
            .between(&h.photo(5), &h.photo(1))
            .map(|path| number(path))
            .collect();
        assert_eq!(between, [2, 4]);
    }

    #[test]
    fn hidden_photos_do_not_stay_selected() {
        let mut h = Harness::new("selected", 4);
        h.filter(Filter {
            hide_rejected: true,
            ..Default::default()
        });
        h.selected = [h.photo(0), h.photo(1)].into();
        h.mark(1, Change::Flag(Flag::Reject));
        assert_eq!(h.selected, [h.photo(0)].into());
    }
}
