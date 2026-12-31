//! What is next to the grid when there is a library: search, albums, dates, folders and keywords. It
//! changes nothing by itself and reports what the user wants as an [`Ask`].

use std::{collections::HashSet, path::PathBuf};

use eframe::egui::{self, Align2, Color32, Key, Rect, Response, Sense, TextEdit, Ui, UiBuilder, pos2, vec2};

use crate::{
    catalog::{Branch, Overview, Place, month_name},
    controls::{hint, icon_button, primary},
    folder,
    icons::{self, Icon},
    system,
    theme::{self, ACCENT, BRIGHT, CHOSEN, FAINT, HOVER, LINE, MUTED, PANEL, TEXT},
};

pub const WIDTH: f32 = 236.0;
const ROW: f32 = 26.0;
/// The longest name of an album or keyword.
pub const LONGEST: usize = 80;

#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Show(Place),
    Search(String),
    AddFolder,
    /// Copy photos from one.
    Card,
    /// Only out of the list.
    RemoveFolder(PathBuf),
    /// It isn't where it was.
    Locate(PathBuf),
    NewAlbum(String),
    Rename(String, String),
    Delete(String),
    /// The selected photos.
    AddTo(String),
    TakeOut(String),
}

/// What is shown now.
pub struct State<'a> {
    pub overview: &'a Overview,
    /// `None` if it is a folder that was opened by itself.
    pub place: Option<&'a Place>,
    pub text: &'a str,
    /// Folders are being looked through.
    pub scanning: bool,
    /// How many photos commands apply to.
    pub targets: usize,
}

enum Editing {
    New(String),
    Rename(String, String),
    Delete(String),
}

