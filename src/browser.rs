//! The list of films, profiles, presets and LUTs. Takes the place of the side panel while it is open.
//! Each entry has a small picture of the open photo, and pointing at one shows it in full size.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, pos2, vec2};

use crate::{
    auto::Proxy,
    controls::{ring, segments, slider_to},
    crop::Projection,
    edits::{Edits, Name, Style},
    film,
    presets,
    shelf::{self, Item, Kind},
    swatches::{Apply, Sample, Swatches},
    system,
    theme::{self, ACCENT, BRIGHT, LINE, MUTED, SUNKEN, TEXT},
};

const ROW: f32 = 54.0;
const GROUP_ROW: f32 = 34.0;
const SWATCH: f32 = 46.0;

pub struct Browser {
    is_open: bool,
    kind: Kind,
    search: String,
    /// The group that is open, if any.
    group: Option<String>,
    /// The photo it was opened for, and its settings at that time.
    opened: Option<(PathBuf, Edits)>,
    /// What the pointer is on, the settings it started from, and what it makes of them.
    preview: Option<(Name, Edits, Edits)>,
    preset: Option<Preset>,
    swatches: Swatches,
}

/// The preset that was chosen last. Another one takes its place instead of adding to it.
struct Preset {
    key: Name,
    before: Edits,
    full: Edits,
    /// In percent.
    amount: f32,
    others: Others,
}

/// How other photos that got the same preset were before that, and what it made of them.
type Others = Arc<Mutex<HashMap<PathBuf, (Edits, Edits)>>>;

/// For the other photos that are changed together with the open one.
pub struct Chosen {
    key: Name,
    amount: f32,
    others: Others,
}

impl Chosen {
    /// Takes the place of the preset before it, unless something else was done to this photo since then.
    pub fn apply_to(&self, path: &Path, edits: &mut Edits) {
        let known = self.others.lock().unwrap().remove(path);
        let before = known.filter(|(_, after)| after == edits).map_or_else(|| edits.clone(), |(before, _)| before);
        let full = with_preset(self.key, &before);
        *edits = Preset { key: self.key, before: before.clone(), full, amount: self.amount, others: Others::default() }.result();
        self.others.lock().unwrap().insert(path.to_owned(), (before, edits.clone()));
    }
}

impl Preset {
    fn result(&self) -> Edits {
        let share = self.amount / 100.0;
        let mut result = self.before.toward(&self.full, share);
        if share > 0.0 {
            // There is no half of these. Only Latent's own presets change them.
            result.lens = self.full.lens;
            result.masks = self.full.masks.clone();
        }
        result
    }
}

/// The open photo.
pub struct Photo<'a> {
    pub path: &'a Path,
    pub camera: Name,
    pub proxy: &'a Proxy,
    /// From units of the cropped photo to units of the stored one.
    pub to_stored: Projection,
    pub size: [u32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Import,
    /// This preset was chosen.
    Applied(Name),
    /// The settings of the photo as a new preset.
    Save,
    /// Do something with one of the user's own.
    Change(Name, presets::Task),
}

impl Browser {
    pub fn new() -> Self {
        Self {
            is_open: false,
            kind: Kind::Preset,
            search: String::new(),
            group: None,
            opened: None,
            preview: None,
            preset: None,
            swatches: Swatches::new(),
        }
    }

    /// Without a `kind` it shows the same as last time.
    pub fn open(&mut self, ctx: &egui::Context, kind: Option<Kind>) {
        self.is_open = true;
        if let Some(kind) = kind.filter(|kind| *kind != self.kind) {
            (self.kind, self.group) = (kind, None);
        }
        let ctx = ctx.clone();
        // Finding them takes a moment the first time.
        std::thread::spawn(move || {
            shelf::items();
            ctx.request_repaint();
        });
    }

