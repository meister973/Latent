//! Copies photos from a camera's card. Nothing on the card is ever changed or deleted, no file is ever
//! replaced, and every copy is read again and compared before it gets its name.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    hash::{DefaultHasher, Hasher},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{batch::Failure, edits::{Edits, Name}, facts, folder, library, presets, shelf, versions};

const CHUNK: usize = 1 << 20;
/// Time zones are this many seconds apart, or a multiple.
const QUARTER: i64 = 15 * 60;
/// The furthest is 14 hours ahead.
const ZONES: i64 = 14 * 4;

/// What cameras write besides photos. Whoever empties the card afterwards would miss them.
const OTHERS: [&str; 13] =
    ["mp4", "mov", "mts", "m2ts", "avi", "m4v", "mxf", "crm", "braw", "heic", "heif", "hif", "wav"];

/// Photos, videos and sound.
fn is_wanted(file: &Path) -> bool {
    let end = file.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    folder::is_photo(file) || OTHERS.contains(&&*end)
}

/// What is chosen in the dialog, remembered for the next time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub to: Option<PathBuf>,
    /// A second copy goes here.
    pub backup: Option<PathBuf>,
    /// All days in one folder.
    pub together: bool,
    /// The file of the preset that every photo starts with.
    pub preset: Option<PathBuf>,
}

/// A file on the card.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub path: PathBuf,
    pub size: u64,
    /// In seconds since the start of 1970, by the camera's clock.
    pub taken: i64,
    pub is_photo: bool,
    /// The library has it already.
    pub is_known: bool,
    /// The library has one like it on a drive that isn't connected, so they can't be compared.
    pub is_unsure: bool,
}

/// What is on a card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// The oldest first.
    pub items: Vec<Item>,
    /// How many files of other kinds there are. They stay on the card.
    pub others: BTreeMap<String, usize>,
    /// Folders and files that couldn't be read.
    pub unread: Vec<PathBuf>,
}

/// The photos of the library by name, size and when they were taken. Two cameras can agree in all of
/// that, so [`look`] compares the files as well.
#[derive(Default)]
pub struct Known {
    folders: Vec<PathBuf>,
    photos: HashMap<(Box<str>, u64, i64), Vec<u32>>,
}

/// Whether the library has a photo.
#[derive(Debug, PartialEq)]
enum Has {
    No,
    Yes,
    Unsure,
}

impl Known {
    pub fn add(&mut self, folder: &Path, photos: impl Iterator<Item = (Box<str>, u64, i64)>) {
        let i = self.folders.len() as u32;
        self.folders.push(folder.to_owned());
        photos.for_each(|photo| self.photos.entry(photo).or_default().push(i));
    }

    fn has(&self, path: &Path, size: u64, taken: i64) -> Has {
        let name = folder::name(path);
        let mut has = Has::No;
        for i in self.photos.get(&(name.as_str().into(), size, taken)).into_iter().flatten() {
            match is_same(path, &self.folders[*i as usize].join(&name)) {
                Ok(true) => return Has::Yes,
                Ok(false) => {}
                Err(_) => has = Has::Unsure,
            }
        }
        has
    }
}

