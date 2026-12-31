//! The few things that Latent remembers between starts, in one small file. Two windows don't share
//! them while they run. Each only writes what was changed in it, and leaves the rest as it is in the file.

use std::{collections::BTreeMap, path::{Path, PathBuf}};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{catalog::Order, export::{self, Options}, filmstrip::{Filter, GRID_SIZES, USUAL_GRID_SIZE}, ingest, library::{Lock, replace_file}, models, parts::Parts};

/// Where the window was and how large, while it didn't fill the screen.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    /// Its left upper corner, in the pixels of all monitors together.
    pub at: Option<[i32; 2]>,
    /// Of what is in it, in points.
    pub size: [f32; 2],
    /// It did fill the screen.
    pub maximized: bool,
}

/// The least that everything fits into.
pub const LEAST: [f32; 2] = [720.0, 520.0];

impl Default for Place {
    fn default() -> Self {
        Self { at: None, size: [1280.0, 860.0], maximized: false }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub export: Options,
    /// Named ones to choose from.
    pub exports: Vec<export::Preset>,
    /// Show photos in the right colors on monitors that don't have the usual ones.
    pub match_monitor: bool,
    /// That were open lately, the last one first.
    pub folders: Vec<PathBuf>,
    /// The kinds of settings that were pasted last.
    pub paste: Parts,
    /// Whether changes go to all selected photos.
    pub together: bool,
    /// Of the photos of the library.
    pub order: Order,
    /// Of the photos of a folder that is open by itself.
    pub folder_order: Order,
    /// Where photos from cards go.
    pub card: ingest::Options,
    /// Where the last export went.
    pub export_folder: Option<PathBuf>,
    pub window: Place,
    /// All photos, or one. `None` if the user never changed that.
    pub grid: Option<bool>,
    pub grid_size: f32,
    pub filter: Filter,
    /// Of the side panel, those that were opened or closed.
    pub sections: BTreeMap<String, bool>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self { export: Options::default(), exports: export::Preset::usual(), match_monitor: true, folders: Vec::new(), paste: Parts::default(), together: true, order: Order::default(), folder_order: Order::Name, card: Default::default(), export_folder: None, window: Place::default(), grid: None, grid_size: USUAL_GRID_SIZE, filter: Filter::default(), sections: BTreeMap::new() }
    }
}

/// Where they are kept, and what is in there.
#[derive(Default)]
pub struct Kept {
    /// `None` keeps nothing, for tests.
    file: Option<PathBuf>,
    /// What this window knows of. The file may have more, from other windows.
    saved: Preferences,
}

impl Kept {
    /// What can't be read is as good as new.
    pub fn load() -> Self {
        Self::load_from(models::folder().ok().map(|folder| folder.join("preferences.json")))
    }

    pub fn load_from(file: Option<PathBuf>) -> Self {
        let saved = file.as_deref().and_then(read).unwrap_or_default();
        Self { file, saved }
    }

    pub fn get(&self) -> &Preferences {
        &self.saved
    }

    /// Only writes if something is new.
    pub fn keep(&mut self, new: Preferences) -> Result<()> {
        if let Some(file) = &self.file
            && new != self.saved
        {
            if let Some(folder) = file.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let lock = Lock::new();
            let all = combined(&self.saved, &new, read(file).as_ref().unwrap_or(&self.saved));
            replace_file(file, &serde_json::to_vec_pretty(&all)?)?;
            drop(lock);
            self.saved = new;
        }
        Ok(())
    }
}

fn read(file: &Path) -> Option<Preferences> {
    let mut saved: Preferences = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    saved.export = saved.export.sanitized();
    for preset in &mut saved.exports {
        preset.options = std::mem::take(&mut preset.options).sanitized();
    }
    let (least, most) = (LEAST, 16_000.0);
    saved.window.size = [0, 1].map(|i| saved.window.size[i].clamp(least[i], most));
    saved.grid_size = saved.grid_size.clamp(*GRID_SIZES.start(), *GRID_SIZES.end());
    Some(saved)
}

/// What this window made of `before`, and other windows meanwhile. Without `..`, so that nobody can forget
/// a new one.
fn combined(before: &Preferences, mine: &Preferences, theirs: &Preferences) -> Preferences {
    fn pick<T: PartialEq + Clone>(before: &T, mine: &T, theirs: &T) -> T {
        if mine == before { theirs.clone() } else { mine.clone() }
    }
    macro_rules! pick {
        ($($name:ident),*) => {{
            let Preferences { exports: _, $($name),* } = mine;
            Preferences {
                exports: presets(&before.exports, &mine.exports, &theirs.exports),
                $($name: pick(&before.$name, $name, &theirs.$name),)*
            }
        }};
    }
    pick!(export, match_monitor, folders, paste, together, order, folder_order, card, export_folder, window, grid, grid_size, filter, sections)
}

