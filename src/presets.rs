//! Presets that were made in Latent: their files, and the dialog to save, change and delete them.
//!
//! Each one is a small JSON file in [`shelf::own_folder`], so it can be given to somebody else.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Align, Color32, Frame, Label, Layout, Modal, TextEdit, Ui, vec2};
use serde::{Deserialize, Serialize};

use crate::{
    controls::{cross, hint, primary},
    edits::{Edits, Name},
    library::replace_file,
    parts::{self, Part, Parts},
    shelf,
    sidebar::clean,
    theme::{self, MUTED},
};

pub const EXTENSION: &str = "latent-preset";
pub const GROUP: &str = "My presets";
/// Raise this when older versions of Latent would misread the file.
const VERSION: u32 = 3;
/// The first one in which masks have names and can be made of other masks. Presets without that have an older
/// number, so that older versions can use them.
const GROUP_VERSION: u32 = 3;
/// The first one in which highlights and shadows look at the surroundings, and what raws start with depends on
/// their noise.
const REGIONS_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    version: u32,
    pub name: String,
    #[serde(default)]
    pub group: String,
    /// What it is about. Everything else in `edits` means nothing.
    pub parts: Parts,
    #[serde(default)]
    edits: Edits,
}

impl Preset {
    pub fn new(name: &str, group: &str, parts: Parts, edits: &Edits) -> Self {
        let mut only = Edits::default();
        parts.put(edits, &mut only);
        let version = if only.masks.have_groups_or_names() { GROUP_VERSION } else { REGIONS_VERSION };
        Self { version, name: name.into(), group: group.into(), parts, edits: only }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut preset: Self = serde_json::from_slice(bytes).context("This preset is damaged")?;
        ensure!(preset.version <= VERSION, "This preset was made by a newer version of Latent");
        preset.name = clean(&preset.name).context("This preset has no name")?;
        preset.group = clean(&preset.group).unwrap_or_else(|| GROUP.into());
        preset.edits = preset.edits.sanitized();
        if preset.version < REGIONS_VERSION {
            // It has to look as it did when it was made.
            preset.edits.plain_regions = preset.parts.has(Part::Light);
            preset.edits.fixed_basics = preset.parts.has(Part::Noise);
        }
        Ok(preset)
    }

    pub fn read(path: &Path) -> Result<Self> {
        Self::parse(&crate::profile::read(path)?)
    }

    fn write(&self, path: &Path) -> Result<()> {
        replace_file(path, &serde_json::to_vec_pretty(self)?)
    }

    /// Changes only what it is about. Masks come on top of those that the photo has.
    pub fn apply(&self, edits: &mut Edits) {
        let own = edits.masks.clone();
        self.parts.put(&self.edits, edits);
        if self.parts.has(Part::Masks) && !own.is_empty() {
            let new = std::mem::replace(&mut edits.masks, own);
            let all = edits.masks.edit();
            for mask in new.iter().filter(|mask| !mask.parts.is_empty()) {
                if !all.contains(mask) {
                    all.push(mask.clone());
                }
            }
            *edits = std::mem::take(edits).sanitized();
        }
    }
}

/// These settings with a preset on top, one of the user's own or from Lightroom.
pub fn applied(preset: &Path, edits: &Edits) -> Result<Edits> {
    let mut edits = edits.clone();
    if is_preset(preset) {
        Preset::read(preset)?.apply(&mut edits);
    } else {
        let bytes = crate::profile::read(preset)?;
        crate::settings::apply_preset(&String::from_utf8_lossy(&bytes), &mut edits).context("This preset is damaged")?;
    }
    Ok(edits)
}

pub fn is_own(key: Name) -> bool {
    is_preset(Path::new(key.get()))
}

pub fn is_preset(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(EXTENSION))
}

/// All of them that can be read, with their files.
pub fn all(folder: &Path) -> Vec<(PathBuf, Preset)> {
    let mut paths = shelf::files(folder, 0);
    paths.retain(|path| is_preset(path));
    paths.sort();
    paths.into_iter().filter_map(|path| Preset::read(&path).ok().map(|preset| (path, preset))).collect()
}

