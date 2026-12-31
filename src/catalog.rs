//! The library: which folders belong to it, and an index of all photos in them.
//!
//! The index is only a copy. Edits, stars, keywords and albums are in the files next to the photos, see
//! `library.rs`, and where the photos are is on the disk. So it may be deleted at any time, and is made
//! again by looking through the folders. Only the list of folders and the names of albums without photos
//! are kept nowhere else.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::Metadata,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    facts,
    folder::{self, is_photo, natural_order},
    ingest::Known,
    library::{self, Flag, Kind, Labels, Lock, Mark, Summary},
    versions,
};

/// Raise this when the index has something new in it. Another one is made again.
const VERSION: u32 = 1;

/// Reading more photos at once only makes a hard drive seek more.
pub const READERS: usize = 4;

/// How many photos to look for before saying that a folder has moved.
const SAMPLES: usize = 40;

/// What nobody else knows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folders: Vec<PathBuf>,
    pub albums: BTreeSet<String>,
}

/// A photo as it was when the folder was looked through.
#[derive(Clone, Debug, PartialEq)]
struct Photo {
    name: Box<str>,
    size: u64,
    /// In milliseconds since the start of 1970.
    changed: i64,
    /// The same for the file with the edits. 0 without one, and [`UNKNOWN`] to read it again.
    edits_changed: i64,
    /// In seconds since the start of 1970. When the file was changed if the camera didn't say.
    taken: i64,
    camera: Arc<str>,
    lens: Arc<str>,
    summary: Summary,
    labels: Arc<Labels>,
    /// It is only in someone's cloud and nothing was read, because that would have downloaded it.
    is_away: bool,
}

const UNKNOWN: i64 = -1;

impl Photo {
    /// Whether it belongs to this place, if it is in the folder.
    fn is_in(&self, place: &Place) -> bool {
        match place {
            Place::All | Place::Folder(_) => true,
            Place::Album(name) => self.labels.albums.contains(name),
            Place::Keyword(name) => self.labels.keywords.contains(name),
            Place::Time(year, month) => {
                let [y, m, _] = facts::date(self.taken);
                y == *year && month.is_none_or(|month| m == month)
            }
        }
    }
}

/// The photos right in one folder, by name.
#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    path: PathBuf,
    photos: Vec<Photo>,
}

/// Which photos to show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Place {
    #[default]
    All,
    /// With everything in it.
    Folder(PathBuf),
    Album(String),
    Keyword(String),
    /// And a month, from 1.
    Time(i64, Option<i64>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Order {
    #[default]
    Newest,
    Oldest,
    Name,
    /// Those with the most stars first.
    Rated,
}

impl Order {
    pub const ALL: [(Self, &str); 4] = [
        (Self::Newest, "Newest first"),
        (Self::Oldest, "Oldest first"),
        (Self::Name, "By name"),
        (Self::Rated, "Best rated first"),
    ];
}

/// What the sidebar shows.
#[derive(Debug, Default, PartialEq)]
pub struct Overview {
    pub total: usize,
    /// The newest first, with their months.
    pub years: Vec<(i64, usize, Vec<(i64, usize)>)>,
    pub albums: Vec<(String, usize)>,
    pub keywords: Vec<(String, usize)>,
    pub folders: Vec<Branch>,
}

/// A folder of the library or one in it that has photos somewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub path: PathBuf,
    pub depth: usize,
    /// With those further down.
    pub count: usize,
    pub has_more: bool,
    pub is_away: bool,
}

#[derive(Default)]
pub struct Catalog {
    /// `None` keeps nothing, for tests.
    home: Option<PathBuf>,
    settings: Settings,
    /// Why the settings couldn't be read. Until they can be, nobody knows them, so they are not written.
    unread: Option<String>,
    folders: BTreeMap<PathBuf, Arc<Folder>>,
    /// Folders of the library that aren't connected.
    away: HashSet<PathBuf>,
    /// Saved since the last scan began, which may have read them before that.
    touched: HashSet<PathBuf>,
    /// Versions that were made or deleted since then.
    added: HashSet<PathBuf>,
    removed: HashSet<PathBuf>,
    changes: u64,
}

/// What happened in the background.
pub enum News {
    /// Which folders of the library aren't there.
    Away(HashSet<PathBuf>),
    Found(Arc<Folder>),
    /// Folders without photos, or that were deleted.
    Gone(Vec<PathBuf>),
    Done,
}

/// Looks through the folders without holding up the window.
pub struct Scan {
    roots: Vec<PathBuf>,
    known: HashMap<PathBuf, Arc<Folder>>,
}

impl Catalog {
    /// What can't be read is made again.
    pub fn load(home: Option<PathBuf>) -> Self {
        let (settings, unread) = match home.as_deref().map(read_settings) {
            None => Default::default(),
            Some(Ok(settings)) => (settings, None),
            Some(Err(e)) => (Settings::default(), Some(format!("{e:#}"))),
        };
        let index = home.as_ref().and_then(|home| std::fs::read(home.join("index.json")).ok());
        let mut folders = index.and_then(|index| unpack(&index)).unwrap_or_default();
        folders.retain(|path, _| settings.folders.iter().any(|root| path.starts_with(root)));
        Self { home, settings, unread, folders, ..Default::default() }
    }

    /// Why there is nothing in the library, if it isn't empty.
    pub fn problem(&self) -> Option<&str> {
        self.unread.as_deref()
    }