    /// Remembers the chosen preset, so that its amount can still be changed later.
    pub fn close(&mut self) {
        (self.is_open, self.opened, self.preview) = (false, None, None);
        self.swatches.clear();
    }

    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// The preset that made these settings of the open photo.
    pub fn chosen(&self, edits: &Edits) -> Option<Chosen> {
        let preset = self.preset.as_ref().filter(|preset| self.kind == Kind::Preset && preset.result() == *edits)?;
        Some(Chosen { key: preset.key, amount: preset.amount, others: preset.others.clone() })
    }

    #[cfg(test)]
    pub fn with_amount(&mut self, amount: f32) -> Edits {
        let preset = self.preset.as_mut().unwrap();
        preset.amount = amount;
        preset.result()
    }

    /// The settings to show instead of the real ones.
    pub fn preview(&self) -> Option<Edits> {
        self.preview.as_ref().map(|(_, _, shown)| shown.clone())
    }

    pub fn panel(&mut self, ui: &mut egui::Ui, edits: &mut Edits, photo: &Photo) -> Option<Event> {
        if self.opened.as_ref().is_none_or(|(path, _)| path != photo.path) {
            self.opened = Some((photo.path.to_owned(), edits.clone()));
            self.swatches.clear();
        }
        // Undo or a change to a slider makes the result something of its own.
        self.preset.take_if(|preset| preset.result() != *edits);

        let mut event = None;
        ui.add_space(8.0);
        const KINDS: [Kind; 4] = [Kind::Film, Kind::Preset, Kind::Profile, Kind::Lut];
        let chosen = KINDS.iter().position(|kind| *kind == self.kind);
        if let Some(i) = segments(ui, &["Film", "Presets", "Profiles", "LUTs"], chosen)
            && KINDS[i] != self.kind
        {
            (self.kind, self.group) = (KINDS[i], None);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let search = egui::TextEdit::singleline(&mut self.search).hint_text("Search");
            ui.add(search.desired_width(ui.available_width() - 56.0));
            let hint = "Add .xmp, .dcp, .cube, .3dl or .latent-preset files";
            if ui.add(egui::Button::new("Add…").min_size(vec2(50.0, 0.0))).on_hover_text(hint).clicked() {
                event = Some(Event::Import);
            }
        });
        ui.add_space(2.0);

        let style = &mut edits.style;
        let mut nothing = 100.0;
        // Always there, or the list would move away from the pointer after the first click.
        let amount = match (self.kind, &mut self.preset) {
            (Kind::Profile, _) if shelf::is_file(style.profile) => Some(&mut style.amount),
            (Kind::Film, _) if film::stock(style.profile.get()).is_some() => Some(&mut style.amount),
            (Kind::Lut, _) if !style.lut.is_empty() => Some(&mut style.lut_amount),
            (Kind::Preset, Some(preset)) => Some(&mut preset.amount),
            _ => None,
        };
        ui.add_enabled_ui(amount.is_some(), |ui| {
            slider_to(ui, "Amount", amount.unwrap_or(&mut nothing), 0.0..=200.0, 0, 100.0);
        });
        if self.kind == Kind::Film {
            crate::panel::film_sliders(ui, style);
        }
        if let (Kind::Preset, Some(preset)) = (self.kind, &self.preset) {
            *edits = preset.result();
        }
        if self.kind == Kind::Preset {
            ui.add_space(2.0);
            let (button, size) = (egui::Button::new("Save as preset…"), vec2(ui.available_width(), 28.0));
            let hint = system::keys("Keep the settings of this photo, to use them on others (Ctrl+Shift+N)");
            if ui.add_sized(size, button).on_hover_text(hint).clicked() {
                event = Some(Event::Save);
            }
            ui.add_space(4.0);
        }

