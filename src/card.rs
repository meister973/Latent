//! The dialog for copying photos from a camera's card: which card, which days, and where to.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use eframe::egui::{self, Align, Align2, Color32, Frame, Layout, Modal, PopupCloseBehavior, RichText, TextEdit, Ui, vec2};

use crate::{
    catalog::month_name,
    controls::{cross, folded, hint, label, list, primary, section, segments},
    facts,
    ingest::{Found, Item, Job, Options},
    edits::Name,
    menu::short_name,
    presets,
    shelf::{self, Kind},
    sidebar::{LONGEST, count},
    theme::{self, BRIGHT, MUTED, RED},
};

const DAY: i64 = 24 * 60 * 60;

/// What a folder is chosen for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Purpose {
    From,
    To,
    Backup,
}

/// What the user did in the dialog.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Close,
    /// Look what is on this card.
    Look(PathBuf),
    Pick(Purpose),
    Copy,
}

#[derive(Default)]
pub struct Card {
    pub options: Options,
    /// The ones that are connected.
    pub cards: Vec<PathBuf>,
    pub from: Option<PathBuf>,
    /// `None` while Latent still looks, or doesn't know where.
    pub found: Option<Result<Found, String>>,
    /// Days that stay on the card.
    left_out: BTreeSet<i64>,
    /// Also what the library has already.
    again: bool,
    name: String,
}

impl Card {
    /// For another card, or a later look at this one.
    pub fn look_at(&mut self, from: Option<PathBuf>) {
        (self.from, self.found, self.again) = (from, None, false);
        self.left_out.clear();
        self.name.clear();
    }

    fn items(&self) -> &[Item] {
        self.found.as_ref().and_then(|found| found.as_ref().ok()).map_or(&[], |found| &found.items)
    }

    fn is_wanted(&self, item: &Item) -> bool {
        self.again || !item.is_known
    }