    /// Grows whenever something is different.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.settings.folders
    }

    pub fn is_empty(&self) -> bool {
        self.settings.folders.is_empty()
    }

    pub fn is_away(&self, path: &Path) -> bool {
        self.away.iter().any(|root| path.starts_with(root))
    }

    /// Whether changes to this photo belong in the index.
    pub fn has(&self, photo: &Path) -> bool {
        self.settings.folders.iter().any(|root| photo.starts_with(root))
    }

    /// Another window may have changed them, too.
    fn change(&mut self, change: impl FnOnce(&mut Settings)) -> Result<()> {
        self.changes += 1;
        let Some(home) = &self.home else {
            change(&mut self.settings);
            return Ok(());
        };
        let _lock = Lock::new()?;
        let mut settings = match read_settings(home) {
            // Those that were read before are as good.
            Err(e) if self.unread.is_none() && e.is::<serde_json::Error>() => self.settings.clone(),
            settings => settings?,
        };
        change(&mut settings);
        std::fs::create_dir_all(home)?;
        library::replace_file(&home.join("library.json"), &serde_json::to_vec_pretty(&settings)?)?;
        (self.settings, self.unread) = (settings, None);
        Ok(())
    }

    /// Photos stay where they are.
    pub fn add(&mut self, folder: &Path) -> Result<()> {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let new = real(folder);
        if self.settings.folders.iter().any(|root| new.starts_with(real(root))) {
            bail!("{} is in the library already", folder::name(folder));
        }
        let inside: Vec<_> = self.settings.folders.iter().filter(|root| real(root).starts_with(&new)).cloned().collect();
        self.change(|settings| {
            settings.folders.retain(|root| !inside.contains(root));
            settings.folders.push(folder.to_owned());
        })
    }

    /// Only from the list. The files stay as they are.
    pub fn remove(&mut self, root: &Path) -> Result<()> {
        self.change(|settings| settings.folders.retain(|other| other != root))?;
        self.away.remove(root);
        let roots = &self.settings.folders;
        self.folders.retain(|path, _| roots.iter().any(|root| path.starts_with(root)));
        Ok(())
    }

    /// Of some photos in `root`, how many are at the same place in `other`, and how many were looked for.
    pub fn compare(&self, root: &Path, other: &Path) -> (usize, usize) {
        let photos: Vec<_> = self.in_folder(root).flat_map(|folder| folder.photos.iter().map(move |photo| (folder, photo))).collect();
        let step = photos.len().div_ceil(SAMPLES).max(1);
        let some: Vec<_> = photos.into_iter().step_by(step).collect();
        let is_there = |(folder, photo): &&(&Folder, &Photo)| {
            let place = folder.path.strip_prefix(root).map(|inside| versions::file(&other.join(inside).join(&*photo.name)).into_owned());
            place.and_then(|place| Ok(place.metadata())).is_ok_and(|about| about.is_ok_and(|about| about.len() == photo.size))
        };
        (some.iter().filter(is_there).count(), some.len())
    }

    /// A folder of the library is somewhere else now, for example under another drive letter.
    pub fn move_to(&mut self, root: &Path, other: &Path) -> Result<()> {
        if self.settings.folders.iter().any(|folder| folder != root && (other.starts_with(folder) || folder.starts_with(other))) {
            bail!("{} is in the library already", folder::name(other));
        }
        self.change(|settings| {
            settings.folders.iter_mut().filter(|folder| *folder == root).for_each(|folder| *folder = other.to_owned());
        })?;
        self.away.remove(root);
        let (moved, others) = std::mem::take(&mut self.folders).into_iter().partition(|(path, _)| path.starts_with(root));
        self.folders = others;
        let moved: BTreeMap<PathBuf, Arc<Folder>> = moved;
        for (path, folder) in moved {
            let path = join(other, path.strip_prefix(root).expect("just checked"));
            self.folders.insert(path.clone(), Arc::new(Folder { path, photos: folder.photos.clone() }));
        }
        Ok(())
    }

    /// Without photos it is only a name in this library.
    pub fn new_album(&mut self, name: &str) -> Result<()> {
        self.change(|settings| _ = settings.albums.insert(name.to_owned()))
    }

    /// Only the name. Its photos have to be changed as well.
    pub fn forget_album(&mut self, name: &str) -> Result<()> {
        self.change(|settings| _ = settings.albums.remove(name))
    }

    /// Something was saved for a photo.
    pub fn saved(&mut self, photo: &Path, summary: Summary, labels: Labels) {
        self.touched.insert(photo.to_owned());
        let Some((folder, name)) = photo.parent().zip(photo.file_name().and_then(|name| name.to_str())) else { return };
        let Some(folder) = self.folders.get_mut(folder) else { return };
        let Ok(i) = folder.photos.binary_search_by(|photo| (*photo.name).cmp(name)) else { return };
        let old = &folder.photos[i];
        if old.summary != summary || *old.labels != labels {
            let photo = &mut Arc::make_mut(folder).photos[i];
            (photo.summary, photo.labels, photo.edits_changed) = (summary, Arc::new(labels), UNKNOWN);
            self.changes += 1;
        }
    }

    /// A new version of one of its photos, with everything that is known about that.
    pub fn add_version(&mut self, photo: &Path, version: &Path) {
        self.touched.insert(version.to_owned());
        self.removed.remove(version);
        self.added.insert(version.to_owned());
        let names = [photo, version].map(|path| path.file_name().and_then(|name| name.to_str()));
        let ([Some(name), Some(new)], Some(folder)) = (names, photo.parent()) else { return };
        let Some(folder) = self.folders.get_mut(folder) else { return };
        let place = |name: &str| folder.photos.binary_search_by(|photo| (*photo.name).cmp(name));
        if let (Ok(i), Err(to)) = (place(name), place(new)) {
            let photo = Photo { name: new.into(), edits_changed: UNKNOWN, ..folder.photos[i].clone() };
            Arc::make_mut(folder).photos.insert(to, photo);
            self.changes += 1;
        }
    }

    pub fn remove_version(&mut self, version: &Path) {
        self.added.remove(version);
        self.removed.insert(version.to_owned());
        let Some((folder, name)) = version.parent().zip(version.file_name().and_then(|name| name.to_str())) else { return };
        let Some(folder) = self.folders.get_mut(folder) else { return };
        if let Ok(i) = folder.photos.binary_search_by(|photo| (*photo.name).cmp(name)) {
            Arc::make_mut(folder).photos.remove(i);
            self.changes += 1;
        }
    }

    /// What to do in the background with [`Scan::run`].
    pub fn scan(&mut self) -> Scan {
        self.touched.clear();
        self.added.clear();
        self.removed.clear();
        let known = self.folders.iter().map(|(path, folder)| (path.clone(), folder.clone())).collect();
        Scan { roots: self.settings.folders.clone(), known }
    }

    /// Whether [`Catalog::find`] may find something else in this place after `news`. Ask before
    /// [`Catalog::receive`].
    pub fn concerns(&self, news: &News, place: &Place, text: &str) -> bool {
        let is_in = |folder: &Folder| match place {
            _ if !text.trim().is_empty() => true,
            Place::Folder(path) => folder.path.starts_with(path),
            _ => folder.photos.iter().any(|photo| photo.is_in(place)),
        };
        let was_in = |path: &PathBuf| self.folders.get(path).is_some_and(|folder| is_in(folder));
        match news {
            News::Found(folder) => is_in(folder) || was_in(&folder.path),
            News::Gone(folders) => folders.iter().any(was_in),
            News::Away(_) | News::Done => false,
        }
    }

    /// Returns whether the scan is over.
    pub fn receive(&mut self, news: News) -> bool {
        match news {
            News::Away(away) => {
                self.changes += u64::from(self.away != away);
                self.away = away;
            }
            News::Found(mut folder) => {
                if !self.has(&folder.path) {
                    return false; // taken out in the meantime
                }
                // The scan may have looked before a version was made or deleted.
                if folder.photos.iter().any(|photo| self.removed.contains(&folder.path.join(&*photo.name))) {
                    let Folder { path, photos } = Arc::make_mut(&mut folder);
                    photos.retain(|photo| !self.removed.contains(&path.join(&*photo.name)));
                }
                if let Some(old) = self.folders.get(&folder.path) {
                    for photo in &old.photos {
                        let path = folder.path.join(&*photo.name);
                        if !self.touched.contains(&path) {
                            continue;
                        }
                        match folder.photos.binary_search_by(|new| new.name.cmp(&photo.name)) {
                            Ok(i) => {
                                let new = &mut Arc::make_mut(&mut folder).photos[i];
                                (new.summary, new.labels, new.edits_changed) = (photo.summary, photo.labels.clone(), UNKNOWN);
                            }
                            Err(i) if self.added.contains(&path) => Arc::make_mut(&mut folder).photos.insert(i, photo.clone()),
                            Err(_) => {}
                        }
                    }
                }
                self.folders.insert(folder.path.clone(), folder);
                self.changes += 1;
            }
            News::Gone(folders) => {
                self.changes += u64::from(!folders.is_empty());
                folders.iter().for_each(|path| _ = self.folders.remove(path));
            }
            News::Done => {
                return true;
            }
        }
        false
    }

    /// So that the next start is quick.
    pub fn save_index(&self) -> Result<()> {
        if let Some(home) = &self.home
            && self.unread.is_none()
            && !(self.folders.is_empty() && !home.join("index.json").exists())
        {
            std::fs::create_dir_all(home)?;
            library::replace_quickly(&home.join("index.json"), &pack(&self.folders)?)?;
        }
        Ok(())
    }

    fn in_folder<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a Folder> {
        let from = self.folders.range(path.to_owned()..);
        from.take_while(move |(other, _)| other.starts_with(path)).map(|(_, folder)| &**folder)
    }

    /// The photos of a place that have all words of `text` somewhere: in the name, the folder, the camera,
    /// the lens, the keywords, the albums or the date.
    pub fn find(&self, place: &Place, text: &str, order: Order) -> Vec<(PathBuf, Summary)> {
        let text = text.to_lowercase();
        let words: Vec<&str> = text.split_whitespace().take(64).collect();
        let hits = |text: &str| {
            let text = text.to_lowercase();
            words.iter().zip(0..).filter(|(word, _)| text.contains(**word)).fold(0u64, |all, (_, i)| all | 1 << i)
        };
        let all = (0..words.len()).fold(0u64, |all, i| all | 1 << i);
        // Nobody who types a 1 wants all photos of October.
        let long = words.iter().zip(0..).filter(|(word, _)| word.len() > 2).fold(0u64, |all, (_, i)| all | 1 << i);
        // The same few texts come again and again.
        let mut names: HashMap<*const u8, u64> = HashMap::new();
        let mut labels: HashMap<*const Labels, u64> = HashMap::new();
        let mut days: HashMap<i64, u64> = HashMap::new();
        let mut found: Vec<(&Folder, &Photo)> = Vec::new();
        let folders: Box<dyn Iterator<Item = &Folder>> = match place {
            Place::Folder(path) => Box::new(self.in_folder(path)),
            _ => Box::new(self.folders.values().map(|folder| &**folder)),
        };
        for folder in folders {
            let here = if all == 0 { 0 } else { hits(&self.place_name(&folder.path)) };
            for photo in &folder.photos {
                let is_here = photo.is_in(place);
                let mut fits = || {
                    let mut hit = here;
                    for name in [&photo.camera, &photo.lens] {
                        hit |= *names.entry(name.as_ptr()).or_insert_with(|| hits(name));
                    }
                    hit |= *labels.entry(Arc::as_ptr(&photo.labels)).or_insert_with(|| {
                        photo.labels.keywords.iter().chain(&photo.labels.albums).fold(0, |all, name| all | hits(name))
                    });
                    hit |= *days.entry(photo.taken.div_euclid(24 * 60 * 60)).or_insert_with(|| hits(&date_words(photo.taken)) & long);
                    hit == all || hit | hits(&photo.name) == all
                };
                if is_here && (all == 0 || fits()) {
                    found.push((folder, photo));
                }
            }
        }
        let by_name = |a: &(&Folder, &Photo), b: &(&Folder, &Photo)| {
            natural_order(&a.1.name, &b.1.name).then_with(|| a.0.path.cmp(&b.0.path))
        };
        let newest = |a: &(&Folder, &Photo), b: &(&Folder, &Photo)| b.1.taken.cmp(&a.1.taken).then_with(|| by_name(b, a));
        let stars = |photo: &(&Folder, &Photo)| std::cmp::Reverse(photo.1.summary.mark.rating);
        match order {
            Order::Newest => found.par_sort_by(newest),
            Order::Rated => found.par_sort_by(|a, b| stars(a).cmp(&stars(b)).then_with(|| newest(a, b))),
            Order::Oldest => found.par_sort_by(|a, b| a.1.taken.cmp(&b.1.taken).then_with(|| by_name(a, b))),
            Order::Name => found.par_sort_by(by_name),
        }
        found.into_iter().map(|(folder, photo)| (join(&folder.path, Path::new(&*photo.name)), photo.summary)).collect()
    }

    /// A folder the way people know it: from the one of the library on.
    fn place_name(&self, path: &Path) -> String {
        let root = self.settings.folders.iter().find(|root| path.starts_with(root));
        let from = root.and_then(|root| root.parent()).unwrap_or(Path::new(""));
        path.strip_prefix(from).unwrap_or(path).to_string_lossy().into_owned()
    }

    /// The keywords and albums of a photo, also of one that isn't connected.
    pub fn labels(&self, photo: &Path) -> Option<&Labels> {
        let folder = self.folders.get(photo.parent()?)?;
        let name = photo.file_name()?.to_str()?;
        let i = folder.photos.binary_search_by(|photo| (*photo.name).cmp(name)).ok()?;
        Some(&folder.photos[i].labels)
    }

    /// To recognize photos that are on a card and were copied before. Without those in `card`.
    pub fn known(&self, card: &Path) -> Known {
        let mut known = Known::default();
        for folder in self.folders.values().filter(|folder| !folder.path.starts_with(card)) {
            known.add(&folder.path, folder.photos.iter().map(|photo| (photo.name.clone(), photo.size, photo.taken)));
        }
        known
    }

    pub fn overview(&self) -> Overview {
        let mut months: BTreeMap<(i64, i64), usize> = BTreeMap::new();
        let mut labels: HashMap<*const Labels, (&Labels, usize)> = HashMap::new();
        let mut counts: BTreeMap<&Path, usize> = self.settings.folders.iter().map(|root| (root.as_path(), 0)).collect();
        let mut total = 0;
        for folder in self.folders.values() {
            for photo in &folder.photos {
                let [year, month, _] = facts::date(photo.taken);
                *months.entry((year, month)).or_default() += 1;
                labels.entry(Arc::as_ptr(&photo.labels)).or_insert((&photo.labels, 0)).1 += 1;
            }
            total += folder.photos.len();
            let Some(root) = self.settings.folders.iter().find(|root| folder.path.starts_with(root)) else { continue };
            for path in folder.path.ancestors().take_while(|path| path.starts_with(root)) {
                *counts.entry(path).or_default() += folder.photos.len();
            }
        }
        let mut years: Vec<(i64, usize, Vec<(i64, usize)>)> = Vec::new();
        for ((year, month), count) in months.into_iter().rev() {
            match years.last_mut() {
                Some(last) if last.0 == year => {
                    last.1 += count;
                    last.2.push((month, count));
                }
                _ => years.push((year, count, vec![(month, count)])),
            }
        }
        let mut named = [Kind::Album, Kind::Keyword].map(|kind| {
            let mut all: BTreeMap<&str, usize> = BTreeMap::new();
            for (labels, count) in labels.values() {
                let names = if kind == Kind::Album { &labels.albums } else { &labels.keywords };
                names.iter().for_each(|name| *all.entry(name).or_default() += count);
            }
            if kind == Kind::Album {
                self.settings.albums.iter().for_each(|name| _ = all.entry(name).or_default());
            }
            let mut all: Vec<_> = all.into_iter().map(|(name, count)| (name.to_owned(), count)).collect();
            all.sort_by(|a, b| natural_order(&a.0, &b.0));
            all
        });
        let mut folders: Vec<Branch> = Vec::new();
        for (path, count) in counts {
            let Some(root) = self.settings.folders.iter().find(|root| path.starts_with(root)) else { continue };
            let depth = path.strip_prefix(root).map_or(0, |inside| inside.components().count());
            if let Some(last) = folders.last_mut() {
                last.has_more = path.starts_with(&last.path);
            }
            let is_away = self.away.contains(root);
            folders.push(Branch { path: path.to_owned(), depth, count, has_more: false, is_away });
        }
        Overview { total, years, albums: std::mem::take(&mut named[0]), keywords: std::mem::take(&mut named[1]), folders }
    }
}