/// By name: those that were changed, added or deleted here, and all others as they are in the file.
fn presets(before: &[export::Preset], mine: &[export::Preset], theirs: &[export::Preset]) -> Vec<export::Preset> {
    if mine == before {
        return theirs.to_vec();
    }
    let find = |all: &[export::Preset], name: &str| all.iter().find(|preset| preset.name == name).cloned();
    let mut result = theirs.to_vec();
    result.retain(|preset| find(before, &preset.name).is_none() || find(mine, &preset.name).is_some());
    for preset in mine {
        let is_same = find(before, &preset.name).as_ref() == Some(preset);
        match result.iter_mut().find(|other| other.name == preset.name) {
            Some(other) if !is_same => *other = preset.clone(),
            None if !is_same => result.push(preset.clone()),
            _ => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{export::{Format, Sharpening}, parts::Part};

    #[test]
    fn two_windows_keep_what_the_other_one_changed() {
        let folder = std::env::temp_dir().join(format!("latent-two-windows-{}", std::process::id()));
        let file = folder.join("preferences.json");
        let load = || Kept::load_from(Some(file.clone()));
        let named = |name: &str, quality| export::Preset { name: name.into(), options: Options { quality, ..Default::default() } };
        let names = || load().get().exports.iter().map(|preset| preset.name.clone()).collect::<Vec<_>>();
        let first = Preferences { exports: vec![named("Print", 90), named("Web", 80)], ..Default::default() };
        load().keep(first.clone()).unwrap();
        let (mut here, mut there) = (load(), load());
        here.keep(Preferences { exports: vec![named("Print", 95), named("Anna", 70)], ..first.clone() }).unwrap();
        there.keep(Preferences { together: false, ..first.clone() }).unwrap();
        assert_eq!(names(), ["Print", "Anna"]);
        assert!(!load().get().together);
        // Each has changed the list.
        let mut presets = first.exports.clone();
        presets.push(named("Ben", 60));
        there.keep(Preferences { together: false, exports: presets, ..first.clone() }).unwrap();
        assert_eq!(names(), ["Print", "Anna", "Ben"]);
        assert_eq!(load().get().exports[0], named("Print", 95));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn export_settings_survive_a_restart_and_a_damaged_file() {
        let folder = std::env::temp_dir().join(format!("latent-preferences-{}", std::process::id()));
        let file = folder.join("new/preferences.json");
        let load = || Kept::load_from(Some(file.clone()));
        let options = Options {
            location: false,
            format: Format::Tiff,
            quality: 80,
            max_kb: Some(500),
            long_edge: Some(2048),
            sharpening: Sharpening::Strong,
            space: crate::space::Space::Adobe,
            name: "Anna {number}".into(),
        };
        assert_eq!(*load().get(), Preferences::default());
        let changed = Preferences {
            card: ingest::Options { to: Some("Photos".into()), backup: None, together: true, preset: Some("Warm.latent-preset".into()) },
            exports: vec![export::Preset { name: "Print".into(), options: options.clone() }],
            export: options,
            match_monitor: false,
            folders: vec!["a/b".into(), "c".into()],
            together: false,
            paste: Parts::only(&[Part::Color, Part::Masks]),
            order: Order::Name,
            folder_order: Order::Rated,
            export_folder: Some("d".into()),
            window: Place { at: Some([-1200, 40]), size: [900.0, 700.0], maximized: true },
            grid: Some(false),
            grid_size: 250.0,
            filter: Filter { stars: 3, hide_rejected: true, ..Default::default() },
            sections: [("Light".to_owned(), false), ("Detail".to_owned(), true)].into(),
        };
        load().keep(changed.clone()).unwrap();
        assert_eq!(*load().get(), changed);
        std::fs::write(&file, r#"{"export": {"quality": 0, "long_edge": 0, "new": 1}, "more": 2}"#).unwrap();
        let expected = Options { quality: 50, long_edge: Some(16), ..Default::default() };
        assert_eq!(*load().get(), Preferences { export: expected, ..Default::default() });
        // Nobody could use a window or a grid like this.
        std::fs::write(&file, r#"{"window": {"size": [3, 1e9]}, "grid_size": 0}"#).unwrap();
        let read = load();
        assert_eq!((read.get().window.size, read.get().grid_size), ([720.0, 16_000.0], 140.0));
        // From before settings could be pasted in parts, and with something unknown in its place.
        for paste in ["", r#", "paste": 7"#] {
            std::fs::write(&file, format!(r#"{{"match_monitor": false{paste}}}"#)).unwrap();
            assert_eq!(*load().get(), Preferences { match_monitor: false, ..Default::default() });
        }
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(*load().get(), Preferences::default());
        std::fs::remove_dir_all(&folder).unwrap();
        // Tests of the window keep nothing.
        Kept::default().keep(changed).unwrap();
    }
}