    /// What would be copied now.
    pub fn job(&self) -> Option<Job> {
        let is_chosen = |item: &&Item| self.is_wanted(item) && !self.left_out.contains(&item.taken.div_euclid(DAY));
        let items: Vec<_> = self.items().iter().filter(is_chosen).cloned().collect();
        Some(Job { from: self.from.clone()?, items, options: self.options.clone(), name: self.name.clone() })
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<Ask> {
        let mut ask = None;
        let typing = ctx.memory(|memory| memory.focused().is_some());
        let modal = Modal::new(egui::Id::unique("card")).backdrop_color(Color32::from_black_alpha(140));
        let mut can_copy = false;
        let shown = modal.frame(Frame::window(&ctx.global_style())).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.horizontal(|ui| {
                ui.heading("Copy from a camera card");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if cross(ui, "Close (Esc)").clicked() {
                        ask = Some(Ask::Close);
                    }
                });
            });
            ui.add_space(12.0);
            let room = (ctx.content_rect().height() - 190.0).max(120.0);
            egui::ScrollArea::vertical().id_salt("card").max_height(room).show(ui, |ui| {
                ask = ask.take().or(self.source(ui)).or(self.target(ui));
            });
            ui.add_space(14.0);
            let job = self.job().filter(|job| !job.items.is_empty());
            let problem = job.as_ref().and_then(Job::problem);
            if let Some(problem) = problem {
                ui.add(egui::Label::new(RichText::new(problem).size(12.5).color(RED)).wrap());
                ui.add_space(8.0);
            }
            can_copy = job.is_some() && problem.is_none();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = match job.as_ref().map_or(0, |job| job.items.len()) {
                    0 => "Copy".to_owned(),
                    1 => "Copy 1 file".to_owned(),
                    n => format!("Copy {} files", count(n)),
                };
                if ui.add_enabled(can_copy, primary(&text).min_size(vec2(110.0, 30.0))).clicked() {
                    ask = Some(Ask::Copy);
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 30.0))).clicked() {
                    ask = Some(Ask::Close);
                }
            });
        });
        let enter = !typing && !shown.any_popup_open && ctx.input(|i| i.key_pressed(egui::Key::Enter));
        if enter && can_copy {
            ask = ask.or(Some(Ask::Copy));
        }
        if shown.should_close() { Some(Ask::Close) } else { ask }
    }

    fn source(&mut self, ui: &mut Ui) -> Option<Ask> {
        let mut ask = None;
        ui.horizontal(|ui| {
            label(ui, "From");
            let shown = self.from.as_deref().map_or("Choose a card or folder".to_owned(), short_name);
            list("from").width(250.0).truncate().selected_text(shown).show_ui(ui, |ui| {
                for card in &self.cards {
                    if ui.selectable_label(self.from.as_ref() == Some(card), short_name(card)).clicked() {
                        ask = Some(Ask::Look(card.clone()));
                    }
                }
                if ui.selectable_label(false, "Another folder…").clicked() {
                    ask = Some(Ask::Pick(Purpose::From));
                }
            });
        });
        ui.add_space(6.0);
        match (&self.from, &self.found) {
            (None, _) => hint(ui, "No card found. Put one in and open this again, or choose a folder."),
            (_, None) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    hint(ui, "Looking what is there…");
                });
            }
            (_, Some(Err(why))) => {
                ui.add(egui::Label::new(RichText::new(why).color(RED)).wrap());
            }
            (_, Some(Ok(Found { items, unread, .. }))) if items.is_empty() => {
                hint(ui, "There are no photos or videos.");
                missing(ui, unread);
            }
            (_, Some(Ok(Found { items, others, unread }))) => {
                hint(ui, &contents(items));
                if !others.is_empty() {
                    // Someone who empties the card has to know.
                    hint(ui, &format!("Stays on the card: {}", kinds(others)));
                }
                missing(ui, unread);
                let known = items.iter().filter(|item| item.is_known).count();
                if known > 0 {
                    ui.add_space(6.0);
                    let mut leave_out = !self.again;
                    let text = match known {
                        1 => "Leave out 1 that is in the library already".to_owned(),
                        n => format!("Leave out {} that are in the library already", count(n)),
                    };
                    ui.checkbox(&mut leave_out, text);
                    self.again = !leave_out;
                }
                let unsure = items.iter().filter(|item| item.is_unsure).count();
                if unsure > 0 {
                    let text = match unsure {
                        1 => "1 may be on a drive that isn’t connected. It is copied to be safe.".to_owned(),
                        n => format!("{} may be on a drive that isn’t connected. They are copied to be safe.", count(n)),
                    };
                    ui.add_space(4.0);
                    hint(ui, &text);
                }
                self.days(ui);
            }
        }
        ask
    }

    /// Which ones to copy, if there are photos from several days.
    fn days(&mut self, ui: &mut Ui) {
        let mut days = BTreeMap::<i64, usize>::new();
        for item in self.items().iter().filter(|item| self.is_wanted(item)) {
            *days.entry(item.taken.div_euclid(DAY)).or_default() += 1;
        }
        if days.len() < 2 {
            return;
        }
        section(ui, "Days", |ui| {
            let all = self.left_out.is_empty();
            if ui.button(if all { "None" } else { "All" }).clicked() {
                self.left_out = if all { days.keys().copied().collect() } else { BTreeSet::new() };
            }
        });
        egui::ScrollArea::vertical().id_salt("days").max_height(132.0).auto_shrink([false, true]).show(ui, |ui| {
            // Usually it's the last ones that are wanted.
            for (day, files) in days.iter().rev() {
                let [year, month, date] = facts::date(day * DAY);
                let mut on = !self.left_out.contains(day);
                let line = ui.checkbox(&mut on, format!("{date} {} {year}", month_name(month)));
                let right = egui::pos2(ui.max_rect().right() - 14.0, line.rect.center().y);
                let text = if *files == 1 { "1 file".to_owned() } else { format!("{} files", count(*files)) };
                ui.painter().text(right, Align2::RIGHT_CENTER, text, theme::font(12.0), MUTED);
                if line.changed() && !self.left_out.remove(day) {
                    self.left_out.insert(*day);
                }
            }
        });
    }

    fn target(&mut self, ui: &mut Ui) -> Option<Ask> {
        let mut ask = None;
        section(ui, "Copy to", |_| ());
        if folder_button(ui, self.options.to.as_deref()) {
            ask = Some(Ask::Pick(Purpose::To));
        }
        ui.add_space(8.0);
        let names = ["A folder for each day", "All in one folder"];
        if let Some(i) = segments(ui, &names, Some(usize::from(self.options.together))) {
            self.options.together = i == 1;
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            label(ui, "Name");
            let field = TextEdit::singleline(&mut self.name).hint_text("What it was, like: Halloween").char_limit(LONGEST);
            ui.add(field.desired_width(250.0));
        });
        if let Some(job) = self.job() {
            let folders = job.all_folders();
            if let Some(first) = folders.first() {
                ui.add_space(4.0);
                hint(ui, &match folders.len() {
                    1 => format!("Goes into {}", first.display()),
                    2 => format!("Goes into {} and 1 more folder", first.display()),
                    n => format!("Goes into {} and {} more folders", first.display(), n - 1),
                });
            }
        }
        ui.add_space(8.0);
        self.preset(ui);
        ui.add_space(10.0);
        let mut twice = self.options.backup.is_some();
        if ui.checkbox(&mut twice, "Make a second copy on another drive").changed() {
            if twice {
                ask = Some(Ask::Pick(Purpose::Backup));
            } else {
                self.options.backup = None;
            }
        }
        if self.options.backup.is_some() {
            ui.add_space(4.0);
            if folder_button(ui, self.options.backup.as_deref()) {
                ask = Some(Ask::Pick(Purpose::Backup));
            }
        }
        ui.add_space(10.0);
        hint(ui, "Every copy is compared with the card. The card itself is never changed.");
        ask
    }
}