/// Paths from the disk have the separators of the system, and an empty end would add another one.
fn join(folder: &Path, inside: &Path) -> PathBuf {
    if inside.as_os_str().is_empty() { folder.to_owned() } else { folder.join(inside) }
}

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

/// Of a month from 1.
pub fn month_name(month: i64) -> &'static str {
    usize::try_from(month - 1).ok().and_then(|i| MONTHS.get(i)).copied().unwrap_or("")
}

fn date_words(taken: i64) -> String {
    let [year, month, day] = facts::date(taken);
    format!("{year}-{month:02}-{day:02} {}", month_name(month))
}

/// Only without a file they are empty.
fn read_settings(home: &Path) -> Result<Settings> {
    let file = home.join("library.json");
    match std::fs::read(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Settings::default()),
        text => serde_json::from_slice(&text.with_context(|| format!("Can’t read {}", file.display()))?)
            .with_context(|| format!("The list of the library’s folders is damaged: {}", file.display())),
    }
}

/// Numbers instead of texts that come often.
#[derive(Serialize, Deserialize)]
struct Packed {
    version: u32,
    names: Vec<Arc<str>>,
    labels: Vec<Arc<Labels>>,
    folders: Vec<(PathBuf, Vec<PackedPhoto>)>,
}

/// Name, size, changed, edits changed, taken, camera, lens, summary and labels.
type PackedPhoto = (Box<str>, u64, i64, i64, i64, u32, u32, u8, u32);