/// Compares the beginning, the end and some parts in between. All of it would take minutes for a card, and
/// no two photos have the same noise.
fn is_same(a: &Path, b: &Path) -> Result<bool> {
    const PARTS: u64 = 8;
    const PART: u64 = 32 << 10;
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let size = a.metadata()?.len();
    if b.metadata()?.len() != size {
        return Ok(false);
    }
    let part = |file: &mut File, from: u64, length: u64| -> Result<Vec<u8>> {
        let mut bytes = vec![0; length as usize];
        file.seek(SeekFrom::Start(from))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    };
    if size <= PARTS * PART {
        return Ok(part(&mut a, 0, size)? == part(&mut b, 0, size)?);
    }
    for i in 0..PARTS {
        let from = (size - PART) * i / (PARTS - 1);
        if part(&mut a, from, PART)? != part(&mut b, from, PART)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Where drives are, except on Windows.
const VOLUMES: [&str; 3] = ["/Volumes", "/media", "/run/media"];

/// Cards and cameras that are connected now.
pub fn cards() -> Vec<PathBuf> {
    let places: Vec<PathBuf> = if cfg!(windows) {
        ('D'..='Z').map(|letter| format!("{letter}:\\").into()).collect()
    } else {
        let volumes = VOLUMES.map(std::fs::read_dir);
        volumes.into_iter().flatten().flatten().flatten().map(|volume| volume.path()).collect()
    };
    places.into_iter().filter(|place| place.join("DCIM").is_dir()).collect()
}

/// Whether this file is on a card or in a camera.
pub fn is_on_card(file: &Path) -> bool {
    is_on_card_of(file, is_drive)
}

fn is_drive(folder: &Path) -> bool {
    match folder.parent() {
        None => cfg!(windows),
        Some(over) => VOLUMES.iter().any(|volumes| over == Path::new(volumes) || over.parent() == Some(Path::new(volumes))),
    }
}

fn is_on_card_of(file: &Path, is_drive: impl Fn(&Path) -> bool) -> bool {
    file.ancestors().skip(1).any(|folder| is_drive(folder) && folder.join("DCIM").is_dir())
}

/// A card that is connected. Another one in the same reader isn't the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    place: PathBuf,
    made: Option<SystemTime>,
}

/// In tests, a folder with this file in it is a card. They never look for real ones.
pub(crate) const TEST_CARD: &str = "is-a-card";

/// The card with this photo, onto which nothing may be written. [`is_on_card`] is more careful, but for this a
/// hard disk isn't a card only because somebody has copied one onto it: edits of photos in other folders of it
/// have to be saved.
pub fn card_of(file: &Path) -> Option<Card> {
    if cfg!(test) {
        return card_with(file, |folder| folder.join(TEST_CARD).is_file(), |_| false);
    }
    card_with(file, is_drive, crate::system::is_removable)
}

fn card_with(file: &Path, is_drive: impl Fn(&Path) -> bool, is_removable: impl Fn(&Path) -> bool) -> Option<Card> {
    let place = file.ancestors().skip(1).find(|folder| is_drive(folder))?;
    let about = place.join("DCIM").metadata().ok().filter(|about| about.is_dir())?;
    let first = file.strip_prefix(place).ok()?.components().next()?;
    let is_inside = first.as_os_str().eq_ignore_ascii_case("DCIM");
    (is_inside || is_removable(place)).then(|| Card { place: place.to_owned(), made: about.created().ok() })
}

/// Everything on the card that is worth copying.
pub fn look(card: &Path, known: &Known, stop: &AtomicBool) -> Result<Found> {
    let mut others = BTreeMap::new();
    let (mut files, mut next, mut unread) = (Vec::new(), vec![card.to_owned()], Vec::new());
    std::fs::read_dir(card).with_context(|| format!("Can’t read {}", card.display()))?;
    while let Some(folder) = next.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(_) => {
                unread.push(folder);
                continue;
            }
        };
        for entry in entries {
            if stop.load(Ordering::Relaxed) {
                bail!("Stopped");
            }
            let Ok((entry, kind)) = entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) else {
                if unread.last() != Some(&folder) {
                    unread.push(folder.clone());
                }
                continue;
            };
            let path = entry.path();
            // What a Mac leaves on foreign drives, and what belongs to the system.
            if entry.file_name().to_string_lossy().starts_with(['.', '$']) {
                continue;
            }
            if kind.is_dir() {
                if entry.file_name() != "System Volume Information" {
                    next.push(path);
                }
            } else if kind.is_file() {
                if is_wanted(&path) {
                    let is_photo = folder::is_photo(&path);
                    files.push((path, is_photo));
                } else {
                    let end = path.extension().unwrap_or_default().to_string_lossy();
                    *others.entry(end.to_uppercase()).or_default() += 1;
                }
            }
        }
    }
    let item = |(path, is_photo): (PathBuf, bool)| {
        if stop.load(Ordering::Relaxed) {
            bail!("Stopped");
        }
        let Ok(about) = path.metadata() else { return Ok(Err(path)) };
        let written = if is_photo { facts::read(&path).taken } else { None };
        let changed = about.modified().ok().and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
        let changed = changed.map_or(0, |since| since.as_secs() as i64);
        let taken = written.unwrap_or(changed);
        let has = known.has(&path, about.len(), taken);
        let ahead = written.map(|written| (written - changed + QUARTER / 2).div_euclid(QUARTER));
        let (is_known, is_unsure) = (has == Has::Yes, has == Has::Unsure);
        Ok(Ok((Item { path, size: about.len(), taken, is_photo, is_known, is_unsure }, ahead)))
    };
    // More at once don't make a card faster.
    let readers = rayon::ThreadPoolBuilder::new().num_threads(3).build()?;
    let found = readers.install(|| files.into_par_iter().map(item).collect::<Result<Vec<_>>>())?;
    ensure!(card.is_dir(), "The card isn’t there anymore");
    let (mut items, mut ahead) = (Vec::new(), Vec::new());
    for one in found {
        match one {
            Ok((item, zone)) => {
                items.push(item);
                ahead.push(zone);
            }
            Err(path) => unread.push(path),
        }
    }
    // Photos say when they were taken where they were taken, other files only in universal time. How far
    // apart these are is seen in the photos, so a video of the same evening gets into the same folder.
    let mut counts = HashMap::<i64, usize>::new();
    ahead.into_iter().flatten().for_each(|ahead| *counts.entry(ahead).or_default() += 1);
    let ahead = counts.into_iter().max_by_key(|(ahead, count)| (*count, -ahead.abs())).map_or(0, |(ahead, _)| ahead);
    if (-ZONES..=ZONES).contains(&ahead) {
        items.iter_mut().filter(|item| !item.is_photo).for_each(|item| item.taken += ahead * QUARTER);
    }
    items.sort_by(|a, b| a.taken.cmp(&b.taken).then_with(|| folder::natural_order(&folder::name(&a.path), &folder::name(&b.path))));
    Ok(Found { items, others, unread })
}