        // What the entries of the list start from.
        let mut from = edits.clone();
        let apply: Apply = match self.kind {
            Kind::Profile | Kind::Film => {
                let Style { lut, lut_amount, film, .. } = edits.style;
                from.style = Style { lut, lut_amount, film, ..Default::default() };
                with_profile
            }
            Kind::Lut => {
                let Style { profile, amount, film, .. } = edits.style;
                from.style = Style { profile, amount, film, ..Default::default() };
                with_lut
            }
            Kind::Preset => {
                from = self.preset.as_ref().map_or(from, |preset| preset.before.clone());
                with_preset
            }
        };
        let sample = || Sample::new(photo.proxy, &photo.to_stored, photo.size);
        // Grain can't be seen in small pictures, and moving its slider mustn't make them again.
        let style = Style { film: from.style.film.colors(), ..from.style };
        self.swatches.show(Edits { style, ..from.clone() }, apply, sample);

        let mut list = List {
            swatches: &mut self.swatches,
            hovered: None,
            clicked: None,
            change: None,
            current: match self.kind {
                Kind::Profile | Kind::Film => Some(edits.style.profile),
                Kind::Lut => Some(edits.style.lut),
                Kind::Preset => self.preset.as_ref().map(|preset| preset.key),
            },
        };
        let words = self.search.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        let place = (self.kind, self.group.clone(), !words.is_empty());
        if let Some(group) = &self.group
            && words.is_empty()
            && back(ui, group)
        {
            self.group = None;
        }
        egui::ScrollArea::vertical()
            .id_salt(place)
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                show_list(ui, self.kind, &mut self.group, &words, &mut list, photo.camera);
            });
        let (clicked, hovered) = (list.clicked, list.hovered);
        event = list.change.map(|(key, task)| Event::Change(key, task)).or(event);
        self.swatches.update(ui.ctx());

        if let Some(key) = clicked {
            if self.kind == Kind::Preset {
                let full = apply(key, &from);
                let others = self.preset.take().map(|preset| preset.others).unwrap_or_default();
                self.preset = Some(Preset { key, before: from, full: full.clone(), amount: 100.0, others });
                *edits = full;
                event = Some(Event::Applied(key));
            } else if list_current(self.kind, edits) != key {
                *edits = apply(key, &from);
            }
            self.preview = None;
        } else if let Some(key) = hovered.filter(|key| self.current(edits) != Some(*key)) {
            // Reads files, so not again for every frame.
            let known = self.preview.as_ref().is_some_and(|(k, start, _)| *k == key && *start == from);
            if !known {
                self.preview = Some((key, from.clone(), apply(key, &from)));
            }
        } else {
            self.preview = None;
        }

        event
    }

    /// The user's own presets have changed. Shows `group`.
    pub fn own_changed(&mut self, group: &str) {
        self.swatches.clear();
        self.preview = None;
        self.preset.take_if(|preset| presets::is_own(preset.key));
        if self.kind == Kind::Preset {
            // Without an empty one after the last was deleted or got another group.
            let has = |items: std::sync::Arc<[Item]>| items.iter().any(|item| item.group == group);
            self.group = shelf::items_if_ready().is_some_and(has).then(|| group.to_owned());
        }
    }

    /// How the photo was before the list was opened, if it is different now.
    pub fn before(&self, edits: &Edits) -> Option<Edits> {
        self.opened.as_ref().map(|(_, before)| before.clone()).filter(|before| before != edits)
    }

    fn current(&self, edits: &Edits) -> Option<Name> {
        match self.kind {
            Kind::Preset => self.preset.as_ref().map(|preset| preset.key),
            kind => Some(list_current(kind, edits)),
        }
    }
}

fn list_current(kind: Kind, edits: &Edits) -> Name {
    match kind {
        Kind::Lut => edits.style.lut,
        _ => edits.style.profile,
    }
}

fn with_profile(key: Name, edits: &Edits) -> Edits {
    let mut edits = edits.clone();
    (edits.style.profile, edits.style.amount) = (key, Style::default().amount);
    if !film::is_film(key.get()) {
        edits.style.film = Default::default();
    }
    edits
}