/// 3 bits for the stars, 2 for the flag.
fn pack_summary(summary: Summary, is_away: bool) -> u8 {
    let flag = match summary.mark.flag {
        Flag::None => 0,
        Flag::Pick => 1,
        Flag::Reject => 2,
    };
    let marks = summary.mark.rating.min(5) | flag << 3;
    marks | u8::from(summary.edited) << 5 | u8::from(summary.unsure) << 6 | u8::from(is_away) << 7
}

fn unpack_summary(bits: u8) -> (Summary, bool) {
    let flag = match bits >> 3 & 3 {
        1 => Flag::Pick,
        2 => Flag::Reject,
        _ => Flag::None,
    };
    let mark = Mark { rating: (bits & 7).min(5), flag };
    (Summary { mark, edited: bits & 32 != 0, unsure: bits & 64 != 0 }, bits & 128 != 0)
}

fn pack(folders: &BTreeMap<PathBuf, Arc<Folder>>) -> Result<Vec<u8>> {
    let mut packed = Packed { version: VERSION, names: Vec::new(), labels: Vec::new(), folders: Vec::new() };
    let mut names: HashMap<Arc<str>, u32> = HashMap::new();
    let mut labels: HashMap<Arc<Labels>, u32> = HashMap::new();
    for (path, folder) in folders {
        let photos = folder.photos.iter().map(|photo| {
            let mut name = |name: &Arc<str>| {
                *names.entry(name.clone()).or_insert_with(|| {
                    packed.names.push(name.clone());
                    packed.names.len() as u32 - 1
                })
            };
            let (camera, lens) = (name(&photo.camera), name(&photo.lens));
            let labels = *labels.entry(photo.labels.clone()).or_insert_with(|| {
                packed.labels.push(photo.labels.clone());
                packed.labels.len() as u32 - 1
            });
            let summary = pack_summary(photo.summary, photo.is_away);
            (photo.name.clone(), photo.size, photo.changed, photo.edits_changed, photo.taken, camera, lens, summary, labels)
        });
        let photos = photos.collect();
        packed.folders.push((path.clone(), photos));
    }
    Ok(serde_json::to_vec(&packed)?)
}

fn unpack(text: &[u8]) -> Option<BTreeMap<PathBuf, Arc<Folder>>> {
    let packed: Packed = serde_json::from_slice(text).ok().filter(|packed: &Packed| packed.version == VERSION)?;
    let photo = |photo: PackedPhoto| {
        let (name, size, changed, edits_changed, taken, camera, lens, summary, labels) = photo;
        let (summary, is_away) = unpack_summary(summary);
        let [camera, lens] = [camera, lens].map(|i| packed.names.get(i as usize).cloned());
        let labels = packed.labels.get(labels as usize)?.clone();
        Some(Photo { name, size, changed, edits_changed, taken, camera: camera?, lens: lens?, summary, labels, is_away })
    };
    let folder = |(path, photos): (PathBuf, Vec<PackedPhoto>)| {
        let photos = photos.into_iter().map(photo).collect::<Option<Vec<_>>>()?;
        photos.is_sorted_by(|a, b| a.name < b.name).then(|| (path.clone(), Arc::new(Folder { path, photos })))
    };
    packed.folders.into_iter().map(folder).collect()
}

/// Every text once.
#[derive(Default)]
struct Texts {
    names: HashSet<Arc<str>>,
    labels: HashSet<Arc<Labels>>,
}

impl Texts {
    fn name(&mut self, name: &str) -> Arc<str> {
        if let Some(known) = self.names.get(name) {
            return known.clone();
        }
        let new: Arc<str> = name.into();
        self.names.insert(new.clone());
        new
    }

    fn labels(&mut self, labels: Labels) -> Arc<Labels> {
        if let Some(known) = self.labels.get(&labels) {
            return known.clone();
        }
        let new = Arc::new(labels);
        self.labels.insert(new.clone());
        new
    }
}

fn milliseconds(about: &Metadata) -> i64 {
    let since = about.modified().ok().and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
    since.map_or(0, |since| since.as_millis() as i64)
}

/// When a photo was taken, or else when its file was changed.
pub fn taken(photo: &Path) -> i64 {
    let about = std::fs::metadata(photo).ok();
    let is_away = about.as_ref().is_some_and(is_in_the_cloud);
    let written = if is_away { None } else { facts::read(photo).taken };
    written.unwrap_or_else(|| about.map_or(0, |about| milliseconds(&about).div_euclid(1000)))
}