impl Card {
    /// The look that every photo starts with.
    fn preset(&mut self, ui: &mut Ui) {
        let items = shelf::items_if_ready();
        let find = |preset: &Path| items.iter().flat_map(|items| items.iter()).find(|item| Path::new(item.key.get()) == preset);
        // One that was deleted since the last time.
        self.options.preset.take_if(|preset| items.is_some() && find(preset).is_none());
        let name = self.options.preset.as_ref().map(|preset| find(preset).map_or("…".to_owned(), |item| item.name.clone()));
        let chosen = self.options.preset.as_ref().map(|preset| Name::new(&preset.to_string_lossy()));
        let mut wanted = chosen;
        ui.horizontal(|ui| {
            label(ui, "Preset");
            let shown = name.unwrap_or("None".to_owned());
            let list = list("preset").width(250.0).height(320.0).truncate().selected_text(shown);
            list.close_behavior(PopupCloseBehavior::CloseOnClickOutside).show_ui(ui, |ui| {
                let mut entry = |ui: &mut Ui, name: &str, key: Option<Name>| {
                    if ui.selectable_label(chosen == key, name).clicked() {
                        wanted = key;
                        ui.close();
                    }
                };
                entry(ui, "None", None);
                let Some(items) = &items else { return hint(ui, "Looking for presets…") };
                // The user's own ones first, the others behind the names of their groups.
                let mut groups = BTreeMap::<(bool, &str), Vec<&shelf::Item>>::new();
                for item in items.iter().filter(|item| item.kind == Kind::Preset && item.suits(Name::EMPTY)) {
                    groups.entry((!presets::is_own(item.key), &item.group)).or_default().push(item);
                }
                for ((is_other, group), items) in groups {
                    let entries = |ui: &mut Ui| items.iter().for_each(|item| entry(ui, &item.name, Some(item.key)));
                    if is_other { folded(ui, group, entries) } else { ui.scope(entries); }
                }
            });
        });
        if wanted != chosen {
            self.options.preset = wanted.map(|key| key.get().into());
        }
        if self.options.preset.is_some() {
            ui.add_space(4.0);
            hint(ui, "Every photo starts with it. Those with edits on the card keep them.");
        }
    }
}

/// Shows a folder. Returns whether another one is wanted.
fn folder_button(ui: &mut Ui, folder: Option<&Path>) -> bool {
    let text = folder.map_or("Choose a folder…".to_owned(), |folder| folder.display().to_string());
    let text = RichText::new(text).color(if folder.is_some() { BRIGHT } else { MUTED });
    let button = egui::Button::new(text).truncate().min_size(vec2(ui.available_width(), 28.0));
    ui.add(button).on_hover_text("Choose another folder").clicked()
}

fn contents(items: &[Item]) -> String {
    let photos = items.iter().filter(|item| item.is_photo).count();
    let others = items.len() - photos;
    let mut parts = Vec::new();
    if photos > 0 {
        parts.push(format!("{} {}", count(photos), if photos == 1 { "photo" } else { "photos" }));
    }
    if others > 0 {
        parts.push(format!("{} {}", count(others), if others == 1 { "video or other file" } else { "videos and other files" }));
    }
    format!("{}, {}", parts.join(" and "), size(items.iter().map(|item| item.size).sum()))
}