/// Part of the name of a folder on every system.
pub fn clean(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c)).collect();
    name.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches('.').trim().to_owned()
}

/// The folder for something from this day, like `2026/2026-10-31 Halloween`.
pub fn folder_of(taken: i64, name: &str) -> PathBuf {
    let [year, month, day] = facts::date(taken);
    let folder = format!("{year}-{month:02}-{day:02} {}", clean(name));
    Path::new(&year.to_string()).join(folder.trim())
}

/// What to copy, and where to.
pub struct Job {
    /// The card.
    pub from: PathBuf,
    pub items: Vec<Item>,
    pub options: Options,
    /// Of the shoot, for the folders.
    pub name: String,
}

impl Job {
    /// The folder of each item, below the one that was chosen.
    fn folders(&self) -> Vec<PathBuf> {
        let first = self.items.first().map_or(0, |item| item.taken);
        let day = |item: &Item| if self.options.together { first } else { item.taken };
        self.items.iter().map(|item| folder_of(day(item), &self.name)).collect()
    }

    /// All folders, each once.
    pub fn all_folders(&self) -> Vec<PathBuf> {
        let mut all = self.folders();
        all.dedup();
        all
    }

    /// Why it can't be done like this.
    pub fn problem(&self) -> Option<&'static str> {
        let Options { to, backup, .. } = &self.options;
        match to {
            None => Some("Choose a folder to copy to"),
            Some(to) if to.starts_with(&self.from) => Some("The photos would be copied onto the card. Choose another folder"),
            _ if backup.as_ref().is_some_and(|backup| backup.starts_with(&self.from)) => {
                Some("The second copy would be on the card. Choose another folder")
            }
            _ if to == backup => Some("Both copies would be in the same folder. Choose another one for the second"),
            _ => None,
        }
    }

    /// What the preset makes of a photo that has no edits yet.
    fn first_file(&self) -> Result<Option<Vec<u8>>> {
        let Some(preset) = &self.options.preset else { return Ok(None) };
        let edits = presets::applied(preset, &Edits::default()).context("The preset can’t be read. Choose another one, or none")?;
        library::first_file(&edits, format!("Preset: {}", shelf::title(Name::new(&preset.to_string_lossy()))))
    }

    /// Copy one after the other until all are done, or `stop`. `tell` hears about each. A full disk ends it.
    pub fn run(&self, stop: &AtomicBool, tell: &dyn Fn(Result<(), Failure>)) -> Result<()> {
        if let Some(problem) = self.problem() {
            bail!(problem);
        }
        let places: Vec<&PathBuf> = self.options.to.iter().chain(&self.options.backup).collect();
        // A drive that is missing must not become a folder on another one.
        if let Some(gone) = places.iter().find(|place| !place.is_dir()) {
            bail!("{} isn’t there. Is its drive connected?", gone.display());
        }
        let first = self.first_file()?;
        for folder in places.iter().flat_map(|place| self.all_folders().into_iter().map(|folder| place.join(folder))) {
            library::remove_old_drafts(&folder, |file| is_wanted(file) || library::photo_of(file).is_some());
        }
        let mut versions = HashMap::new();
        for (item, folder) in self.items.iter().zip(self.folders()) {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let folders: Vec<PathBuf> = places.iter().map(|place| place.join(&folder)).collect();
            let result = copy(&item.path, &folders, first.as_deref().filter(|_| item.is_photo), &mut versions, stop);
            if let Err(e) = &result {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if library::is_disk_full(e) {
                    bail!("The disk is full. Photos that were copied before that are fine");
                }
                let is_there = item.path.parent().is_some_and(Path::is_dir);
                ensure!(is_there, "The card isn’t there anymore. Photos that were copied before that are fine");
            }
            tell(result.map_err(|e| Failure { name: folder::name(&item.path), why: format!("{e:#}") }));
        }
        Ok(())
    }
}

/// A copy that has no name yet. It is deleted if it never gets one.
struct Draft {
    path: PathBuf,
    file: File,
    to: PathBuf,
}