/// Reading it would download it first.
fn is_in_the_cloud(about: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const RECALL_ON_OPEN: u32 = 0x4_0000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
        about.file_attributes() & (RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const DATALESS: u32 = 0x4000_0000;
        about.st_flags() & DATALESS != 0
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = about;
        false
    }
}

/// Folders that belong to the system or to other programs.
fn is_skipped(name: &str) -> bool {
    let others = ["$RECYCLE.BIN", "System Volume Information", "@eaDir", "node_modules"];
    let packages = [".photoslibrary", ".lrdata", ".app"];
    name.starts_with('.') || others.contains(&name) || packages.iter().any(|end| name.to_lowercase().ends_with(end))
}

/// A file as its folder lists it.
struct Listed {
    name: String,
    about: Metadata,
    edits_changed: i64,
}

/// Photos and folders in a folder. An error also if only a part of it could be listed.
fn list(path: &Path) -> std::io::Result<(Vec<Listed>, Vec<PathBuf>)> {
    let (mut photos, mut folders, mut edits) = (Vec::new(), Vec::new(), HashMap::new());
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        // Names that aren't text can't be kept in the index.
        let Ok(name) = entry.file_name().into_string() else { continue };
        let kind = entry.file_type()?;
        // Links could lead around in circles.
        if kind.is_dir() {
            if !is_skipped(&name) {
                folders.push(entry.path());
            }
        } else if let Some(photo) = name.strip_suffix(".latent") {
            if let Ok(about) = entry.metadata() {
                edits.insert(photo.to_owned(), milliseconds(&about));
            }
        } else if kind.is_file()
            && !name.starts_with("._") // what a Mac leaves on foreign drives
            && is_photo(Path::new(&name))
            && let Ok(about) = entry.metadata()
        {
            photos.push(Listed { name, about, edits_changed: 0 });
        }
    }
    let versions: Vec<&String> = edits.keys().filter(|name| versions::number(Path::new(name)).is_some()).collect();
    let versions: Vec<Listed> = if versions.is_empty() { Vec::new() } else {
        let photos: HashMap<&Path, &Listed> = photos.iter().map(|photo| (Path::new(&photo.name), photo)).collect();
        let version = |name: &String| {
            let photo = photos.get(&*versions::file(Path::new(name)))?;
            Some(Listed { name: name.clone(), about: photo.about.clone(), edits_changed: 0 })
        };
        versions.into_iter().filter_map(version).collect()
    };
    photos.extend(versions);
    for photo in &mut photos {
        photo.edits_changed = edits.get(&photo.name).copied().unwrap_or(0);
    }
    photos.sort_by(|a, b| a.name.cmp(&b.name));
    folders.sort();
    Ok((photos, folders))
}

impl Scan {
    /// Until everything is looked through, or `stop`.
    pub fn run(self, stop: &AtomicBool, tell: &dyn Fn(News)) {
        let away: HashSet<_> = self.roots.iter().filter(|root| !root.is_dir()).cloned().collect();
        tell(News::Away(away.clone()));
        let mut texts = Texts::default();
        for photo in self.known.values().flat_map(|folder| &folder.photos) {
            texts.names.insert(photo.camera.clone());
            texts.names.insert(photo.lens.clone());
            texts.labels.insert(photo.labels.clone());
        }
        let readers = rayon::ThreadPoolBuilder::new().num_threads(READERS).build();
        for root in self.roots.iter().filter(|root| !away.contains(*root)) {
            let mut seen = HashSet::new();
            // Nobody knows what is in these now.
            let mut unread: Vec<PathBuf> = Vec::new();
            let mut next = vec![root.clone()];
            while let Some(path) = next.pop() {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let Ok((photos, folders)) = list(&path) else {
                    unread.push(path);
                    continue;
                };
                next.extend(folders.into_iter().rev());
                if photos.is_empty() {
                    continue;
                }
                let known = self.known.get(&path);
                let work = || photos.par_iter().map(|listed| look(&path, listed, known)).collect::<Vec<_>>();
                let photos: Vec<_> = match &readers {
                    Ok(readers) => readers.install(work),
                    Err(_) => work(),
                };
                let photos = photos.into_iter().map(|seen| seen.photo(&mut texts)).collect();
                let folder = Folder { path: path.clone(), photos };
                if known.is_none_or(|known| **known != folder) {
                    tell(News::Found(Arc::new(folder)));
                }
                seen.insert(path);
            }
            // If the drive was unplugged in between, everything seems to be gone.
            if root.is_dir() {
                let is_gone = |path: &&PathBuf| {
                    path.starts_with(root) && !seen.contains(*path) && !unread.iter().any(|unread| path.starts_with(unread))
                };
                tell(News::Gone(self.known.keys().filter(is_gone).cloned().collect()));
            }
        }
        tell(News::Done);
    }
}

/// A photo before its texts are shared with others.
enum Seen {
    Same(Photo),
    New(Box<Photo>, facts::Facts, Labels),
}

impl Seen {
    fn photo(self, texts: &mut Texts) -> Photo {
        match self {
            Self::Same(photo) => photo,
            Self::New(photo, facts, labels) => {
                let (camera, lens) = (texts.name(&facts.camera), texts.name(&facts.lens));
                Photo { camera, lens, labels: texts.labels(labels), ..*photo }
            }
        }
    }
}