fn with_lut(key: Name, edits: &Edits) -> Edits {
    let mut edits = edits.clone();
    (edits.style.lut, edits.style.lut_amount) = (key, Style::default().lut_amount);
    edits
}

pub fn with_preset(key: Name, edits: &Edits) -> Edits {
    // A preset that can't be read leaves everything as it was.
    presets::applied(Path::new(key.get()), edits).unwrap_or_else(|_| edits.clone())
}

/// Either the groups, or what is in the one that is open, or everything with all of `words`.
fn show_list(
    ui: &mut egui::Ui,
    kind: Kind,
    open: &mut Option<String>,
    words: &[String],
    list: &mut List,
    camera: Name,
) {
    let found = |group: &str, name: &str| {
        let text = format!("{group} {name}").to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    let start = open.is_none() && words.is_empty();
    if kind == Kind::Film {
        if start {
            list.entry(ui, "No film", Name::EMPTY);
        }
        let films: Vec<_> = film::stocks().iter().filter(|film| found(&film.group, &film.name)).collect();
        for group in films.chunk_by(|a, b| a.group == b.group) {
            ui.add_space(8.0);
            ui.label(RichText::new(&group[0].group).weak());
            ui.add_space(2.0);
            for film in group {
                list.entry(ui, &film.name, Name::new(&film.key()));
            }
        }
        return;
    }
    match kind {
        Kind::Profile if start => list.entry(ui, "Latent", Name::EMPTY),
        Kind::Lut if start => list.entry(ui, "None", Name::EMPTY),
        _ => {}
    }
    if kind == Kind::Profile && open.is_none() {
        let own = shelf::camera_profiles(camera);
        let own: Vec<Name> = own.iter().map(|(name, _)| *name).collect();
        for name in own.into_iter().filter(|name| found("camera", name.get())) {
            list.entry(ui, name.get(), name);
        }
    }
    let Some(items) = shelf::items_if_ready() else {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Looking for what is on this computer…");
        });
        return;
    };
    let shown = |item: &&Item| item.kind == kind && item.suits(camera);
    if start {
        let items: Vec<&Item> = items.iter().filter(shown).collect();
        if items.is_empty() && kind != Kind::Profile {
            ui.add_space(8.0);
            ui.label("Nothing found. Import a file, or install some for Lightroom.");
        }
        for group in items.chunk_by(|a, b| a.group == b.group) {
            let has_current = group.iter().any(|item| list.current == Some(item.key));
            if group_row(ui, &group[0].group, group.len(), has_current) {
                *open = Some(group[0].group.clone());
            }
        }
        return;
    }
    let wanted = |item: &&Item| match open {
        Some(open) if words.is_empty() => item.group == *open,
        _ => found(&item.group, &item.name),
    };
    let items: Vec<&Item> = items.iter().filter(shown).filter(wanted).collect();
    for group in items.chunk_by(|a, b| a.group == b.group) {
        if !words.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(&group[0].group).weak());
            ui.add_space(2.0);
        }
        for item in group {
            list.entry(ui, &item.name, item.key);
        }
    }
}

/// The name of the open group. True if it was clicked, to go back.
fn back(ui: &mut egui::Ui, group: &str) -> bool {
    let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    let color = if row.hovered() { BRIGHT } else { TEXT };
    let painter = ui.painter().with_clip_rect(rect);
    chevron(&painter, pos2(rect.left() + 6.0, rect.center().y), -1.0, color);
    let at = pos2(rect.left() + 20.0, rect.center().y);
    painter.text(at, Align2::LEFT_CENTER, group, theme::strong(13.5), color);
    row.clicked()
}

fn chevron(painter: &egui::Painter, at: egui::Pos2, direction: f32, color: Color32) {
    let x = 2.5 * direction;
    let points = vec![at + vec2(-x, -5.0), at + vec2(x, 0.0), at + vec2(-x, 5.0)];
    painter.add(egui::Shape::line(points, Stroke::new(1.5, color)));
}