impl Drop for Draft {
    fn drop(&mut self) {
        // Gone already if it got its name.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Copy a file into some folders, and what Latent knows about it. If that is nothing, the new copies start
/// with `first`. One that was there already stays as it is.
fn copy(from: &Path, folders: &[PathBuf], first: Option<&[u8]>, versions: &mut Orphans, stop: &AtomicBool) -> Result<()> {
    let name = from.file_name().context("not a file")?;
    let mut drafts = Vec::new();
    for folder in folders {
        std::fs::create_dir_all(folder).with_context(|| format!("Can’t make {}", folder.display()))?;
        let to = folder.join(name);
        let old = versions.entry(folder.clone()).or_insert_with(|| have_versions(folder));
        if let Some(copy) = find_copy(from, &to, old, stop)? {
            copy_edits(from, &copy, None)?; // in case it was stopped right before that
        } else {
            let (path, file) = library::temporary(&to).with_context(|| format!("Can’t write to {}", folder.display()))?;
            drafts.push(Draft { path, file, to });
        }
    }
    if drafts.is_empty() {
        return Ok(());
    }
    let mut source = File::open(from)?;
    let about = source.metadata()?;
    let mut writers = drafts.iter_mut().map(|draft| &mut draft.file).collect::<Vec<_>>();
    let hash = each_part(&mut source, stop, |part| writers.iter_mut().try_for_each(|file| file.write_all(part)))?;
    drop(writers);
    for mut draft in drafts {
        let why = || format!("Can’t write {}", draft.to.display());
        if let Ok(changed) = about.modified() {
            let _ = draft.file.set_modified(changed);
        }
        draft.file.sync_all().with_context(why)?;
        let mut copy = File::open(&draft.path).with_context(why)?;
        let is_same = copy.metadata()?.len() == about.len() && each_part(&mut copy, stop, |_| Ok(()))? == hash;
        ensure!(is_same, "The copy in {} isn’t the same as the photo on the card", draft.to.parent().unwrap_or(Path::new("")).display());
        drop(copy);
        draft.file = File::open(&draft.path)?; // no longer for writing
        let old = draft.to.parent().and_then(|folder| versions.get(folder));
        let to = give_name(&draft.path, &draft.to, old.unwrap_or(&HashSet::new()))?;
        copy_edits(from, &to, first)?;
    }
    Ok(())
}

/// Unless the copy has some already. A photo without any gets what is in `first`.
fn copy_edits(photo: &Path, copy: &Path, first: Option<&[u8]>) -> Result<()> {
    let why = "The edits of the photo couldn’t be copied";
    let edits = match std::fs::read(library::sidecar(photo)) {
        Err(e) if e.kind() == ErrorKind::NotFound => match first {
            Some(first) => first.to_vec(),
            None => return Ok(()),
        },
        edits => edits.context(why)?,
    };
    let to = library::sidecar(copy);
    match std::fs::read(&to) {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        // The beginning of them is left of a copy that was interrupted.
        Ok(there) if there.len() < edits.len() && edits.starts_with(&there) => {
            std::fs::remove_file(&to).context(why)?;
        }
        Ok(_) => return Ok(()),
        Err(e) => return Err(e).context(why),
    }
    let (path, file) = library::temporary(&to).context(why)?;
    let mut draft = Draft { path, file, to };
    draft.file.write_all(&edits).and_then(|()| draft.file.sync_all()).context(why)?;
    // Not a rename, because that would replace what another window has written since.
    std::fs::hard_link(&draft.path, &draft.to)
        .or_else(|_| {
            draft.file = File::open(&draft.path)?; // no longer for writing
            library::name_new(&draft.path, &draft.to)
        })
        .or_else(|e| if e.kind() == ErrorKind::AlreadyExists { Ok(()) } else { Err(e) })
        .context(why)
}

/// Returns a number that is another one for nearly every other content.
fn each_part(file: &mut File, stop: &AtomicBool, mut part: impl FnMut(&[u8]) -> std::io::Result<()>) -> Result<u64> {
    let mut hasher = DefaultHasher::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        if stop.load(Ordering::Relaxed) {
            bail!("Stopped");
        }
        match file.read(&mut buffer) {
            Ok(0) => return Ok(hasher.finish()),
            Ok(count) => {
                hasher.write(&buffer[..count]);
                part(&buffer[..count])?;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// The names that a file gets when others are taken: `DSC1.ARW`, `DSC1-2.ARW`, `DSC1-3.ARW`…
fn names(to: &Path) -> impl Iterator<Item = PathBuf> {
    let stem = to.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let end = to.extension().map(|end| format!(".{}", end.to_string_lossy())).unwrap_or_default();
    let others = (2..).map(move |i| format!("{stem}-{i}{end}"));
    let folder = to.parent().unwrap_or(Path::new("")).to_owned();
    std::iter::once(to.to_owned()).chain(others.map(move |name| folder.join(name)))
}

/// The names of files with versions, in small letters, for each folder.
type Orphans = HashMap<PathBuf, HashSet<String>>;

fn small_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_lowercase()
}

fn have_versions(folder: &Path) -> HashSet<String> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let photos = files.filter_map(|file| library::photo_of(Path::new(&file.file_name())));
    photos.filter(|photo| versions::number(photo).is_some()).map(|photo| small_name(&versions::file(&photo))).collect()
}

/// Edits without a photo are left of one that was deleted or moved. They must not get another one.
/// `old` has the names of those with other versions.
fn is_taken(name: &Path, old: &HashSet<String>) -> bool {
    name.symlink_metadata().is_ok()
        || library::sidecar(name).symlink_metadata().is_ok()
        || !old.is_empty() && old.contains(&small_name(name))
}

/// This very file in the folder where it would go, maybe under another number.
fn find_copy(from: &Path, to: &Path, old: &HashSet<String>, stop: &AtomicBool) -> Result<Option<PathBuf>> {
    let size = from.metadata()?.len();
    let mut hash = None;
    for name in names(to).take_while(|name| is_taken(name, old)) {
        if name.metadata().is_ok_and(|about| about.len() == size) && size > 0 {
            let hash = match hash {
                Some(hash) => hash,
                None => *hash.insert(each_part(&mut File::open(from)?, stop, |_| Ok(()))?),
            };
            if each_part(&mut File::open(&name)?, stop, |_| Ok(()))? == hash {
                return Ok(Some(name));
            }
        }
    }
    Ok(None)
}

/// Rename a finished copy to the first name that is free. Renaming alone would replace a file.
fn give_name(draft: &Path, to: &Path, old: &HashSet<String>) -> Result<PathBuf> {
    for name in names(to).filter(|name| !is_taken(name, old)) {
        match library::name_new(draft, &name) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("Can’t write {}", name.display())),
            Ok(()) => return Ok(name),
        }
    }
    unreachable!("there are always more numbers")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parts::Parts;
    use std::cell::RefCell;

    struct Disk(PathBuf);

    impl Disk {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("latent-ingest-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("card/DCIM/100")).unwrap();
            Self(path)
        }

        /// Taken on this day of October 2026, at noon.
        fn file(&self, place: &str, content: &str, day: i64) -> PathBuf {
            let path = self.0.join(place);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            let seconds = facts::days([2026, 10, day]) as u64 * 86_400 + 43_200;
            let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
            File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
            path
        }

        fn look(&self, known: &Known) -> Vec<Item> {
            look(&self.0.join("card"), known, &AtomicBool::new(false)).unwrap().items
        }

        fn job(&self, items: Vec<Item>) -> Job {
            std::fs::create_dir_all(self.0.join("photos")).unwrap();
            let options = Options { to: Some(self.0.join("photos")), ..Default::default() };
            Job { from: self.0.join("card"), items, options, name: "Halloween".into() }
        }

        /// All files with what is in them, except for the card.
        fn copies(&self, place: &str) -> Vec<(String, String)> {
            let (mut all, mut next) = (Vec::new(), vec![self.0.join(place)]);
            while let Some(folder) = next.pop() {
                for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                    if entry.path().is_dir() {
                        next.push(entry.path());
                    } else {
                        let name = entry.path().strip_prefix(self.0.join(place)).unwrap().to_string_lossy().replace('\\', "/");
                        all.push((name, std::fs::read_to_string(entry.path()).unwrap()));
                    }
                }
            }
            all.sort();
            all
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn run(job: &Job) -> Vec<Failure> {
        let failed = RefCell::new(Vec::new());
        job.run(&AtomicBool::new(false), &|result| failed.borrow_mut().extend(result.err())).unwrap();
        failed.into_inner()
    }

    #[test]
    fn files_on_a_card_are_recognized() {
        let disk = Disk::new("on-card");
        let is_drive = |folder: &Path| folder == disk.0.join("card") || folder == disk.0.join("photos");
        assert!(is_on_card_of(&disk.0.join("card/DCIM/100/1.arw"), is_drive));
        // Copied with its folders, but not a card.
        std::fs::create_dir_all(disk.0.join("photos/rome/DCIM")).unwrap();
        assert!(!is_on_card_of(&disk.0.join("photos/rome/DCIM/1.arw"), is_drive));
        assert!(!is_on_card(&disk.0.join("card/DCIM/100/1.arw")), "a temporary folder is no drive");
        // A hard disk with a copy of a card in it still keeps edits elsewhere. A card doesn't.
        let of = |file: &str, removable| card_with(&disk.0.join(file), is_drive, |_| removable);
        assert!(of("card/DCIM/100/1.arw", false).is_some() && of("card/dcim/100/1.arw", false).is_some());
        assert!(of("card/2026/1.arw", false).is_none() && of("card/2026/1.arw", true).is_some());
        assert!(of("photos/1.arw", true).is_none(), "it has no DCIM");
    }

    #[test]
    fn looking_at_a_card_can_be_stopped() {
        let disk = Disk::new("stop-looking");
        // Nothing to copy, so only the walk can notice.
        disk.file("card/DCIM/100/INDEX.BIN", "", 1);
        let found = look(&disk.0.join("card"), &Known::default(), &AtomicBool::new(true));
        assert_eq!(found.unwrap_err().to_string(), "Stopped");
        assert!(look(&disk.0.join("missing"), &Known::default(), &AtomicBool::new(false)).is_err());
    }

    /// Takes the right to list a folder away for as long as it lives.
    #[cfg(windows)]
    struct Forbidden(PathBuf, String);

    #[cfg(windows)]
    impl Forbidden {
        fn new(folder: PathBuf) -> Self {
            let user = std::env::var("USERNAME").unwrap();
            let forbidden = Self(folder, user);
            forbidden.change("/deny", &format!("{}:(RD)", forbidden.1));
            forbidden
        }

        fn change(&self, what: &str, who: &str) {
            let done = std::process::Command::new("icacls").arg(&self.0).args([what, who]).output().unwrap();
            assert!(done.status.success());
        }
    }

    #[cfg(windows)]
    impl Drop for Forbidden {
        fn drop(&mut self) {
            self.change("/remove:d", &self.1);
        }
    }

    #[test]
    #[cfg(windows)]
    fn a_folder_that_cannot_be_read_does_not_keep_others_from_being_copied() {
        let disk = Disk::new("unread");
        disk.file("card/DCIM/100/DSC1.ARW", "one", 30);
        disk.file("card/DCIM/101/DSC2.ARW", "two", 30);
        let forbidden = Forbidden::new(disk.0.join("card/DCIM/101"));
        let found = look(&disk.0.join("card"), &Known::default(), &AtomicBool::new(false)).unwrap();
        assert_eq!(found.items.iter().map(|item| folder::name(&item.path)).collect::<Vec<_>>(), ["DSC1.ARW"]);
        assert_eq!(found.unread, [forbidden.0.clone()]);
    }

    #[test]
    fn copies_start_with_the_preset_unless_they_have_edits_already() {
        let disk = Disk::new("preset");
        for name in ["DSC1.ARW", "DSC2.ARW", "DSC3.ARW", "FILM.MP4"] {
            disk.file(&format!("card/DCIM/100/{name}"), name, 30);
        }
        let own = Edits { exposure: -1.0, ..Default::default() };
        let own = library::first_file(&own, "Own".into()).unwrap().unwrap();
        std::fs::write(disk.0.join("card/DCIM/100/DSC2.ARW.latent"), own).unwrap();
        // This one was copied before and nobody changed it.
        let place = "photos/2026/2026-10-30 Halloween";
        disk.file(&format!("{place}/DSC3.ARW"), "DSC3.ARW", 30);
        let warm = Edits { exposure: 0.5, contrast: 20.0, ..Default::default() };
        let preset = presets::Preset::new("Warm", presets::GROUP, Parts::changed(&warm), &warm);
        let preset = presets::save(&disk.0.join("presets"), &preset).unwrap();
        let mut job = disk.job(disk.look(&Known::default()));
        job.options.preset = Some(preset.clone());
        assert!(run(&job).is_empty());
        let place = disk.0.join(place);
        let edits = |name: &str| library::saved_edits(&place.join(name)).unwrap();
        assert_eq!(edits("DSC1.ARW"), warm);
        assert_eq!(edits("DSC2.ARW").exposure, -1.0);
        assert_eq!(edits("DSC3.ARW"), Edits::default());
        assert!(place.join("FILM.MP4").exists() && !place.join("FILM.MP4.latent").exists());
        assert!(!disk.0.join("card/DCIM/100/DSC1.ARW.latent").exists(), "nothing is written to the card");
        // It is a step that can be taken back.
        let mut library = library::Library::default();
        let photo = library.photo(&place.join("DSC1.ARW"));
        assert_eq!(photo.history().steps.len(), 1);
        photo.undo(&place.join("DSC1.ARW")).unwrap();
        assert_eq!(edits("DSC1.ARW"), Edits::default());

        // Without the preset, nothing is copied that would look different from what was asked for.
        std::fs::remove_file(preset).unwrap();
        std::fs::remove_dir_all(&place).unwrap();
        assert!(job.run(&AtomicBool::new(false), &|_| ()).unwrap_err().to_string().contains("preset"));
        assert!(!place.exists());
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected.iter().map(|(name, content)| (name.to_string(), content.to_string())).collect()
    }

    #[test]
    fn a_card_is_copied_into_a_folder_for_each_day_and_stays_as_it_was() {
        let disk = Disk::new("days");
        disk.file("card/DCIM/100/DSC1.ARW", "one", 30);
        disk.file("card/DCIM/100/DSC2.ARW", "two", 31);
        disk.file("card/DCIM/100/DSC2.ARW.latent", "{}", 31);
        disk.file("card/PRIVATE/CLIP/C1.MP4", "film", 31);
        disk.file("card/DCIM/100/._DSC1.ARW", "junk", 31);
        disk.file("card/PRIVATE/STATUS.BIN", "junk", 31);
        let before = disk.copies("card");
        let items = disk.look(&Known::default());
        assert_eq!(items.iter().map(|item| folder::name(&item.path)).collect::<Vec<_>>(), ["DSC1.ARW", "C1.MP4", "DSC2.ARW"]);
        let job = disk.job(items.clone());
        assert_eq!(job.all_folders().len(), 2);
        assert!(run(&job).is_empty());
        let expected = [
            ("2026/2026-10-30 Halloween/DSC1.ARW", "one"),
            ("2026/2026-10-31 Halloween/C1.MP4", "film"),
            ("2026/2026-10-31 Halloween/DSC2.ARW", "two"),
            ("2026/2026-10-31 Halloween/DSC2.ARW.latent", "{}"),
        ];
        assert_eq!(disk.copies("photos"), pairs(&expected));
        assert_eq!(disk.copies("card"), before);
        // The library recognizes them the next time.
        let copy = disk.0.join("photos/2026/2026-10-30 Halloween/DSC1.ARW");
        assert_eq!(copy.metadata().unwrap().modified().unwrap(), items[0].path.metadata().unwrap().modified().unwrap());
        let folder = copy.parent().unwrap();
        let mut known = Known::default();
        known.add(folder, [("DSC1.ARW".into(), 3, items[0].taken), ("DSC2.ARW".into(), 3, items[0].taken)].into_iter());
        assert_eq!(disk.look(&known).iter().map(|item| item.is_known).collect::<Vec<_>>(), [true, false, false]);

        // Once more changes nothing.
        assert!(run(&job).is_empty());
        assert_eq!(disk.copies("photos"), pairs(&expected));
    }

    #[test]
    fn nothing_is_replaced_and_a_second_copy_is_made() {
        let disk = Disk::new("names");
        disk.file("card/DCIM/100/DSC1.ARW", "first", 31);
        disk.file("card/DCIM/101/DSC1.ARW", "other", 31);
        disk.file("photos/2026/2026-10-31 A B/DSC1.ARW", "mine!", 31);
        let mut job = disk.job(disk.look(&Known::default()));
        (job.name, job.options.backup, job.options.together) = (" A: /B.".into(), Some(disk.0.join("backup")), true);
        // Not connected.
        assert!(job.run(&AtomicBool::new(false), &|_| ()).is_err() && disk.copies("photos").len() == 1);
        std::fs::create_dir_all(disk.0.join("backup")).unwrap();
        assert!(run(&job).is_empty());
        let mut copies: Vec<_> = disk.copies("photos").into_iter().map(|(_, content)| content).collect();
        copies.sort();
        assert_eq!(copies, ["first", "mine!", "other"]);
        assert_eq!(disk.copies("photos").iter().find(|(name, _)| name.ends_with("DSC1.ARW")).unwrap().1, "mine!");
        assert_eq!(disk.copies("backup").len(), 2);
        // Under another number it is known as well.
        assert!(run(&job).is_empty());
        assert_eq!((disk.copies("photos").len(), disk.copies("backup").len()), (3, 2));
    }

    #[test]
    fn photos_of_two_cameras_are_only_left_out_if_they_are_the_same() {
        let disk = Disk::new("cameras");
        // The same name, size and second.
        disk.file("card/DCIM/100/DSC1.ARW", "camera A", 31);
        let other = disk.file("library/DSC1.ARW", "camera B", 31);
        let taken = disk.look(&Known::default())[0].taken;
        let mut known = Known::default();
        known.add(&disk.0.join("library"), [("DSC1.ARW".into(), 8, taken)].into_iter());
        let look = |known: &Known| disk.look(known).iter().map(|item| (item.is_known, item.is_unsure)).collect::<Vec<_>>();
        assert_eq!(look(&known), [(false, false)]);
        // Its drive isn't connected.
        std::fs::remove_file(&other).unwrap();
        assert_eq!(look(&known), [(false, true)]);
        // One of two is enough.
        disk.file("twin/DSC1.ARW", "camera A", 31);
        known.add(&disk.0.join("twin"), [("DSC1.ARW".into(), 8, taken)].into_iter());
        assert_eq!(look(&known), [(true, false)]);

        // Large ones differ somewhere in the middle.
        let large = |name: &str, at: usize| {
            let mut bytes = vec![7; 900_000];
            bytes[at..at + 100_000].fill(8);
            let path = disk.0.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let (a, b, c) = (large("a", 300_000), large("b", 300_000), large("c", 500_000));
        assert!(is_same(&a, &b).unwrap() && !is_same(&a, &c).unwrap());
        assert!(is_same(&a, &disk.0.join("missing")).is_err());
    }

    #[test]
    fn edits_that_were_left_behind_get_no_other_photo() {
        let disk = Disk::new("orphan");
        disk.file("card/DCIM/100/DSC1.ARW", "new", 31);
        disk.file("card/DCIM/100/DSC2.ARW", "two", 31);
        let edits = disk.file("card/DCIM/100/DSC2.ARW.latent", "mine", 31);
        disk.file("photos/2026/2026-10-31 Halloween/DSC1.ARW.latent", "of another", 31);
        let job = disk.job(disk.look(&Known::default()));
        let expected = [
            ("2026/2026-10-31 Halloween/DSC1-2.ARW", "new"),
            ("2026/2026-10-31 Halloween/DSC1.ARW.latent", "of another"),
            ("2026/2026-10-31 Halloween/DSC2.ARW", "two"),
            ("2026/2026-10-31 Halloween/DSC2.ARW.latent", "mine"),
        ];
        for _ in 0..2 {
            assert!(run(&job).is_empty());
            assert_eq!(disk.copies("photos"), pairs(&expected));
        }
        // Stopped after the photo and before its edits.
        let copy = disk.0.join("photos/2026/2026-10-31 Halloween/DSC2.ARW.latent");
        std::fs::remove_file(&copy).unwrap();
        assert!(run(&job).is_empty());
        assert_eq!(disk.copies("photos"), pairs(&expected));
        // Stopped in the middle of them, as earlier versions could.
        for half in ["", "mi"] {
            std::fs::write(&copy, half).unwrap();
            assert!(run(&job).is_empty());
            assert_eq!(disk.copies("photos"), pairs(&expected));
        }
        // Changed since.
        std::fs::write(&copy, "newer").unwrap();
        std::fs::write(&edits, "older").unwrap();
        assert!(run(&job).is_empty());
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "newer");
    }

    #[test]
    fn versions_that_were_left_behind_get_no_other_photo() {
        let disk = Disk::new("orphan-versions");
        disk.file("card/DCIM/100/DSC1.ARW", "new", 31);
        disk.file("photos/2026/2026-10-31 Halloween/dsc1.arw.2.latent", "of another", 31);
        let job = disk.job(disk.look(&Known::default()));
        for _ in 0..2 {
            assert!(run(&job).is_empty());
            let copies = disk.copies("photos");
            assert_eq!(copies.len(), 2);
            assert!(copies.contains(&("2026/2026-10-31 Halloween/DSC1-2.ARW".into(), "new".into())), "{copies:?}");
        }
    }

    #[test]
    fn stopping_and_errors_leave_no_halves_behind() {
        let disk = Disk::new("halves");
        disk.file("card/DCIM/100/DSC1.ARW", "one", 30);
        let gone = disk.file("card/DCIM/100/DSC2.ARW", "two", 30);
        disk.file("card/DCIM/100/DSC3.ARW", "three", 30);
        let job = disk.job(disk.look(&Known::default()));
        let stop = AtomicBool::new(false);
        job.run(&stop, &|_| stop.store(true, Ordering::Relaxed)).unwrap();
        assert_eq!(disk.copies("photos").len(), 1);
        std::fs::remove_file(gone).unwrap();
        let failed = run(&job);
        assert_eq!(failed.iter().map(|failure| failure.name.as_str()).collect::<Vec<_>>(), ["DSC2.ARW"]);
        let names: Vec<_> = disk.copies("photos").into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["2026/2026-10-30 Halloween/DSC1.ARW", "2026/2026-10-30 Halloween/DSC3.ARW"]);

        // The card was pulled out.
        std::fs::remove_dir_all(disk.0.join("card")).unwrap();
        std::fs::remove_dir_all(disk.0.join("photos")).unwrap();
        std::fs::create_dir_all(disk.0.join("photos")).unwrap();
        assert!(job.run(&AtomicBool::new(false), &|_| ()).is_err());
        assert!(disk.copies("photos").is_empty());
    }

    #[test]
    fn videos_get_the_day_of_the_photos_and_other_files_are_named() {
        let disk = Disk::new("zones");
        // On the 31st at 21:00 in Chicago, where the clock is 5 hours behind.
        let place = disk.file("card/DCIM/1.JPG", "", 1);
        std::fs::write(&place, crate::facts::tests::jpeg("2026:10:31 21:00:07")).unwrap();
        disk.file("card/DCIM/1.MP4", "film", 1);
        disk.file("card/DCIM/INDEX.BIN", "", 1);
        for name in ["1.JPG", "1.MP4"] {
            let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(facts::days([2026, 11, 1]) as u64 * 86_400 + 2 * 3600);
            File::options().write(true).open(disk.0.join("card/DCIM").join(name)).unwrap().set_modified(time).unwrap();
        }
        let found = look(&disk.0.join("card"), &Known::default(), &AtomicBool::new(false)).unwrap();
        let days: Vec<_> = found.items.iter().map(|item| facts::date(item.taken)).collect();
        assert_eq!(days, [[2026, 10, 31]; 2]);
        assert_eq!(found.others, [("BIN".to_owned(), 1)].into());
    }

    /// `LATENT_CARD=FOLDER cargo test --release --lib copy_a_real_card -- --ignored --nocapture`
    #[test]
    #[ignore = "copies real files"]
    fn copy_a_real_card() {
        let disk = Disk::new("real");
        let start = std::time::Instant::now();
        let card = PathBuf::from(std::env::var("LATENT_CARD").unwrap());
        let found = look(&card, &Known::default(), &AtomicBool::new(false)).unwrap();
        let looked = start.elapsed();
        let mut job = disk.job(found.items);
        job.from = card;
        let failed = run(&job);
        let bytes: u64 = job.items.iter().map(|item| item.size).sum();
        println!("{} files, {} MB: looked in {looked:.1?}, copied in {:.1?}", job.items.len(), bytes / 1_000_000, start.elapsed() - looked);
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn names_of_folders_work_everywhere() {
        assert_eq!(clean("  Halloween: \"Brussels\" / 2  "), "Halloween Brussels 2");
        assert_eq!(clean("..."), "");
        assert_eq!(folder_of(0, ""), Path::new("1970").join("1970-01-01"));
    }
}