fn look(folder: &Path, listed: &Listed, known: Option<&Arc<Folder>>) -> Seen {
    let (size, changed) = (listed.about.len(), milliseconds(&listed.about));
    let is_away = is_in_the_cloud(&listed.about);
    let old = known.and_then(|known| {
        let i = known.photos.binary_search_by(|photo| (*photo.name).cmp(&listed.name)).ok()?;
        Some(&known.photos[i])
    });
    let is_same = |old: &&Photo| (old.size, old.changed) == (size, changed) && (!old.is_away || is_away);
    let old = old.filter(is_same);
    if let Some(old) = old
        && old.edits_changed == listed.edits_changed
    {
        return Seen::Same(old.clone());
    }
    let path = folder.join(&listed.name);
    let (summary, labels) = match (listed.edits_changed, old) {
        (0, _) => Default::default(),
        // Without what is damaged, but with what was there before.
        (_, old) => library::about(&path)
            .unwrap_or_else(|_| old.map(|old| (old.summary, (*old.labels).clone())).unwrap_or_default()),
    };
    let (facts, taken) = match old {
        Some(old) => (facts::Facts { taken: None, camera: old.camera.to_string(), lens: old.lens.to_string() }, old.taken),
        None => {
            let facts = if is_away { Default::default() } else { facts::read(&path) };
            let taken = facts.taken.unwrap_or(changed.div_euclid(1000));
            (facts, taken)
        }
    };
    let photo = Photo {
        name: listed.name.as_str().into(),
        size,
        changed,
        edits_changed: listed.edits_changed,
        taken,
        camera: "".into(),
        lens: "".into(),
        summary,
        labels: Arc::default(),
        is_away,
    };
    Seen::New(Box::new(photo), facts, labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Change, Library, Relabel};
    use std::{cell::RefCell, time::Instant};

    struct Disk(PathBuf);

    impl Disk {
        fn new(name: &str) -> Self {
            // Without digits, because tests search for some and the name of the folder counts.
            let process: String = std::process::id().to_string().bytes().map(|digit| (digit - b'0' + b'a') as char).collect();
            let path = std::env::temp_dir().join(format!("latent-catalog-{name}-{process}"));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// A JPEG that says when it was taken.
        fn photo(&self, place: &str, taken: &str) -> PathBuf {
            let path = self.0.join(place);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, facts::tests::jpeg(taken)).unwrap();
            path
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Returns how many folders were new or different.
    fn scan(catalog: &mut Catalog) -> usize {
        let news = RefCell::new(Vec::new());
        catalog.scan().run(&AtomicBool::new(false), &|one| news.borrow_mut().push(one));
        let news = news.into_inner();
        let count = news.iter().filter(|one| matches!(one, News::Found(_))).count();
        let ends: Vec<bool> = news.into_iter().map(|one| catalog.receive(one)).collect();
        assert_eq!(ends.iter().filter(|end| **end).count(), 1);
        count
    }

    fn names(catalog: &Catalog, place: Place, text: &str) -> Vec<String> {
        catalog.find(&place, text, Order::Oldest).iter().map(|(path, _)| folder::name(path)).collect()
    }

    /// Like the window does it.
    fn tell(library: &Library, catalog: &mut Catalog) {
        for (path, (summary, labels)) in library.news() {
            catalog.saved(&path, summary, labels);
        }
    }

    #[test]
    fn news_about_other_places_are_recognized() {
        let disk = Disk::new("concerns");
        let photo = disk.photo("a/DSC1.jpg", "2026:10:31 18:00:00");
        disk.photo("b/DSC2.jpg", "2025:10:31 18:00:00");
        Library::default().label(&[photo], &Relabel::add(Kind::Album, "Best")).unwrap();
        let mut catalog = Catalog::default();
        catalog.add(&disk.0).unwrap();
        let places = [
            Place::All,
            Place::Folder(disk.0.join("a")),
            Place::Album("Best".into()),
            Place::Time(2026, None),
            Place::Time(2025, Some(10)),
        ];
        let news = RefCell::new(Vec::new());
        catalog.scan().run(&AtomicBool::new(false), &|one| news.borrow_mut().push(one));
        let gone = ["a", "b"].map(|name| News::Gone(vec![disk.0.join(name)]));
        let mut concerned = 0;
        for one in news.into_inner().into_iter().chain(gone) {
            let before = places.each_ref().map(|place| catalog.find(place, "", Order::Name));
            let concerns = places.each_ref().map(|place| catalog.concerns(&one, place, ""));
            catalog.receive(one);
            let after = places.each_ref().map(|place| catalog.find(place, "", Order::Name));
            assert_eq!(concerns, std::array::from_fn(|i| before[i] != after[i]));
            concerned += concerns.iter().filter(|is| **is).count();
        }
        // The first folder is in four of them and the other in two, when they come and when they go.
        assert_eq!(concerned, 12);
    }

    #[test]
    fn folders_and_albums_survive_a_file_that_cannot_be_read() {
        let disk = Disk::new("settings");
        let (home, file) = (disk.0.join("home"), disk.0.join("home/library.json"));
        let mut catalog = Catalog::load(Some(home.clone()));
        catalog.add(&disk.0.join("photos")).unwrap();
        catalog.new_album("Best").unwrap();
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, &good[..good.len() / 2]).unwrap();

        // Nobody knows what was in there, so it stays as it is.
        let mut other = Catalog::load(Some(home.clone()));
        assert!(other.problem().is_some());
        assert!(other.new_album("New").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), good[..good.len() / 2]);
        // This one has seen it before.
        catalog.new_album("Rome").unwrap();
        let load = || Catalog::load(Some(home.clone())).settings;
        assert_eq!((load().folders.len(), load().albums.len()), (1, 2));
        // And now the other one can go on.
        other.new_album("New").unwrap();
        assert!(other.problem().is_none());
        assert_eq!((load().folders.len(), load().albums.len()), (1, 3));

        // It is there, but can't be read now.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(catalog.new_album("Paris").is_err());
    }

    #[test]
    fn versions_are_photos_of_the_library() {
        let disk = Disk::new("versions");
        let photo = disk.photo("a/DSC1.jpg", "2026:10:31 18:00:00");
        let mut library = Library::default();
        library.label(&[photo.clone()], &Relabel::add(Kind::Album, "Best")).unwrap();
        let mut catalog = Catalog::default();
        catalog.add(&disk.0).unwrap();
        scan(&mut catalog);
        let version = library.new_versions(std::slice::from_ref(&photo)).remove(0).unwrap();
        catalog.add_version(&photo, &version);
        let both = ["DSC1.jpg", "DSC1.jpg (2)"];
        assert_eq!(names(&catalog, Place::Album("Best".into()), ""), both);
        // The same comes from the disk.
        scan(&mut catalog);
        assert_eq!(names(&catalog, Place::Album("Best".into()), "2026-10-31 testcam"), both);
        assert_eq!(scan(&mut catalog), 0);
        // Two changes in the same millisecond look like one, and a fast disk can do that.
        std::thread::sleep(std::time::Duration::from_millis(2));
        library.mark(&[version.clone()], Change::Rating(5)).unwrap();
        scan(&mut catalog);
        let stars: Vec<_> = catalog.find(&Place::All, "", Order::Name).iter().map(|(_, one)| one.mark.rating).collect();
        assert_eq!(stars, [0, 5]);
        let stamp = library.stamp(&version);
        library.delete_version(&version, stamp).unwrap();
        catalog.remove_version(&version);
        assert_eq!(names(&catalog, Place::All, ""), ["DSC1.jpg"]);
        // Made or deleted while a scan is on its way that has looked already.
        let versions: Vec<_> = library.new_versions(&[photo.clone(), photo.clone()]).into_iter().map(Result::unwrap).collect();
        catalog.add_version(&photo, &versions[0]);
        let job = catalog.scan();
        let found = RefCell::new(Vec::new());
        std::fs::remove_file(library::sidecar(&versions[1])).unwrap();
        job.run(&AtomicBool::new(false), &|news| found.borrow_mut().push(news));
        catalog.remove_version(&versions[0]);
        library.new_versions(&[photo.clone()]).remove(0).unwrap();
        catalog.add_version(&photo, &versions[1]);
        found.into_inner().into_iter().for_each(|news| _ = catalog.receive(news));
        assert_eq!(names(&catalog, Place::All, ""), ["DSC1.jpg", "DSC1.jpg (3)"]);
        versions.iter().for_each(|version| std::fs::remove_file(library::sidecar(version)).unwrap());
        // A version without its photo is nothing.
        let version = library.new_versions(std::slice::from_ref(&photo)).remove(0).unwrap();
        std::fs::remove_file(&photo).unwrap();
        disk.photo("a/DSC2.jpg", "2026:10:31 18:00:00");
        scan(&mut catalog);
        assert!(library::sidecar(&version).exists());
        assert_eq!(names(&catalog, Place::All, ""), ["DSC2.jpg"]);
    }

    #[test]
    fn photos_are_found_across_folders_by_everything_that_is_known() {
        let disk = Disk::new("find");
        let hat = disk.photo("2026/Halloween/DSC2.jpg", "2026:10:31 18:00:00");
        disk.photo("2026/Halloween/DSC10.jpg", "2026:10:31 18:00:00");
        disk.photo("2025/Brussels trip/DSC1.jpg", "2025:06:01 09:00:00");
        disk.photo(".hidden/DSC7.jpg", "2025:06:01 09:00:00");
        disk.photo("2026/._DSC2.jpg", "2025:06:01 09:00:00");
        std::fs::write(disk.0.join("notes.txt"), "no photo").unwrap();
        let mut library = Library::default();
        let both = [hat.clone(), disk.0.join("2025/Brussels trip/DSC1.jpg")];
        library.mark(&both[..1], Change::Rating(4)).unwrap();
        library.label(&both, &Relabel::add(Kind::Album, "Favorites")).unwrap();
        library.label(&both[..1], &Relabel::add(Kind::Keyword, "witch hat")).unwrap();

        let mut catalog = Catalog::default();
        catalog.add(&disk.0).unwrap();
        assert_eq!(scan(&mut catalog), 2);
        assert_eq!(scan(&mut catalog), 0, "nothing is new");
        assert_eq!(names(&catalog, Place::All, ""), ["DSC1.jpg", "DSC2.jpg", "DSC10.jpg"]);
        for (text, found) in [
            ("halloween", 2),
            ("HAT", 1),
            ("brussels june", 1),
            ("2026-10-31", 2),
            ("october testcam", 2),
            ("favorites", 2),
            ("dsc10", 1),
            ("10", 1),
            ("halloween brussels", 0),
        ] {
            assert_eq!(names(&catalog, Place::All, text).len(), found, "{text}");
        }
        assert_eq!(names(&catalog, Place::Album("Favorites".into()), ""), ["DSC1.jpg", "DSC2.jpg"]);
        assert_eq!(names(&catalog, Place::Keyword("witch hat".into()), ""), ["DSC2.jpg"]);
        assert_eq!(names(&catalog, Place::Time(2026, None), ""), ["DSC2.jpg", "DSC10.jpg"]);
        assert_eq!(names(&catalog, Place::Time(2026, Some(9)), "").len(), 0);
        assert_eq!(names(&catalog, Place::Folder(disk.0.join("2025")), ""), ["DSC1.jpg"]);
        assert_eq!(catalog.find(&Place::All, "hat", Order::Name)[0].1.mark.rating, 4);
        let sorted = |order| catalog.find(&Place::All, "", order).iter().map(|(path, _)| folder::name(path)).collect::<Vec<_>>();
        assert_eq!(sorted(Order::Newest), ["DSC10.jpg", "DSC2.jpg", "DSC1.jpg"]);
        assert_eq!(sorted(Order::Oldest), ["DSC1.jpg", "DSC2.jpg", "DSC10.jpg"]);
        assert_eq!(sorted(Order::Rated), ["DSC2.jpg", "DSC10.jpg", "DSC1.jpg"]);

        catalog.new_album("Empty").unwrap();
        let overview = catalog.overview();
        assert_eq!(overview.total, 3);
        assert_eq!(overview.years, [(2026, 2, vec![(10, 2)]), (2025, 1, vec![(6, 1)])]);
        assert_eq!(overview.albums, [("Empty".to_owned(), 0), ("Favorites".to_owned(), 2)]);
        assert_eq!(overview.keywords, [("witch hat".to_owned(), 1)]);
        let folders: Vec<_> = overview.folders.iter().map(|one| (folder::name(&one.path), one.depth, one.count, one.has_more)).collect();
        let root = folder::name(&disk.0);
        let expected = [(&*root, 0, 3, true), ("2025", 1, 1, true), ("Brussels trip", 2, 1, false), ("2026", 1, 2, true), ("Halloween", 2, 2, false)];
        assert_eq!(folders, expected.map(|(name, depth, count, more)| (name.to_owned(), depth, count, more)));
    }

    #[test]
    fn the_index_is_only_a_copy_and_two_windows_keep_each_others_folders() {
        let (disk, home) = (Disk::new("copy"), Disk::new("copy home"));
        let photo = disk.photo("a/DSC1.jpg", "2026:10:31 18:00:00");
        disk.photo("b/DSC2.jpg", "2026:10:31 18:00:00");
        let load = || Catalog::load(Some(home.0.clone()));
        let (mut catalog, mut other) = (load(), load());
        catalog.add(&disk.0.join("a")).unwrap();
        other.new_album("Mine").unwrap();
        other.add(&disk.0.join("b")).unwrap();
        assert_eq!(other.roots().len(), 2);
        scan(&mut other);
        let mut library = Library::default();
        library.label(std::slice::from_ref(&photo), &Relabel::add(Kind::Keyword, "hat")).unwrap();
        tell(&library, &mut other);
        assert_eq!(names(&other, Place::All, "hat"), ["DSC1.jpg"]);
        other.save_index().unwrap();

        let mut again = load();
        assert_eq!(again.overview(), other.overview());
        assert_eq!(names(&again, Place::All, "hat"), ["DSC1.jpg"]);
        scan(&mut again);
        let before = again.overview();
        for damage in ["", "{", r#"{"version": 99, "names": [], "labels": [], "folders": []}"#] {
            std::fs::write(home.0.join("index.json"), damage).unwrap();
            let mut fresh = load();
            assert_eq!(fresh.overview().total, 0);
            assert_eq!(scan(&mut fresh), 2);
            assert_eq!(fresh.overview(), before);
        }

        // A folder around both replaces them, and one inside isn't added again.
        again.add(&disk.0).unwrap();
        assert_eq!((again.roots().len(), again.overview().total), (1, 2));
        assert!(again.add(&disk.0.join("a")).is_err());
        again.remove(&disk.0).unwrap();
        assert!(again.overview().total == 0 && photo.exists() && library::about(&photo).unwrap().1.keywords.len() == 1);
    }

    #[test]
    fn drives_come_and_go_without_losing_anything() {
        let disk = Disk::new("drive");
        let root = disk.0.join("E");
        let first = disk.photo("E/shoot/DSC1.jpg", "2026:10:31 18:00:00");
        disk.photo("E/shoot/DSC2.jpg", "2026:10:31 18:00:00");
        disk.photo("E/old/DSC3.jpg", "2020:10:31 18:00:00");
        Library::default().label(&[first], &Relabel::add(Kind::Album, "Best")).unwrap();
        let mut catalog = Catalog::default();
        catalog.add(&root).unwrap();
        scan(&mut catalog);
        std::fs::remove_dir_all(root.join("old")).unwrap();
        scan(&mut catalog);
        assert_eq!(catalog.overview().total, 2, "a deleted folder is gone");

        // The same drive under another letter.
        let moved = disk.0.join("F");
        std::fs::rename(&root, &moved).unwrap();
        scan(&mut catalog);
        assert!(catalog.is_away(&root.join("shoot/DSC1.jpg")) && catalog.overview().folders[0].is_away);
        assert_eq!(names(&catalog, Place::Album("Best".into()), ""), ["DSC1.jpg"]);
        assert_eq!(catalog.compare(&root, &moved), (2, 2));
        assert_eq!(catalog.compare(&root, &disk.0), (0, 2));
        catalog.move_to(&root, &moved).unwrap();
        assert_eq!(scan(&mut catalog), 0, "nothing has to be read again");
        assert_eq!(catalog.find(&Place::Album("Best".into()), "", Order::Name)[0].0, moved.join("shoot").join("DSC1.jpg"));
        assert!(!catalog.is_away(&moved));
    }

    #[test]
    fn a_scan_does_not_bring_back_what_was_changed_meanwhile() {
        let disk = Disk::new("race");
        let photo = disk.photo("DSC1.jpg", "2026:10:31 18:00:00");
        let mut catalog = Catalog::default();
        catalog.add(&disk.0).unwrap();
        scan(&mut catalog);
        // Something the scan will want to tell about the folder.
        disk.photo("DSC2.jpg", "2026:10:31 18:00:00");
        let news = RefCell::new(Vec::new());
        catalog.scan().run(&AtomicBool::new(false), &|one| news.borrow_mut().push(one));
        let mut library = Library::default();
        library.mark(std::slice::from_ref(&photo), Change::Rating(5)).unwrap();
        tell(&library, &mut catalog);
        news.into_inner().into_iter().for_each(|one| _ = catalog.receive(one));
        let stars = |catalog: &Catalog| catalog.find(&Place::All, "dsc1", Order::Name)[0].1.mark.rating;
        assert_eq!((stars(&catalog), catalog.overview().total), (5, 2));
        scan(&mut catalog);
        assert_eq!(stars(&catalog), 5);
        // Another program or computer changed the photo itself.
        disk.photo("DSC1.jpg", "2019:01:01 00:00:00 and longer");
        assert_eq!(scan(&mut catalog), 1);
        assert_eq!(names(&catalog, Place::Time(2019, None), ""), ["DSC1.jpg"]);
    }

    /// 50,000 photos that only exist in the index. `cargo test --release --lib a_big_library -- --ignored
    /// --nocapture`
    #[test]
    #[ignore]
    fn a_big_library() {
        let home = Disk::new("big");
        let root = PathBuf::from(if cfg!(windows) { "D:\\Photos" } else { "/Volumes/Photos" });
        let cameras: Vec<Arc<str>> = ["Sony ILCE-7M4", "Canon EOS R50", "Fujifilm X-T4"].map(Into::into).into();
        let lenses: Vec<Arc<str>> = (0..12).map(|i| format!("FE {i}0-200mm F2.8 GM").into()).collect();
        let labels: Vec<Arc<Labels>> = (0..300)
            .map(|i| {
                let keywords = (0..i % 5).map(|k| format!("keyword {}", i * 7 % 90 + k)).collect();
                Arc::new(Labels { keywords, albums: (0..i % 3).map(|a| format!("Album {}", (i + a) % 40)).collect() })
            })
            .collect();
        let folders = (0..500i64).map(|f| {
            let path = root.join(format!("{}", 2015 + f / 50)).join(format!("{f:03} Shoot in some place"));
            let photos = (0..100i64).map(|p| Photo {
                name: format!("DSC{:05}.ARW", (f * 100 + p) % 100_000).into(),
                size: 35_000_000 + p as u64,
                changed: 1_700_000_000_000 + p,
                edits_changed: if p % 5 < 2 { 1_700_000_000_000 } else { 0 },
                taken: 1_420_000_000 + f * 700_000 + p * 9,
                camera: cameras[f as usize % 3].clone(),
                lens: lenses[(f + p / 20) as usize % 12].clone(),
                summary: Summary { mark: Mark { rating: (p % 6) as u8, flag: Flag::None }, edited: p % 5 < 2, unsure: false },
                labels: labels[(f * 3 + p / 40) as usize % 300].clone(),
                is_away: false,
            });
            (path.clone(), Arc::new(Folder { path, photos: photos.collect() }))
        });
        let settings = Settings { folders: vec![root.clone()], ..Default::default() };
        let made = Catalog { home: Some(home.0.clone()), settings, folders: folders.collect(), ..Default::default() };
        std::fs::write(home.0.join("library.json"), serde_json::to_vec(&made.settings).unwrap()).unwrap();
        let time = |what: &str, work: &mut dyn FnMut()| {
            let mut all: Vec<f32> = (0..9)
                .map(|_| {
                    let start = Instant::now();
                    work();
                    start.elapsed().as_secs_f32() * 1000.0
                })
                .collect();
            all.sort_by(f32::total_cmp);
            println!("{what}: {:.1} ms, at most {:.1}", all[4], all[8]);
        };
        time("saving the index", &mut || made.save_index().unwrap());
        println!("size {} kB", std::fs::metadata(home.0.join("index.json")).unwrap().len() / 1000);
        time("loading it", &mut || _ = Catalog::load(Some(home.0.clone())));
        drop(made);
        let pause = || std::thread::sleep(std::time::Duration::from_secs(1));
        println!("MEMORY before");
        pause();
        let catalog = Catalog::load(Some(home.0.clone()));
        let all = catalog.find(&Place::All, "", Order::Newest);
        println!("MEMORY with the library and a list of {}", all.len());
        pause();
        assert_eq!(all.len(), 50_000);
        time("all photos", &mut || _ = catalog.find(&Place::All, "", Order::Newest));
        for text in ["sony 2019 keyword", "dsc4", "nothing like this", "shoot album fe 70-200mm october"] {
            let count = catalog.find(&Place::All, text, Order::Newest).len();
            time(&format!("{text:?} ({count})"), &mut || _ = catalog.find(&Place::All, text, Order::Newest));
        }
        time("the sidebar", &mut || _ = catalog.overview());
    }

    /// Goes through a folder with many photos: `LATENT_LIBRARY=FOLDER cargo test --release --lib
    /// a_real_library -- --ignored --nocapture`. Only reads.
    #[test]
    #[ignore]
    fn a_real_library() {
        let mut catalog = Catalog::default();
        catalog.add(Path::new(&std::env::var("LATENT_LIBRARY").unwrap())).unwrap();
        for what in ["the first time", "again"] {
            let start = Instant::now();
            scan(&mut catalog);
            let overview = catalog.overview();
            println!("{what}: {:.2} s, {} photos in {} folders", start.elapsed().as_secs_f32(), overview.total, catalog.folders.len());
        }
        let unknown = catalog.folders.values().flat_map(|folder| &folder.photos).filter(|photo| photo.camera.is_empty()).count();
        println!("{unknown} without a camera, {} years", catalog.overview().years.len());
    }
}