fn group_row(ui: &mut egui::Ui, name: &str, count: usize, has_current: bool) -> bool {
    let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), GROUP_ROW), Sense::click());
    if ui.is_rect_visible(rect) {
        if row.hovered() {
            ui.painter().rect_filled(rect, theme::RADIUS, LINE);
        }
        let color = if has_current { ACCENT } else { TEXT };
        let font = theme::font(13.0);
        let right = pos2(rect.right() - 8.0, rect.center().y);
        chevron(ui.painter(), right, 1.0, MUTED);
        let count = ui.painter().text(
            right - vec2(12.0, 0.0),
            Align2::RIGHT_CENTER,
            count,
            font.clone(),
            MUTED,
        );
        let left = pos2(rect.left() + 6.0, rect.center().y);
        let painter = ui.painter().with_clip_rect(rect.with_max_x(count.left() - 6.0));
        painter.text(left, Align2::LEFT_CENTER, name, font, color);
    }
    row.clicked()
}

struct List<'a> {
    swatches: &'a mut Swatches,
    current: Option<Name>,
    hovered: Option<Name>,
    clicked: Option<Name>,
    change: Option<(Name, presets::Task)>,
}

impl List<'_> {
    fn entry(&mut self, ui: &mut egui::Ui, text: &str, key: Name) {
        let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let chosen = self.current == Some(key);
        if row.hovered() {
            self.hovered = Some(key);
            ui.painter().rect_filled(rect, theme::RADIUS, LINE);
        }
        if row.clicked() {
            self.clicked = Some(key);
        }
        if presets::is_own(key) {
            row.context_menu(|ui| {
                ui.set_width(210.0);
                for (text, task) in [
                    ("Update with these settings…", presets::Task::Save),
                    ("Rename…", presets::Task::Rename),
                    ("Delete…", presets::Task::Delete),
                ] {
                    if ui.button(text).clicked() {
                        self.change = Some((key, task));
                    }
                }
            });
        }
        let middle = pos2(rect.left() + 4.0 + SWATCH / 2.0, rect.center().y);
        let picture = Rect::from_center_size(middle, vec2(SWATCH, SWATCH));
        ui.painter().rect_filled(picture, 4.0, SUNKEN);
        if let Some(texture) = self.swatches.get(key) {
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            let shape = egui::epaint::RectShape::filled(picture, 4.0, Color32::WHITE);
            ui.painter().add(shape.with_texture(texture, whole));
        }
        let color = if chosen || row.hovered() { BRIGHT } else { TEXT };
        if chosen {
            ring(ui, picture, 4);
        }
        let left = picture.right() + 12.0;
        let font = theme::font(13.0);
        let text = ui.painter().layout(text.to_owned(), font, color, rect.right() - left);
        ui.painter().galley(pos2(left, rect.center().y - text.size().y / 2.0), text, color);
    }
}

impl Default for Browser {
    fn default() -> Self {
        Self::new()
    }
}

/// What the profile and LUT of a photo are called, and what is wrong with them.
pub fn describe(style: &Style, camera: Name) -> (String, Option<String>) {
    let mut problem = None;
    let mut name = String::from("Latent");
    if !style.profile.is_empty() {
        name = shelf::title(style.profile);
        if film::is_film(style.profile.get()) {
            let is_known = film::stock(style.profile.get()).is_some();
            problem = (!is_known).then(|| "This version of Latent doesn't have this film".to_owned());
        } else if shelf::is_file(style.profile) {
            problem = shelf::look(style.profile).err();
        } else if shelf::camera_profile(camera, style.profile.get()).is_none() {
            problem = Some(format!("There is no profile \"{name}\" for this camera"));
        }
    }
    if !style.lut.is_empty() {
        name += &format!(" + {}", shelf::title(style.lut));
        problem = problem.or(shelf::lut(style.lut).err());
    }
    (name, problem)
}
