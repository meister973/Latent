//! Moves photos to the trash of the system, with everything that was done to them. Nothing is ever deleted
//! here: who changes their mind finds the photo and its edits there.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use eframe::egui;

use crate::{
    batch::Failure,
    folder, ingest,
    library::{self, Flag, sidecar},
    pages, system,
    system::TRASH,
    versions,
};

/// A photo with all its versions, or only one of its versions.
#[derive(Clone, Debug, PartialEq)]
struct Item {
    path: PathBuf,
    versions: Vec<PathBuf>,
}

impl Item {
    fn all(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.path).chain(&self.versions)
    }

    fn is_version(&self) -> bool {
        versions::number(&self.path).is_some()
    }
}

/// What is about to go, to ask the user.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    items: Vec<Item>,
    /// Only what is rejected may go.
    rejected: bool,
    /// Versions the user didn't choose, but their photo.
    along: usize,
    /// Rejected photos that stay, because one of their versions isn't rejected.
    kept: usize,
}

/// What came of it.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Photos and versions that aren't there anymore.
    pub gone: Vec<PathBuf>,
    pub failed: Vec<Failure>,
}

impl Plan {
    /// `rejected`: these are all that are rejected, so nothing else may go with them.
    pub fn new(chosen: &[PathBuf], rejected: bool) -> Self {
        let mut others = versions_of(chosen);
        let is_chosen: HashSet<&PathBuf> = chosen.iter().collect();
        let mut plan = Self { rejected, ..Self::default() };
        let mut going: HashSet<&Path> = HashSet::new();
        for photo in chosen.iter().filter(|path| versions::number(path).is_none()) {
            let versions = others.remove(photo).unwrap_or_default();
            let along = versions.iter().filter(|path| !is_chosen.contains(path)).count();
            if rejected && along > 0 {
                plan.kept += 1;
                continue;
            }
            plan.along += along;
            going.insert(photo);
            plan.items.push(Item { path: photo.clone(), versions });
        }
        let alone = |path: &&PathBuf| versions::number(path).is_some() && !going.contains(&*versions::file(path));
        plan.items.extend(chosen.iter().filter(alone).map(|path| Item { path: path.clone(), versions: Vec::new() }));
        plan
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Every photo and version that goes.
    pub fn all(&self) -> impl Iterator<Item = &PathBuf> {
        self.items.iter().flat_map(Item::all)
    }

    /// Those that are chosen. A version counts like a photo, as everywhere.
    fn count(&self) -> usize {
        self.all().count() - self.along
    }

    fn question(&self) -> String {
        let what = match (self.count(), &self.items[..], self.rejected) {
            (1, [one, ..], _) => folder::name(&one.path),
            (n, _, true) => format!("{n} rejected photos"),
            (n, ..) => format!("{n} photos"),
        };
        format!("Move {what} to the {TRASH}?")
    }

    fn details(&self) -> String {
        let is_one = self.count() == 1;
        let mut text = String::new();
        if self.items.iter().all(Item::is_version) {
            text += if is_one { "The photo itself stays. " } else { "The photos themselves stay. " };
        }
        text += if is_one { "Its edits go along" } else { "Their edits go along" };
        text += &match self.along {
            0 => ".".to_owned(),
            1 => ", and 1 version that isn’t selected.".to_owned(),
            n => format!(", and {n} versions that aren’t selected."),
        };
        text += " You can put everything back from there.";
        text + &match self.kept {
            0 => String::new(),
            1 => " 1 rejected photo stays, because it has a version that isn’t rejected.".to_owned(),
            n => format!(" {n} rejected photos stay, because they have versions that aren’t rejected."),
        }
    }

    /// Can take a while, and Windows may ask something.
    pub fn run(self) -> Outcome {
        let mut outcome = Outcome::default();
        for item in &self.items {
            match put(item, self.rejected) {
                Ok(left) => {
                    outcome.gone.extend(item.all().cloned());
                    outcome.failed.extend(left);
                }
                Err(e) => outcome.failed.push(Failure { name: folder::name(&item.path), why: format!("{e:#}") }),
            }
        }
        outcome
    }
}

/// `None` until the user has decided.
pub fn ask(ctx: &egui::Context, plan: &Plan) -> Option<bool> {
    pages::confirm(ctx, system::MOVE_TO_TRASH, &plan.question(), &plan.details(), "Move")
}

/// The photo goes first: if that isn't possible, its edits stay with it. Returns those that didn't follow.
fn put(item: &Item, rejected: bool) -> Result<Vec<Failure>> {
    ensure!(!ingest::is_on_card(&item.path), "Photos on a camera’s card are never changed");
    if rejected {
        for path in item.all() {
            let is_rejected = library::about(path)?.0.mark.flag == Flag::Reject;
            ensure!(is_rejected, "It isn’t rejected anymore");
        }
    }
    let first = if item.is_version() { sidecar(&item.path) } else { item.path.clone() };
    ensure!(first.symlink_metadata().is_ok(), "It isn’t there anymore");
    system::to_trash(&first)?;
    let rest = item.all().map(|path| sidecar(path)).filter(|file| *file != first && file.symlink_metadata().is_ok());
    let failed = rest.filter_map(|file| {
        let e = system::to_trash(&file).err()?;
        Some(Failure { name: folder::name(&file), why: format!("{e:#}") })
    });
    Ok(failed.collect())
}

/// The versions there are of these photos, also those that aren't shown now.
fn versions_of(photos: &[PathBuf]) -> HashMap<PathBuf, Vec<PathBuf>> {
    let folders: HashSet<&Path> = photos.iter().filter_map(|path| path.parent()).collect();
    let mut all: HashMap<_, Vec<_>> = HashMap::new();
    for entry in folders.into_iter().filter_map(|folder| folder.read_dir().ok()).flatten().flatten() {
        if let Some(version) = library::photo_of(&entry.path()).filter(|path| versions::number(path).is_some()) {
            all.entry(versions::file(&version).into_owned()).or_default().push(version);
        }
    }
    all.values_mut().for_each(|versions| versions.sort_by_key(|path| versions::number(path)));
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Change, Library};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str, photos: &[&str]) -> Self {
            let path = std::env::temp_dir().join(format!("latent-trash-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            photos.iter().for_each(|photo| std::fs::write(path.join(photo), "photo").unwrap());
            Self(path)
        }

        fn files(&self, folder: &str) -> Vec<String> {
            let all = self.0.join(folder).read_dir().into_iter().flatten().flatten();
            let files = all.filter(|entry| entry.path().is_file());
            let mut names: Vec<_> = files.map(|entry| entry.file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_photo_takes_its_edits_and_versions_along() {
        let folder = Folder::new("along", &["1.arw", "2.arw"]);
        let [first, second] = ["1.arw", "2.arw"].map(|name| folder.0.join(name));
        let mut library = Library::default();
        library.mark(&[first.clone(), second.clone()], Change::Rating(3)).unwrap();
        let version = library.new_versions(&[first.clone()]).remove(0).unwrap();
        let other = library.new_versions(&[second.clone()]).remove(0).unwrap();

        let plan = Plan::new(&[first.clone()], false);
        assert_eq!(plan.question(), format!("Move 1.arw to the {TRASH}?"));
        assert!(plan.details().contains("1 version that isn’t selected"), "{}", plan.details());
        let outcome = plan.run();
        assert_eq!((outcome.gone, outcome.failed), (vec![first.clone(), version], vec![]));
        assert_eq!(folder.files(""), ["2.arw", "2.arw.2.latent", "2.arw.latent"]);
        assert_eq!(folder.files(".trash"), ["1.arw", "1.arw.2.latent", "1.arw.latent"], "nothing is lost");

        // Only the version.
        let plan = Plan::new(&[other.clone()], false);
        assert!(plan.details().starts_with("The photo itself stays."));
        assert_eq!(plan.run().gone, [other]);
        assert_eq!(folder.files(""), ["2.arw", "2.arw.latent"]);

        let outcome = Plan::new(&[first, second.clone()], false).run();
        assert_eq!((outcome.gone, outcome.failed.len()), (vec![second], 1), "one is gone already");
    }

    #[test]
    fn what_is_not_rejected_stays() {
        let folder = Folder::new("rejected", &["1.arw", "2.arw", "3.arw"]);
        let [first, second, third] = ["1.arw", "2.arw", "3.arw"].map(|name| folder.0.join(name));
        let mut library = Library::default();
        // Of the first the photo is rejected, but not its version. Of the second it's the other way around.
        let good = library.new_versions(&[first.clone()]).remove(0).unwrap();
        let bad = library.new_versions(&[second.clone()]).remove(0).unwrap();
        let rejected = [first.clone(), bad.clone(), third.clone()];
        library.mark(&rejected, Change::Flag(Flag::Reject)).unwrap();
        let plan = Plan::new(&rejected, true);
        assert_eq!(plan.question(), format!("Move 2 rejected photos to the {TRASH}?"));
        assert!(plan.details().contains("1 rejected photo stays"), "{}", plan.details());
        // Another window has a better opinion of it in the meantime.
        Library::default().mark(&[third], Change::Flag(Flag::Pick)).unwrap();
        let outcome = plan.run();
        assert_eq!((outcome.gone, outcome.failed.len()), (vec![bad], 1));
        assert!(good.parent().unwrap().join("1.arw").exists());
        assert_eq!(folder.files(""), ["1.arw", "1.arw.2.latent", "1.arw.latent", "2.arw", "3.arw", "3.arw.latent"]);
    }

    /// The real one, on a drive that is only for this: `LATENT_TRASH=FOLDER`.
    #[test]
    #[ignore = "puts files into the trash of the system"]
    fn the_real_trash_takes_files() {
        let folder = PathBuf::from(std::env::var_os("LATENT_TRASH").unwrap());
        let files: Vec<_> = (0..200).map(|i| folder.join(format!("{i} ü.arw"))).collect();
        files.iter().for_each(|file| std::fs::write(file, vec![1; 1 << 16]).unwrap());
        let start = std::time::Instant::now();
        files.iter().for_each(|file| system::to_real_trash(file).unwrap());
        println!("{:.2} ms per file", start.elapsed().as_secs_f64() * 1000.0 / 200.0);
        assert!(files.iter().all(|file| !file.exists()));
        println!("{:#}", system::to_real_trash(&files[0]).unwrap_err());
    }
}