fn find(folder: &Path, name: &str, group: &str) -> Option<PathBuf> {
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    all(folder).into_iter().find(|(_, one)| same(&one.name, name) && same(&one.group, group)).map(|(path, _)| path)
}

/// Takes the place of one with the same name in the same group.
pub fn save(folder: &Path, preset: &Preset) -> Result<PathBuf> {
    std::fs::create_dir_all(folder).with_context(|| format!("Can't create {}", folder.display()))?;
    let path = find(folder, &preset.name, &preset.group).unwrap_or_else(|| free_name(folder, &preset.name));
    preset.write(&path)?;
    Ok(path)
}

/// Its file keeps its name, so whatever refers to it still finds it.
fn rename(path: &Path, name: &str, group: &str) -> Result<()> {
    Preset { name: name.into(), group: group.into(), ..Preset::read(path)? }.write(path)
}

fn free_name(folder: &Path, name: &str) -> PathBuf {
    let allowed = |c: char| if c.is_alphanumeric() || " -_()".contains(c) { c } else { '_' };
    let mut base: String = name.chars().map(allowed).take(60).collect::<String>().trim().to_owned();
    if base.len() <= 4 {
        base += "_"; // Windows has devices like NUL and COM1
    }
    let path = |more: &str| folder.join(format!("{base}{more}.{EXTENSION}"));
    let more = (2..).map(|i| format!(" ({i})"));
    std::iter::once(String::new()).chain(more).map(|more| path(&more)).find(|path| !path.exists()).unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Task {
    Save,
    Rename,
    Delete,
}

/// What the dialog is about.
#[derive(Clone, Debug)]
pub struct Dialog {
    task: Task,
    /// The one to change.
    of: Option<PathBuf>,
    old: [String; 2],
    pub name: String,
    group: String,
    parts: Parts,
    /// The settings to save.
    edits: Edits,
    /// The names and groups that are there already.
    known: Vec<[String; 2]>,
    is_new: bool,
}

impl Dialog {
    /// For a new preset with the settings of a photo.
    pub fn save(folder: &Path, edits: &Edits, group: &str) -> Self {
        Self {
            task: Task::Save,
            of: None,
            old: Default::default(),
            name: String::new(),
            group: group.to_owned(),
            parts: Parts::changed(edits),
            edits: edits.clone(),
            known: all(folder).into_iter().map(|(_, one)| [one.name, one.group]).collect(),
            is_new: true,
        }
    }

    /// `edits`: of the open photo.
    pub fn change(folder: &Path, key: Name, task: Task, edits: &Edits) -> Result<Self> {
        let path = PathBuf::from(key.get());
        let new = Self::save(folder, edits, GROUP);
        let preset = match Preset::read(&path) {
            // Also a damaged one can go.
            Err(_) if task == Task::Delete => Preset::new(&shelf::title(key), GROUP, Parts::NONE, edits),
            preset => preset?,
        };
        let old = [preset.name.clone(), preset.group.clone()];
        Ok(Self { task, of: Some(path), old, name: preset.name, group: preset.group, parts: preset.parts, ..new })
    }

    fn names(&self) -> Option<[String; 2]> {
        Some([clean(&self.name)?, clean(&self.group).unwrap_or_else(|| GROUP.into())])
    }

    /// Whether there is another one with this name.
    fn is_taken(&self, names: &[String; 2]) -> bool {
        let lower = |names: &[String; 2]| names.each_ref().map(|name| name.to_lowercase());
        let is_itself = self.task == Task::Rename && lower(names) == lower(&self.old);
        !is_itself && self.known.iter().any(|known| lower(known) == lower(names))
    }

    fn can_finish(&self) -> bool {
        match (self.task, self.names()) {
            (Task::Delete, _) => true,
            (_, None) => false,
            (Task::Save, _) => self.parts != Parts::NONE,
            (Task::Rename, Some(names)) => !self.is_taken(&names),
        }
    }

    /// Does what was asked for, and returns what to tell the user and the group to look into.
    pub fn finish(&self, folder: &Path) -> Result<(String, String)> {
        let [name, group] = self.names().unwrap_or_else(|| self.old.clone());
        let said = match (self.task, &self.of) {
            (Task::Rename, Some(path)) => {
                rename(path, &name, &group)?;
                format!("Renamed to {name}")
            }
            (Task::Delete, Some(path)) => {
                std::fs::remove_file(path).with_context(|| format!("{name} couldn’t be deleted"))?;
                format!("Deleted {name}")
            }
            _ => {
                save(folder, &Preset::new(&name, &group, self.parts, &self.edits))?;
                format!("Saved as {name}")
            }
        };
        Ok((said, group))
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<Answer> {
        let mut answer = None;
        let modal = Modal::new(egui::Id::unique("preset")).backdrop_color(Color32::from_black_alpha(140));
        let shown = modal.frame(Frame::window(&ctx.global_style())).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.horizontal(|ui| {
                ui.heading(match self.task {
                    Task::Save => "Save as preset",
                    Task::Rename => "Rename preset",
                    Task::Delete => "Delete preset",
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if cross(ui, "Close (Esc)").clicked() {
                        answer = Some(Answer::Cancel);
                    }
                });
            });
            ui.add_space(8.0);
            if self.task == Task::Delete {
                ui.add(Label::new(format!("Delete “{}”?", self.old[0])).wrap());
                ui.add_space(4.0);
                hint(ui, "Photos that were edited with it stay as they are.");
            } else {
                self.fields(ui);
            }
            if self.task == Task::Save {
                self.choose(ui, ctx.content_rect().height());
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if self.task == Task::Save {
                    for (name, parts) in [("Changed", Parts::changed(&self.edits)), ("None", Parts::NONE)] {
                        if ui.add(egui::Button::new(name).min_size(vec2(52.0, 30.0))).clicked() {
                            self.parts = parts;
                        }
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let replaces = self.names().is_some_and(|names| self.is_taken(&names));
                    let done = match self.task {
                        Task::Save if replaces => "Replace",
                        Task::Save => "Save",
                        Task::Rename => "Rename",
                        Task::Delete => "Delete",
                    };
                    let why = match self.names() {
                        None => "It needs a name",
                        _ if self.task == Task::Save => "Nothing is chosen",
                        _ => "Another preset has this name",
                    };
                    let done = ui.add_enabled(self.can_finish(), primary(done).min_size(vec2(96.0, 30.0)));
                    if done.on_hover_text("Enter").on_disabled_hover_text(why).clicked() {
                        answer = Some(Answer::Finish);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 30.0))).clicked() {
                        answer = Some(Answer::Cancel);
                    }
                });
            });
        });
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        if enter && self.names().is_none() {
            self.is_new = true; // stay in the field for the name
        }
        if enter && self.can_finish() {
            // With the Tab key on a button, Enter is for that.
            let on = ctx.memory(|memory| memory.focused());
            if on.is_none_or(|on| FIELDS.iter().any(|name| egui::Id::unique(*name) == on)) {
                answer = answer.or(Some(Answer::Finish));
            }
        }
        if shown.should_close() {
            answer = Some(Answer::Cancel);
        }
        answer
    }

    fn fields(&mut self, ui: &mut Ui) {
        let is_new = std::mem::take(&mut self.is_new);
        let mut groups: Vec<String> = self.known.iter().map(|[_, group]| group.clone()).collect();
        groups.sort();
        groups.dedup();
        for (label, id, text) in [("Name", FIELDS[0], &mut self.name), ("Group", FIELDS[1], &mut self.group)] {
            ui.horizontal(|ui| {
                ui.add_sized(vec2(48.0, 28.0), Label::new(label).halign(Align::LEFT));
                let has_menu = label == "Group" && groups.len() > 1;
                let width = ui.available_width() - if has_menu { 74.0 } else { 0.0 };
                let field = TextEdit::singleline(text).id(egui::Id::unique(id)).char_limit(80).desired_width(width);
                let field = ui.add(field.hint_text(if label == "Group" { GROUP } else { "" }));
                if is_new && label == "Name" {
                    field.request_focus();
                }
                if has_menu {
                    ui.menu_button("Choose", |ui| {
                        for group in &groups {
                            if ui.button(group).clicked() {
                                *text = group.clone();
                            }
                        }
                    });
                }
            });
        }
        if self.names().is_some_and(|names| self.is_taken(&names)) {
            let what = match self.task {
                Task::Save => "Replaces the preset that has this name.",
                _ => "Another preset has this name.",
            };
            ui.add_space(4.0);
            ui.colored_label(theme::ACCENT, what);
        }
    }

    fn choose(&mut self, ui: &mut Ui, height: f32) {
        ui.add_space(8.0);
        ui.label(egui::RichText::new("What it changes. Everything else in a photo stays as it is.").color(MUTED));
        ui.add_space(4.0);
        let room = (height - 330.0).max(100.0);
        egui::ScrollArea::vertical().id_salt("parts").max_height(room).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let why = "Not changed in this photo, so the preset would reset it";
            // Crop and healing belong to one photo.
            for part in Part::ALL.into_iter().filter(|part| !matches!(part, Part::Crop | Part::Healing)) {
                parts::choice(ui, part, &mut self.parts, &self.edits, why);
            }
        });
    }
}