#[derive(Default)]
pub struct Sidebar {
    editing: Option<Editing>,
    /// The field for it has just appeared.
    is_new: bool,
    /// Those that aren't as they are at first.
    turned: HashSet<Turn>,
    pub focus_search: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Turn {
    Title(&'static str),
    /// True for those of the library, which are open at first.
    Folder(PathBuf, bool),
    Year(i64),
}

enum Row<'a> {
    All,
    Title(&'static str),
    /// What to do about a part that has nothing yet.
    Hint(&'static str),
    Field,
    Album(&'a str, usize),
    Year(i64, usize),
    Month(i64, i64, usize),
    Folder(&'a Branch),
    Keyword(&'a str, usize),
}

/// 50000 as "50,000".
pub fn count(number: usize) -> String {
    let digits = number.to_string();
    let parts: Vec<&str> = digits.as_bytes().rchunks(3).rev().map(|part| std::str::from_utf8(part).unwrap_or("")).collect();
    parts.join(",")
}

impl Sidebar {
    fn is_open(&self, turn: &Turn) -> bool {
        matches!(turn, Turn::Title(_) | Turn::Folder(_, true)) != self.turned.contains(turn)
    }

    fn turn(&mut self, turn: Turn) {
        if !self.turned.remove(&turn) {
            self.turned.insert(turn);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, area: Rect, state: &State) -> Option<Ask> {
        ui.painter().rect_filled(area, 0.0, PANEL);
        ui.painter().vline(area.right() - 0.5, area.y_range(), (1.0, LINE));
        let (top, rest) = area.split_top_bottom_at_y(area.top() + 46.0);
        let mut ask = None;
        let place = UiBuilder::new().max_rect(top.shrink2(vec2(12.0, 11.0)));
        ui.scope_builder(place, |ui| ask = self.search(ui, state));

        let (rest, bottom) = rest.split_top_bottom_at_y(rest.bottom() - 48.0);
        ui.painter().hline(bottom.x_range(), bottom.top(), (1.0, LINE));
        ui.scope_builder(UiBuilder::new().max_rect(bottom.shrink2(vec2(12.0, 9.0))), |ui| {
            let button = ui.centered_and_justified(|ui| ui.button("Copy from a camera card…"));
            if button.inner.clicked() {
                ask = Some(Ask::Card);
            }
        });

        let rows = self.rows(state.overview);
        let inside = Rect::from_min_max(rest.min + vec2(6.0, 0.0), rest.max - vec2(2.0, 0.0));
        ui.scope_builder(UiBuilder::new().max_rect(inside), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let list = egui::ScrollArea::vertical().id_salt("library").auto_shrink(false);
            list.show_rows(ui, ROW, rows.len() + 1, |ui, range| {
                for row in rows.iter().skip(range.start).take(range.len()) {
                    ask = ask.take().or(self.row(ui, row, state));
                }
            });
        });
        ask
    }

    fn search(&mut self, ui: &mut Ui, state: &State) -> Option<Ask> {
        let mut ask = None;
        ui.horizontal(|ui| {
            let mut text = state.text.to_owned();
            let keys = system::keys("Ctrl+F");
            let field = TextEdit::singleline(&mut text).hint_text("Search").char_limit(200);
            let field = ui.add(field.desired_width(ui.available_width()));
            let field = field.on_hover_text(format!("Names, folders, dates, cameras, lenses, albums and keywords ({keys})"));
            if std::mem::take(&mut self.focus_search) {
                field.request_focus();
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                text.clear();
            }
            if text != state.text {
                ask = Some(Ask::Search(text));
            }
        });
        ask
    }

    fn rows<'a>(&self, overview: &'a Overview) -> Vec<Row<'a>> {
        let mut rows = vec![Row::All, Row::Title("Albums")];
        if self.is_open(&Turn::Title("Albums")) {
            if matches!(self.editing, Some(Editing::New(_))) {
                rows.push(Row::Field);
            } else if overview.albums.is_empty() {
                rows.push(Row::Hint("Collect photos from any folder"));
            }
            for (name, count) in &overview.albums {
                match &self.editing {
                    Some(Editing::Rename(old, _) | Editing::Delete(old)) if old == name => rows.push(Row::Field),
                    _ => rows.push(Row::Album(name, *count)),
                }
            }
        }
        rows.push(Row::Title("Dates"));
        if self.is_open(&Turn::Title("Dates")) {
            for (year, count, months) in &overview.years {
                rows.push(Row::Year(*year, *count));
                if self.is_open(&Turn::Year(*year)) {
                    rows.extend(months.iter().map(|(month, count)| Row::Month(*year, *month, *count)));
                }
            }
        }
        rows.push(Row::Title("Folders"));
        if self.is_open(&Turn::Title("Folders")) {
            let mut closed: Option<&Branch> = None;
            for branch in &overview.folders {
                if closed.is_some_and(|closed| branch.path.starts_with(&closed.path)) {
                    continue;
                }
                closed = (!self.is_open(&Turn::Folder(branch.path.clone(), branch.depth == 0))).then_some(branch);
                rows.push(Row::Folder(branch));
            }
        }
        if !overview.keywords.is_empty() {
            rows.push(Row::Title("Keywords"));
            if self.is_open(&Turn::Title("Keywords")) {
                rows.extend(overview.keywords.iter().map(|(name, count)| Row::Keyword(name, *count)));
            }
        }
        rows
    }

    fn row(&mut self, ui: &mut Ui, row: &Row, state: &State) -> Option<Ask> {
        let is_shown = |place: &Place| state.place == Some(place);
        match row {
            Row::All => {
                let text = if state.scanning { "Looking for photos…" } else { "All photos" };
                let line = Line { count: Some(state.overview.total), ..Line::new(text) };
                line.show(ui, is_shown(&Place::All)).clicked().then_some(Ask::Show(Place::All))
            }
            Row::Title(name) => self.title(ui, name),
            Row::Hint(text) => {
                let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                let left = pos2(area.left() + 24.0, area.center().y);
                ui.painter().text(left, Align2::LEFT_CENTER, text, theme::font(12.0), FAINT);
                None
            }
            Row::Field => self.field(ui),
            Row::Album(name, photos) => {
                let place = Place::Album((*name).to_owned());
                let response = Line { count: Some(*photos), ..Line::new(name) }.show(ui, is_shown(&place));
                let mut ask = response.clicked().then(|| Ask::Show(place.clone()));
                let targets = match state.targets {
                    0 | 1 => "this photo".to_owned(),
                    n => format!("{} photos", count(n)),
                };
                response.context_menu(|ui| {
                    ui.set_width(190.0);
                    if state.targets > 0 && ui.button(format!("Add {targets}")).clicked() {
                        ask = Some(Ask::AddTo((*name).to_owned()));
                    }
                    if state.targets > 0 && is_shown(&place) && ui.button(format!("Take out {targets}")).clicked() {
                        ask = Some(Ask::TakeOut((*name).to_owned()));
                    }
                    if ui.button("Rename…").clicked() {
                        self.edit(Editing::Rename((*name).to_owned(), (*name).to_owned()));
                    }
                    if ui.button("Delete album…").clicked() {
                        self.edit(Editing::Delete((*name).to_owned()));
                    }
                });
                ask
            }
            Row::Year(year, photos) => {
                let turn = Turn::Year(*year);
                let place = Place::Time(*year, None);
                let name = year.to_string();
                let line = Line { count: Some(*photos), open: Some(self.is_open(&turn)), ..Line::new(&name) };
                self.branch(ui, line, turn, place, state)
            }
            Row::Month(year, month, photos) => {
                let place = Place::Time(*year, Some(*month));
                let line = Line { count: Some(*photos), depth: 1, ..Line::new(month_name(*month)) };
                line.show(ui, is_shown(&place)).clicked().then_some(Ask::Show(place))
            }
            Row::Folder(branch) => {
                let turn = Turn::Folder(branch.path.clone(), branch.depth == 0);
                let place = Place::Folder(branch.path.clone());
                let name = folder::name(&branch.path);
                if branch.depth == 0 && branch.is_away {
                    return self.away(ui, branch, &name, place, state);
                }
                let open = branch.has_more.then(|| self.is_open(&turn));
                let line = Line { count: Some(branch.count), open, depth: branch.depth, dim: branch.is_away, ..Line::new(&name) };
                let (line, is_open) = (line.show(ui, is_shown(&place)), open.is_some());
                let mut ask = self.clicked(ui, &line, is_open, branch.depth, turn, place);
                if branch.depth == 0 {
                    line.context_menu(|ui| {
                        ui.set_width(190.0);
                        if ui.button("Take out of the library").on_hover_text("The files stay where they are").clicked() {
                            ask = Some(Ask::RemoveFolder(branch.path.clone()));
                        }
                    });
                }
                line.on_hover_text(branch.path.display().to_string());
                ask
            }
            Row::Keyword(name, photos) => {
                let place = Place::Keyword((*name).to_owned());
                let line = Line { count: Some(*photos), ..Line::new(name) };
                line.show(ui, is_shown(&place)).clicked().then_some(Ask::Show(place))
            }
        }
    }

    fn branch(&mut self, ui: &mut Ui, line: Line, turn: Turn, place: Place, state: &State) -> Option<Ask> {
        let depth = line.depth;
        let response = line.show(ui, state.place == Some(&place));
        self.clicked(ui, &response, true, depth, turn, place)
    }

    /// The arrow opens and closes, everything else shows the photos.
    fn clicked(&mut self, ui: &Ui, response: &Response, has_arrow: bool, depth: usize, turn: Turn, place: Place) -> Option<Ask> {
        if !response.clicked() {
            return None;
        }
        let end = response.rect.left() + 22.0 + INDENT * depth as f32;
        if has_arrow && ui.input(|i| i.pointer.interact_pos()).is_some_and(|at| at.x < end) {
            self.turn(turn);
            return None;
        }
        Some(Ask::Show(place))
    }

    /// A folder on a drive that isn't connected. What is known about its photos is still there.
    fn away(&mut self, ui: &mut Ui, branch: &Branch, name: &str, place: Place, state: &State) -> Option<Ask> {
        let line = Line { dim: true, note: Some("not connected"), ..Line::new(name) };
        let response = line.show(ui, state.place == Some(&place));
        let mut ask = response.clicked().then_some(Ask::Show(place));
        response.context_menu(|ui| {
            ui.set_width(190.0);
            if ui.button("It’s somewhere else…").on_hover_text("Choose where the folder is now").clicked() {
                ask = Some(Ask::Locate(branch.path.clone()));
            }
            if ui.button("Take out of the library").clicked() {
                ask = Some(Ask::RemoveFolder(branch.path.clone()));
            }
        });
        let path = branch.path.display();
        response.on_hover_text(format!("{path} isn’t there. Connect the drive, or right-click if it moved"));
        ask
    }

    fn title(&mut self, ui: &mut Ui, name: &'static str) -> Option<Ask> {
        let (area, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
        let turn = Turn::Title(name);
        let icon = if self.is_open(&turn) { Icon::Open } else { Icon::Closed };
        let color = if response.hovered() { BRIGHT } else { MUTED };
        let arrow = Rect::from_center_size(pos2(area.left() + 12.0, area.center().y), vec2(10.0, 10.0));
        icons::paint(ui.painter(), arrow, icon, color);
        let left = pos2(area.left() + 24.0, area.center().y);
        ui.painter().text(left, Align2::LEFT_CENTER, name, theme::strong(12.5), color);
        let new = match name {
            "Albums" => Some("New album"),
            "Folders" => Some("Add a folder to the library"),
            _ => None,
        };
        if let Some(what) = new {
            let button = Rect::from_center_size(pos2(area.right() - 18.0, area.center().y), vec2(26.0, 24.0));
            let plus = ui.scope_builder(UiBuilder::new().max_rect(button), |ui| icon_button(ui, Icon::Plus, false, what));
            if plus.inner.clicked() {
                if name == "Folders" {
                    return Some(Ask::AddFolder);
                }
                self.turned.remove(&turn);
                self.edit(Editing::New(String::new()));
                return None;
            }
        }
        if response.clicked() {
            self.turn(turn);
        }
        None
    }

    fn edit(&mut self, what: Editing) {
        (self.editing, self.is_new) = (Some(what), true);
    }

    /// Where the name of an album is typed, or its end confirmed.
    fn field(&mut self, ui: &mut Ui) -> Option<Ask> {
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        let inside = UiBuilder::new().max_rect(area.shrink2(vec2(10.0, 1.0)).with_min_x(area.left() + 18.0));
        let is_new = std::mem::take(&mut self.is_new);
        let (mut done, mut ask) = (false, None);
        ui.scope_builder(inside, |ui| match &mut self.editing {
            Some(Editing::Delete(name)) => {
                ui.horizontal(|ui| {
                    if ui.add(primary("Delete")).on_hover_text("The photos stay in the library").clicked() {
                        (done, ask) = (true, Some(Ask::Delete(name.clone())));
                    }
                    done |= ui.button("Keep").clicked();
                    ui.add(egui::Label::new(name.as_str()).truncate());
                });
            }
            Some(Editing::New(text) | Editing::Rename(_, text)) => {
                let field = ui.add(TextEdit::singleline(text).hint_text("Name").char_limit(LONGEST).desired_width(f32::INFINITY));
                if is_new {
                    field.request_focus();
                }
                done = field.lost_focus();
            }
            None => {}
        });
        if done {
            let canceled = ui.input(|i| i.key_pressed(Key::Escape));
            ask = ask.or(match self.editing.take() {
                _ if canceled => None,
                Some(Editing::New(text)) => clean(&text).map(Ask::NewAlbum),
                Some(Editing::Rename(old, text)) => clean(&text).filter(|new| *new != old).map(|new| Ask::Rename(old, new)),
                _ => None,
            });
        }
        ask
    }
}

/// A name the way it is kept. `None` if nothing is left.
pub fn clean(name: &str) -> Option<String> {
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(LONGEST).collect();
    (!name.is_empty()).then_some(name)
}

const INDENT: f32 = 14.0;

/// One line of the list.
struct Line<'a> {
    text: &'a str,
    count: Option<usize>,
    /// Instead of the count.
    note: Option<&'a str>,
    open: Option<bool>,
    depth: usize,
    dim: bool,
}

impl<'a> Line<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, count: None, note: None, open: None, depth: 0, dim: false }
    }

    fn show(self, ui: &mut Ui, is_chosen: bool) -> Response {
        let (area, response) = ui.allocate_exact_size(vec2(ui.available_width() - 6.0, ROW), Sense::click());
        let painter = ui.painter();
        let fill = match (is_chosen, response.hovered()) {
            (true, _) => CHOSEN,
            (_, true) => HOVER,
            _ => Color32::TRANSPARENT,
        };
        painter.rect_filled(area, theme::RADIUS, fill);
        let middle = area.center().y;
        let left = area.left() + INDENT * self.depth as f32;
        if let Some(open) = self.open {
            let arrow = Rect::from_center_size(pos2(left + 12.0, middle), vec2(10.0, 10.0));
            icons::paint(painter, arrow, if open { Icon::Open } else { Icon::Closed }, MUTED);
        }
        let note = self.note.map(str::to_owned).or_else(|| self.count.map(count)).unwrap_or_default();
        let color = if is_chosen { TEXT } else { MUTED };
        let right = painter.text(pos2(area.right() - 8.0, middle), Align2::RIGHT_CENTER, note, theme::font(11.5), color);
        let color = match (is_chosen, self.dim) {
            (true, _) => BRIGHT,
            (_, true) => FAINT,
            _ => TEXT,
        };
        let mut text = egui::text::LayoutJob::simple_singleline(self.text.to_owned(), theme::font(13.0), color);
        text.wrap = egui::text::TextWrapping::truncate_at_width((right.left() - left - 32.0).max(20.0));
        let text = painter.layout_job(text);
        painter.galley(pos2(left + 24.0, middle - text.size().y / 2.0), text, color);
        response
    }
}

/// What the dialog for albums and keywords changes.
#[derive(Clone, Debug, PartialEq)]
pub enum Label {
    Album(String, bool),
    Keyword(String, bool),
}

/// What is typed in that dialog.
#[derive(Default)]
pub struct Typed {
    album: String,
    keyword: String,
    was_open: bool,
}

/// How many of the photos have each album and keyword.
pub struct Has<'a> {
    pub photos: usize,
    pub albums: Vec<(&'a str, usize)>,
    pub keywords: Vec<(&'a str, usize)>,
    pub all_keywords: Vec<&'a str>,
}

/// The dialog. Everything counts at once. Returns whether it is still open, too.
pub fn show_labels(ctx: &egui::Context, typed: &mut Typed, has: &Has) -> (bool, Option<Label>) {
    let mut label = None;
    let mut is_open = true;
    let is_new = !std::mem::replace(&mut typed.was_open, true);
    let modal = egui::Modal::new(egui::Id::unique("labels")).backdrop_color(Color32::from_black_alpha(140));
    let shown = modal.frame(egui::Frame::window(&ctx.global_style())).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.horizontal(|ui| {
            ui.heading(match has.photos {
                1 => "Albums and keywords".to_owned(),
                n => format!("Albums and keywords of {} photos", count(n)),
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                is_open = !crate::controls::cross(ui, "Close (Esc)").clicked();
            });
        });
        ui.add_space(10.0);
        crate::controls::section(ui, "Keywords", |_| ());
        if let Some(name) = add(ui, &mut typed.keyword, "Like: rabbit, Halloween", is_new) {
            label = Some(Label::Keyword(name, true));
        }
        // The ones that begin like it, or were used most often.
        let start = typed.keyword.trim().to_lowercase();
        let is_everywhere = |name: &str| has.keywords.iter().any(|(known, count)| *known == name && *count == has.photos);
        let others = has.all_keywords.iter().filter(|name| !is_everywhere(name) && name.to_lowercase().contains(&start));
        let others: Vec<_> = others.take(8).collect();
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for (name, count) in &has.keywords {
                let is_part = *count < has.photos;
                let text = if is_part { format!("{name} ({count})  ×") } else { format!("{name}  ×") };
                let button = egui::Button::new(egui::RichText::new(text).color(ACCENT)).corner_radius(10.0);
                if ui.add(button).on_hover_text("Remove").clicked() {
                    label = Some(Label::Keyword((*name).to_owned(), false));
                }
            }
            for name in others {
                let button = egui::Button::new(egui::RichText::new(format!("{name}  +")).color(MUTED)).corner_radius(10.0);
                if ui.add(button).on_hover_text("Add").clicked() {
                    label = Some(Label::Keyword((*name).to_owned(), true));
                    typed.keyword.clear();
                }
            }
        });
        crate::controls::section(ui, "Albums", |_| ());
        let list = egui::ScrollArea::vertical().max_height(180.0).auto_shrink([false, true]);
        list.show(ui, |ui| {
            for (name, count) in &has.albums {
                let mut on = *count == has.photos;
                let is_part = *count > 0 && !on;
                let response = ui.add(egui::Checkbox::new(&mut on, *name).indeterminate(is_part));
                if response.changed() {
                    label = Some(Label::Album((*name).to_owned(), on));
                }
            }
        });
        ui.add_space(4.0);
        if let Some(name) = add(ui, &mut typed.album, "New album", false) {
            label = Some(Label::Album(name, true));
        }
        ui.add_space(10.0);
        hint(ui, "Both are kept next to each photo, so they move along with it.");
    });
    if shown.should_close() {
        is_open = false;
    }
    if !is_open {
        *typed = Typed::default();
    }
    (is_open, label)
}

/// A field, and a button to add what is in it.
fn add(ui: &mut Ui, text: &mut String, hint: &str, focus: bool) -> Option<String> {
    let mut name = None;
    ui.horizontal(|ui| {
        let field = TextEdit::singleline(text).hint_text(hint).char_limit(LONGEST);
        let field = ui.add(field.desired_width(ui.available_width() - 60.0));
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if ui.add_enabled(clean(text).is_some(), egui::Button::new("Add").min_size(vec2(50.0, 0.0))).clicked() || enter {
            name = clean(text);
            text.clear();
        }
        if focus || enter {
            field.request_focus(); // for the next one
        }
    });
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_names_are_easy_to_read() {
        for (number, text) in [(0, "0"), (999, "999"), (1000, "1,000"), (50_000, "50,000"), (1_234_567, "1,234,567")] {
            assert_eq!(count(number), text);
        }
        assert_eq!(clean("  Best   of\t2026 "), Some("Best of 2026".to_owned()));
        assert_eq!(clean(" \n "), None);
    }
}