/// What couldn't be read. Someone who empties the card has to know that, too.
fn missing(ui: &mut egui::Ui, unread: &[PathBuf]) {
    let Some(first) = unread.first() else { return };
    let others = if unread.len() > 1 { format!(" and {} more", unread.len() - 1) } else { String::new() };
    let text = format!("Can’t be read, and won’t be copied: {}{others}", first.display());
    let all = unread.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join("\n");
    ui.add(egui::Label::new(RichText::new(text).color(RED)).wrap()).on_hover_text(all);
}

/// Like "12 XML, 3 THM", with the most frequent ones first.
fn kinds(others: &BTreeMap<String, usize>) -> String {
    const SHOWN: usize = 6;
    let mut all: Vec<_> = others.iter().collect();
    all.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
    let name = |end: &str| if end.is_empty() { "without an ending".to_owned() } else { end.to_owned() };
    let mut text = all.iter().take(SHOWN).map(|(end, files)| format!("{} {}", count(**files), name(end))).collect::<Vec<_>>().join(", ");
    let rest: usize = all.iter().skip(SHOWN).map(|(_, count)| **count).sum();
    if rest > 0 {
        text += &format!(" and {} more", count(rest));
    }
    text
}

fn size(bytes: u64) -> String {
    match bytes as f64 / 1e6 {
        mb @ 1000.0.. => format!("{:.1} GB", mb / 1000.0),
        mb => format!("{} MB", mb.ceil()),
    }
}

/// The folder that is worth showing after a copy.
pub fn result_of(job: &Job) -> Option<PathBuf> {
    let to = job.options.to.as_ref()?;
    match &job.all_folders()[..] {
        [one] => Some(to.join(one)),
        _ => Some(to.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder;

    fn item(name: &str, day: i64, is_known: bool) -> Item {
        let is_photo = folder::is_photo(Path::new(name));
        Item { path: Path::new("card").join(name), size: 25_000_000, taken: day * DAY + 5, is_photo, is_known, is_unsure: false }
    }

    #[test]
    fn known_photos_and_days_can_be_left_out() {
        let items = vec![item("1.arw", 10, true), item("2.arw", 10, false), item("3.arw", 11, false), item("4.mp4", 11, false)];
        assert_eq!(contents(&items), "3 photos and 1 video or other file, 100 MB");
        let mut card = Card { from: Some("card".into()), found: Some(Ok(Found { items, ..Default::default() })), ..Default::default() };
        let names = |card: &Card| card.job().unwrap().items.iter().map(|item| folder::name(&item.path)).collect::<Vec<_>>();
        assert_eq!(names(&card), ["2.arw", "3.arw", "4.mp4"]);
        card.left_out.insert(11);
        assert_eq!(names(&card), ["2.arw"]);
        card.again = true;
        assert_eq!(names(&card), ["1.arw", "2.arw"]);
        card.look_at(Some("other".into()));
        assert!(names(&card).is_empty() && !card.again);
        let others = [("THM", 3), ("XML", 1200), ("", 1)].map(|(end, count)| (end.to_owned(), count));
        assert_eq!(kinds(&others.into()), "1,200 XML, 3 THM, 1 without an ending");
        assert_eq!([size(400_000), size(31_460_000_000)], ["1 MB", "31.5 GB"]);
    }

    #[test]
    fn copies_never_go_onto_the_card_or_to_one_place_twice() {
        let mut card = Card { from: Some("card".into()), found: Some(Ok(Found { items: vec![item("1.arw", 1, false)], ..Default::default() })), ..Default::default() };
        let mut problem = |to: Option<&str>, backup: Option<&str>| {
            card.options = Options { to: to.map(Into::into), backup: backup.map(Into::into), together: false, preset: None };
            card.job().unwrap().problem().is_some()
        };
        assert!(problem(None, None) && problem(Some("card/new"), None) && problem(Some("a"), Some("card")));
        assert!(problem(Some("a"), Some("a")));
        assert!(!problem(Some("a"), None) && !problem(Some("a"), Some("b")));
    }
}