const FIELDS: [&str; 2] = ["preset name", "preset group"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Cancel,
    Finish,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{mask::Masks, parts::tests::everything};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("latent-presets-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            Self(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn presets_change_only_what_they_are_about() {
        let folder = Folder::new("apply");
        let parts = Parts::only(&[Part::Light, Part::Curve, Part::Lens]);
        let path = save(&folder.0, &Preset::new("Evening / sun", GROUP, parts, &everything(1))).unwrap();
        assert_eq!(path.file_name().unwrap(), "Evening _ sun.latent-preset");
        let preset = Preset::read(&path).unwrap();
        assert_eq!((&*preset.name, &*preset.group), ("Evening / sun", GROUP));
        let (mut edits, mut expected) = (everything(2), everything(2));
        preset.apply(&mut edits);
        parts.put(&everything(1), &mut expected);
        assert_eq!(edits, expected);
        assert!(preset.edits.spots.is_empty() && preset.edits.saturation == 0.0, "nothing else is in the file");
    }

    #[test]
    fn only_presets_with_new_masks_need_a_new_version() {
        let version = |name: &str| {
            let mask = crate::mask::Mask { name: name.into(), ..Default::default() };
            let edits = Edits { masks: crate::mask::Masks::new(vec![mask]), ..Default::default() };
            let preset = Preset::new("A", GROUP, Parts::only(&[Part::Masks]), &edits);
            assert_eq!(Preset::parse(&serde_json::to_vec(&preset).unwrap()).unwrap(), preset);
            preset.version
        };
        assert_eq!([version(""), version("Face")], [REGIONS_VERSION, GROUP_VERSION]);
    }

    #[test]
    fn presets_of_older_versions_keep_their_look() {
        let folder = Folder::new("older");
        std::fs::create_dir_all(&folder.0).unwrap();
        let path = folder.0.join(format!("old.{EXTENSION}"));
        // Like 1.2.1 wrote them, which knew nothing of the two.
        let read = |parts: &[Part], version: u32| {
            let edits = Edits { highlights: -50.0, noise: 20.0, contrast: 5.0, vibrance: 9.0, ..Default::default() };
            let mut value = serde_json::to_value(Preset::new("Old", GROUP, Parts::only(parts), &edits)).unwrap();
            assert_eq!(value["version"], 2, "1.2.1 would show it differently");
            value["version"] = version.into();
            for name in ["plain_regions", "fixed_basics"] {
                value["edits"].as_object_mut().unwrap().remove(name);
            }
            std::fs::write(&path, value.to_string()).unwrap();
            let mut edits = Edits::default();
            Preset::read(&path).unwrap().apply(&mut edits);
            (edits.plain_regions, edits.fixed_basics)
        };
        assert_eq!(read(&[Part::Light], 1), (true, false));
        assert_eq!(read(&[Part::Noise], 1), (false, true));
        assert_eq!(read(&[Part::Light, Part::Noise], 1), (true, true));
        assert_eq!(read(&[Part::Color], 1), (false, false), "it isn't about them");
        assert_eq!(read(&[Part::Light, Part::Noise], 2), (false, false));
        // Another name changes nothing else.
        read(&[Part::Light], 1);
        rename(&path, "New", GROUP).unwrap();
        assert!(Preset::read(&path).unwrap().edits.plain_regions);
    }

    #[test]
    fn masks_are_added_to_those_of_the_photo() {
        let preset = Preset::new("a", GROUP, Parts::only(&[Part::Masks]), &everything(1));
        let mut edits = everything(2);
        let own = edits.masks.len();
        preset.apply(&mut edits);
        let both = edits.masks.len();
        assert!(both > own && edits.masks[..own] == everything(2).masks[..]);
        preset.apply(&mut edits);
        assert_eq!(edits.masks.len(), both, "they are there already");
        edits.masks = Masks::default();
        preset.apply(&mut edits);
        assert_eq!(edits.masks.len(), both - own);
    }

    #[test]
    fn the_same_name_replaces_and_others_never_do() {
        let folder = Folder::new("names");
        let preset = |name: &str, group: &str, exposure: f32| {
            let edits = Edits { exposure, ..Default::default() };
            Preset::new(name, group, Parts::only(&[Part::Light]), &edits)
        };
        let first = save(&folder.0, &preset("Warm?", GROUP, 1.0)).unwrap();
        assert_eq!(save(&folder.0, &preset("warm?", GROUP, 2.0)).unwrap(), first);
        let other = save(&folder.0, &preset("Warm!", GROUP, 3.0)).unwrap();
        let group = save(&folder.0, &preset("Warm?", "Weddings", 4.0)).unwrap();
        assert!(first != other && first != group && other != group);
        assert_eq!(all(&folder.0).len(), 3);
        let device = save(&folder.0, &preset("nul", GROUP, 5.0)).unwrap();
        assert!(device.file_name().unwrap() == "nul_.latent-preset" && device.is_file());

        let key = |path: &Path| Name::new(&path.to_string_lossy());
        let edits = Edits::default();
        let mut dialog = Dialog::change(&folder.0, key(&first), Task::Rename, &edits).unwrap();
        assert!(dialog.can_finish(), "its own name is not taken");
        dialog.name = "Warm!".into();
        assert!(!dialog.can_finish());
        dialog.name = " Cozy ".into();
        assert_eq!(dialog.finish(&folder.0).unwrap(), ("Renamed to Cozy".into(), GROUP.into()));
        let renamed = Preset::read(&first).unwrap();
        assert_eq!((&*renamed.name, renamed.edits.exposure), ("Cozy", 2.0));
        let dialog = Dialog::change(&folder.0, key(&other), Task::Delete, &edits).unwrap();
        dialog.finish(&folder.0).unwrap();
        assert!(!other.exists() && all(&folder.0).len() == 3);
    }

    #[test]
    fn files_that_make_no_sense_are_left_out() {
        let folder = Folder::new("damaged");
        let good = save(&folder.0, &Preset::new("Good", "", Parts::ALL, &everything(3))).unwrap();
        let text = std::fs::read_to_string(&good).unwrap();
        for (name, text) in [
            ("half", text[..text.len() / 2].to_owned()),
            ("newer", text.replace("\"version\": 2", "\"version\": 4")),
            ("nameless", text.replace("\"Good\"", "\"  \"")),
        ] {
            let path = folder.0.join(format!("{name}.{EXTENSION}"));
            std::fs::write(&path, text).unwrap();
            assert!(Preset::read(&path).is_err(), "{name}");
        }
        let found = all(&folder.0);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.group, GROUP, "without a group it is in the usual one");
    }

    #[test]
    fn at_first_only_what_was_changed_is_chosen() {
        let folder = Folder::new("changed");
        let edits = Edits { exposure: 1.0, crop: everything(1).crop, ..Default::default() };
        let mut dialog = Dialog::save(&folder.0, &edits, GROUP);
        assert_eq!(dialog.parts, Parts::only(&[Part::Light]));
        assert!(!dialog.can_finish(), "it has no name");
        dialog.name = "a".into();
        assert!(dialog.can_finish());
        dialog.parts = Parts::NONE;
        assert!(!dialog.can_finish());
    }
}
