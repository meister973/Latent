//! What the user did to each photo: loading and saving it, undo and redo, ratings and flags.
//!
//! Adjustments and ratings live in a small JSON file next to the photo, `DSC1.ARW` → `DSC1.ARW.latent`.
//! The photo itself is never written to.
//!
//! Several windows may have the same photo open. So every change reads the file again first, takes
//! in what is new there, and only then writes, all of it under one [`Lock`].

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    ffi::OsString,
    fs::{File, TryLockError},
    hash::{DefaultHasher, Hash, Hasher},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{edits::Lens, folder, ingest::{self, Card}, history::{History, Shown, Step}, lightroom::Import, look::Edits, mask::Mask, models, system, versions};

/// Raise this when older versions of Latent would misread the file.
const VERSION: u32 = 11;
/// The first one with another way to remove things. Older ones would put something else there.
const REMOVE_VERSION: u32 = 11;
/// The first one in which masks have names and can be made of other masks. Older ones would drop the names, and
/// can't read the others.
const GROUP_VERSION: u32 = 10;
/// The first one in which highlights and shadows look at the surroundings, and what raws start with depends on
/// their noise. Older ones would show such photos differently.
const REGIONS_VERSION: u32 = 9;
/// The first one with films. Older ones would drop how they are exposed and how much grain they have.
const FILM_VERSION: u32 = 8;
/// The first one that sharpens raws by itself. Older ones would show such photos differently.
const BASICS_VERSION: u32 = 7;
/// The first one that recovers highlights. Older ones would show such photos differently.
const RECOVERY_VERSION: u32 = 6;
/// The first one in which masks have curves, hue and noise reduction. Older ones would drop them.
const MASK_VERSION: u32 = 5;
/// The first one with keywords and albums. Files without any have an older number, so that older versions
/// can use them.
const LABEL_VERSION: u32 = 4;
/// The first one with snapshots.
const SNAPSHOT_VERSION: u32 = 3;
/// The first one that corrected lenses.
const LENS_VERSION: u32 = 2;

/// How many files to read before telling the window.
const BATCH: usize = 256;

/// How many photos keep their adjustments and undo steps in memory. The ones that weren't needed
/// for the longest time go first, and those with nothing to undo before all others.
const KEEP: usize = 300;
/// Room for more before looking for some to drop.
const SPARE: usize = 50;

/// So many photos that are changed together are done side by side, before looking at the clock.
const AT_ONCE: usize = 64;
/// How many photos are remembered to have been changed together, in all such steps.
const KEEP_GROUPED: usize = 20_000;

/// How long another window may take to save.
const PATIENCE: Duration = Duration::from_secs(10);
/// The same when it will be tried again anyway.
const LITTLE_PATIENCE: Duration = Duration::from_millis(200);

/// Files that Latent was still writing are left behind if it is ended. After so long nobody waits for them.
const OLD_DRAFT: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Serialize, Deserialize)]
struct Sidecar {
    version: u32,
    /// Not part of `edits`: copying settings and undo leave it alone.
    #[serde(flatten)]
    mark: Mark,
    #[serde(default, skip_serializing_if = "is_default")]
    edits: Edits,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    snapshots: Vec<Snapshot>,
    /// Like `mark`.
    #[serde(flatten)]
    labels: Labels,
    /// JSON inside of JSON, because only photos that are opened need it. [`History`] reads it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    history: String,
}

/// Where a photo belongs. They are kept with the photo, so they are still there after it was moved, on
/// another computer or without the index of the library.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Labels {
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub keywords: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub albums: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    Album,
}

/// Take one away, add one, or both to give it another name. Photos without `remove` stay as they are.
#[derive(Clone, Debug)]
pub struct Relabel {
    pub kind: Kind,
    pub remove: Option<String>,
    pub add: Option<String>,
}

impl Relabel {
    pub fn add(kind: Kind, name: &str) -> Self {
        Self { kind, remove: None, add: Some(name.to_owned()) }
    }

    pub fn remove(kind: Kind, name: &str) -> Self {
        Self { kind, remove: Some(name.to_owned()), add: None }
    }

    fn apply(&self, labels: &mut Labels) {
        let all = match self.kind {
            Kind::Keyword => &mut labels.keywords,
            Kind::Album => &mut labels.albums,
        };
        let had = self.remove.as_ref().is_none_or(|name| all.remove(name));
        if had && let Some(name) = &self.add {
            all.insert(name.clone());
        }
    }
}

/// A version of a photo to come back to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub name: String,
    #[serde(default)]
    pub edits: Edits,
}

/// Those that are on a card. Looks only once for each folder.
fn on_cards<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> HashSet<&'a PathBuf> {
    let mut folders: HashMap<Option<&Path>, bool> = HashMap::new();
    paths.filter(|path| *folders.entry(path.parent()).or_insert_with(|| ingest::card_of(path).is_some())).collect()
}

/// There is no room left, so other files won't fit either.
pub(crate) fn is_disk_full(e: &anyhow::Error) -> bool {
    e.chain().filter_map(|e| e.downcast_ref::<std::io::Error>()).any(|e| e.kind() == ErrorKind::StorageFull)
}

/// The first problem, and how many photos have one.
fn all_saved(mut failed: Vec<anyhow::Error>) -> Result<()> {
    match failed.len() {
        0 => Ok(()),
        1 => Err(failed.remove(0)),
        n => Err(failed.remove(0).context(format!("Edits to {n} photos aren’t saved yet"))),
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Nothing is done to the photo. If something was before version 9 and was taken back, that is still known.
fn is_untouched(edits: &Edits) -> bool {
    is_default(edits) || *edits == Edits { plain_regions: true, fixed_basics: true, ..Default::default() }
}

/// What the user thinks of a photo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mark {
    /// Stars, from 0 (none) to 5.
    #[serde(skip_serializing_if = "is_default")]
    pub rating: u8,
    #[serde(skip_serializing_if = "is_default")]
    pub flag: Flag,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flag {
    #[default]
    None,
    Pick,
    Reject,
}

/// One new rating or flag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Rating(u8),
    Flag(Flag),
}

impl Mark {
    fn with(self, change: Change) -> Self {
        match change {
            Change::Rating(rating) => Self { rating, ..self },
            Change::Flag(flag) => Self { flag, ..self },
        }
    }
}

/// What the filmstrip shows about a photo. Small, because there is one for each photo with a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub mark: Mark,
    /// Has finished, saved adjustments.
    pub edited: bool,
    /// Has a mask that Latent made and that someone should look at.
    pub unsure: bool,
}

/// What is saved in a file.
#[derive(Clone, Default, PartialEq)]
struct Saved {
    mark: Mark,
    edits: Edits,
    snapshots: Vec<Snapshot>,
    labels: Labels,
    history: String,
}

impl Saved {
    fn has_new_masks(&self) -> bool {
        let mut all = std::iter::once(&self.edits).chain(self.snapshots.iter().map(|snapshot| &snapshot.edits));
        all.any(|edits| edits.masks.iter().any(|mask| mask.adjust.is_new()))
    }

    fn has_groups_or_names(&self) -> bool {
        let mut all = std::iter::once(&self.edits).chain(self.snapshots.iter().map(|snapshot| &snapshot.edits));
        all.any(|edits| edits.masks.have_groups_or_names())
    }

    fn has_new_removals(&self) -> bool {
        let mut all = std::iter::once(&self.edits).chain(self.snapshots.iter().map(|snapshot| &snapshot.edits));
        all.any(|edits| edits.spots.have_new_methods())
    }

    fn has_film(&self) -> bool {
        let mut all = std::iter::once(&self.edits).chain(self.snapshots.iter().map(|snapshot| &snapshot.edits));
        all.any(|edits| crate::film::is_film(edits.style.profile.get()))
    }

    /// Whether any settings expect that highlights are recovered.
    fn recovers(&self) -> bool {
        let mut all = std::iter::once(&self.edits).chain(self.snapshots.iter().map(|snapshot| &snapshot.edits));
        all.any(|edits| !edits.clip_highlights && !is_default(edits))
    }

    /// Whether any settings expect that highlights and shadows look at the surroundings, or that noisy raws start
    /// differently. Without any settings, those that undo and redo bring back do.
    fn has_regions(&self) -> bool {
        if is_default(&self.edits) && !self.history.is_empty() {
            return true;
        }
        let mut all = std::iter::once(&self.edits).chain(self.snapshots.iter().map(|snapshot| &snapshot.edits));
        all.any(|edits| !(edits.plain_regions && edits.fixed_basics) && !is_default(edits))
    }

    /// Whether any settings expect what raws start with.
    fn has_basics(&self) -> bool {
        let mut all = std::iter::once(&self.edits).chain(self.snapshots.iter().map(|snapshot| &snapshot.edits));
        all.any(|edits| !(edits.plain_sharpness && edits.plain_color) && !is_default(edits))
    }

    fn summary(&self) -> Summary {
        Summary::new(self.mark, &self.edits)
    }
}

impl Summary {
    fn new(mark: Mark, edits: &Edits) -> Self {
        Self { mark, edited: !is_untouched(edits), unsure: edits.masks.iter().any(Mask::is_unsure) }
    }
}

/// What the files of photos say since the last time someone asked. A photo that is there twice has only the
/// newest.
type News = HashMap<PathBuf, (Summary, Labels)>;

/// What a [`Library`] shares with its photos.
#[derive(Default)]
struct Shared {
    changes: AtomicU64,
    news: Mutex<News>,
    cards: Mutex<Cards>,
}

/// Cards with photos that were changed. Nothing is written there, and the user has to know that.
#[derive(Default)]
struct Cards {
    told: Vec<Card>,
    is_new: bool,
}

impl Shared {
    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    fn saved(&self, path: &Path, saved: &Saved) {
        self.news.lock().unwrap().insert(path.to_owned(), (saved.summary(), saved.labels.clone()));
    }

    fn not_saved(&self, card: &Card) {
        let mut cards = self.cards.lock().unwrap();
        if !cards.told.contains(card) {
            cards.told.push(card.clone());
            cards.is_new = true;
        }
    }
}

/// A file as it was when it was last read or written.
#[derive(Default)]
struct OnDisk {
    saved: Saved,
    /// Another one as soon as anything in the file changes. `None` without a file.
    stamp: Option<u64>,
}

/// Held while a file is read, changed and written, by one window of Latent at a time. Never ask for
/// a second one while holding one.
pub(crate) struct Lock {
    file: Option<File>,
    /// While it is held, many photos are saved. Waiting for the disk after each of them would take minutes,
    /// and only a power failure needs it.
    many: bool,
}

const IMPORTED: &str = "Edits from Lightroom";
pub const ON_CARD: &str = "Latent never writes onto a camera’s card. Copy the photos first, with “Copy from a camera card…”";
const LOCKED: &str = "Another window of Latent has been saving for too long";

impl Lock {
    pub(crate) fn new() -> Result<Self> {
        Self::within(PATIENCE)
    }

    /// To change so many photos.
    fn for_photos(count: usize) -> Result<Self> {
        let mut lock = Self::new()?;
        lock.many = count > 1;
        Ok(lock)
    }

    fn within(patience: Duration) -> Result<Self> {
        let open = || {
            let folder = models::folder().ok()?;
            std::fs::create_dir_all(&folder).ok()?;
            File::options().create(true).truncate(false).write(true).open(folder.join("edits.lock")).ok()
        };
        // Saving is worth more than being safe from other windows.
        let Some(file) = open() else {
            return Ok(Self { file: None, many: false });
        };
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { file: Some(file), many: false }),
                Err(TryLockError::Error(_)) => return Ok(Self { file: None, many: false }),
                Err(TryLockError::WouldBlock) if start.elapsed() > patience => {
                    bail!(LOCKED)
                }
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(2)),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = file.unlock();
        }
    }
}

/// A photo of the open folder that has a file, and when that was changed last.
pub type Stamped = (PathBuf, SystemTime);

struct Known {
    changed: SystemTime,
    /// Being read in the background. Until then this is the older version.
    waiting: bool,
    summary: Summary,
}

pub struct Library {
    /// The photos whose adjustments have been needed so far.
    photos: HashMap<PathBuf, Photo>,
    /// The other photos of the open folder, if they have a file.
    known: HashMap<PathBuf, Known>,
    /// Counts how often a photo was needed.
    uses: u64,
    /// The last step with several photos. Another number for each, also in other windows and after a
    /// restart.
    group: u64,
    /// Which photos were changed in the latest of these steps.
    grouped: VecDeque<(u64, Vec<PathBuf>)>,
    /// Changes to many photos that go on, the oldest first.
    jobs: VecDeque<Job>,
    /// How often each photo is still in one of them.
    pending: HashMap<PathBuf, usize>,
    /// What went wrong with them.
    trouble: Result<()>,
    folder: PathBuf,
    /// Counts folders. Background readers quit when theirs is no longer open.
    folders: Arc<AtomicU64>,
    shared: Arc<Shared>,
    tx: Sender<Vec<(Stamped, Summary)>>,
    rx: Receiver<Vec<(Stamped, Summary)>>,
}

/// Something to do with many photos. The window can be used while it goes on, see [`Library::work`].
struct Job {
    group: u64,
    /// Those that aren't done, the next one last.
    rest: Vec<PathBuf>,
    work: Work,
    failed: Vec<anyhow::Error>,
}

enum Work {
    Change { what: Option<String>, change: Box<dyn Fn(&Path, &mut Edits) + Send + Sync> },
    /// Only where that is the next step.
    Go(Way),
}

impl Default for Library {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            photos: HashMap::new(),
            known: HashMap::new(),
            uses: 0,
            group: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |time| time.as_nanos() as u64),
            grouped: VecDeque::new(),
            jobs: VecDeque::new(),
            pending: HashMap::new(),
            trouble: Ok(()),
            folder: PathBuf::new(),
            folders: Arc::default(),
            shared: Arc::default(),
            tx,
            rx,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Undo,
    Redo,
}

#[derive(Default)]
pub struct Photo {
    /// Change this freely, then call [`Photo::commit`].
    pub edits: Edits,
    committed: Edits,
    mark: Mark,
    /// Like `mark`, undo leaves them alone.
    snapshots: Vec<Snapshot>,
    labels: Labels,
    history: History,
    /// What the next step is called, if not after what is different.
    doing: Option<String>,
    file: OnDisk,
    /// The file couldn't be read, so nobody knows what is in there.
    unread: bool,
    /// When saving `committed` failed the last time. `None` if the file has it.
    failed: Option<Instant>,
    /// Was changed, but is on this card, where nothing is ever written. So all of it is only here.
    card: Option<Card>,
    /// The history as it is in the file, by its [`stamp`], and whether the next steps are in there. Very
    /// large ones aren't.
    told: u64,
    is_told: bool,
    /// The larger, the more recent.
    used: u64,
    shared: Arc<Shared>,
}

/// What came of taking over edits from another program.
#[derive(Default)]
pub struct Adopted {
    pub adopted: usize,
    /// They had their own.
    pub kept: usize,
    /// How many got keywords.
    pub labeled: usize,
    /// Why some couldn't be saved.
    pub failed: Vec<anyhow::Error>,
}

/// The adjustments in the file of a photo, for when it isn't worth keeping them.
pub fn saved_edits(photo: &Path) -> Result<Edits> {
    Ok(read(photo)?.saved.edits)
}

/// What the library has to know about a photo.
pub fn about(photo: &Path) -> Result<(Summary, Labels)> {
    let saved = read(photo)?.saved;
    Ok((saved.summary(), saved.labels))
}

impl Library {
    /// What is still to be done with it is done first.
    pub fn photo(&mut self, path: &Path) -> &mut Photo {
        if self.pending.contains_key(path) {
            self.finish_one(path);
        }
        self.uses += 1;
        if !self.photos.contains_key(path) {
            let photo = Photo::first(path, &self.shared);
            if self.photos.len() >= KEEP + SPARE {
                self.forget_some();
            }
            self.photos.insert(path.to_owned(), photo);
        }
        let photo = self.photos.get_mut(path).expect("just inserted");
        photo.used = self.uses;
        photo
    }

    /// Does something with each of these photos, all at the same time: many small files are written much
    /// faster side by side. Keeps only those in memory that were there before, or for which the file
    /// isn't enough.
    fn with_each<T: Send>(
        &mut self,
        lock: Option<&Lock>,
        paths: Vec<PathBuf>,
        work: impl Fn(Option<&Lock>, &Path, &mut Photo) -> T + Sync,
    ) -> Vec<T> {
        self.uses += 1;
        let taken = paths.into_iter().map(|path| (self.photos.remove(&path), path));
        let taken: Vec<_> = taken.collect();
        let (shared, used) = (&self.shared, self.uses);
        let done: Vec<_> = taken
            .into_par_iter()
            .map(|(photo, path)| {
                let was_there = photo.is_some();
                let mut photo = photo.unwrap_or_else(|| Photo::first(&path, shared));
                photo.used = used;
                let result = work(lock, &path, &mut photo);
                (result, path, photo, was_there)
            })
            .collect();
        let put_back = |(result, path, photo, was_there): (_, PathBuf, Photo, _)| {
            if was_there || !photo.is_saved() || !photo.is_told || self.photos.len() < KEEP {
                self.photos.insert(path, photo);
            } else {
                self.know(&path, photo.summary());
            }
            result
        };
        done.into_iter().map(put_back).collect()
    }

    /// Changes the adjustments of all `photos` as one step, which [`Library::go`] takes back everywhere.
    /// What isn't finished yet in one of them becomes a part of it. It is called `what`, or after what is
    /// different. Of many photos, only the last ones are done at once and [`Library::work`] does the rest.
    pub fn change_together(
        &mut self,
        photos: Vec<PathBuf>,
        what: Option<String>,
        change: impl Fn(&Path, &mut Edits) + Send + Sync + 'static,
    ) -> Result<()> {
        self.group += 1;
        self.grouped.push_back((self.group, photos.clone()));
        while self.grouped.len() > 1 && self.grouped.iter().map(|(_, all)| all.len()).sum::<usize>() > KEEP_GROUPED {
            self.grouped.pop_front();
        }
        let work = Work::Change { what, change: Box::new(change) };
        self.add_job(Job { group: self.group, rest: photos, work, failed: Vec::new() });
        self.work(Duration::ZERO)
    }

    fn add_job(&mut self, job: Job) {
        for path in &job.rest {
            *self.pending.entry(path.clone()).or_default() += 1;
        }
        self.jobs.push_back(job);
    }

    /// Goes on with changes to many photos for about as long as this. An error is about one that is over.
    pub fn work(&mut self, time: Duration) -> Result<()> {
        let start = Instant::now();
        while let Some(mut job) = self.jobs.pop_front() {
            let next = job.rest.split_off(job.rest.len().saturating_sub(AT_ONCE));
            self.do_some(&mut job, next);
            if job.rest.is_empty() {
                let result = all_saved(job.failed);
                self.trouble = std::mem::replace(&mut self.trouble, Ok(())).and(result);
            } else {
                self.jobs.push_front(job);
            }
            if start.elapsed() >= time {
                break;
            }
        }
        std::mem::replace(&mut self.trouble, Ok(()))
    }

    pub fn is_working(&self) -> bool {
        !self.jobs.is_empty() || self.trouble.is_err()
    }

    /// Now. The next [`Library::work`] says what went wrong.
    pub fn finish(&mut self) {
        if !self.jobs.is_empty() {
            self.trouble = self.work(Duration::MAX);
        }
    }

    /// What is to be done with this photo, before it is needed.
    fn finish_one(&mut self, path: &Path) {
        let mut jobs = std::mem::take(&mut self.jobs);
        for job in &mut jobs {
            if let Some(i) = job.rest.iter().position(|other| other == path) {
                let next = job.rest.remove(i);
                self.do_some(job, vec![next]);
            }
        }
        // An empty one still has to say what failed.
        self.jobs = jobs;
    }

    fn do_some(&mut self, job: &mut Job, photos: Vec<PathBuf>) {
        for path in &photos {
            if let Some(count) = self.pending.get_mut(path) {
                *count -= 1;
                if *count == 0 {
                    self.pending.remove(path);
                }
            }
        }
        let group = job.group;
        let lock = Lock::for_photos(photos.len()).ok();
        let results = match &job.work {
            Work::Change { what, change } => self.with_each(lock.as_ref(), photos, |lock, path, photo| {
                photo.doing.clone_from(what);
                photo.change_edits(lock, path, group, change)
            }),
            Work::Go(way) => self.with_each(lock.as_ref(), photos, |lock, path, photo| {
                let is_next = photo.steps(*way).last().is_some_and(|step| step.group == group);
                if is_next { photo.go(lock, path, *way) } else { Ok(()) }
            }),
        };
        job.failed.extend(results.into_iter().filter_map(Result::err));
    }

    /// Makes another version of each photo, or of one of its versions, which starts as it is now. Returns
    /// what they are called.
    pub fn new_versions(&mut self, photos: &[PathBuf]) -> Vec<Result<PathBuf>> {
        let why = |photo: &Path| format!("There is no new version of {}", folder::name(photo));
        self.finish();
        let lock = Lock::for_photos(photos.len());
        let known: Vec<_> = photos
            .iter()
            .map(|photo| {
                let known = self.photos.get_mut(photo)?;
                Some(known.take_in(photo).map(|_| known.saved()))
            })
            .collect();
        // The same photo may be there twice, as two of its versions.
        let mut numbers: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        for (i, photo) in photos.iter().enumerate() {
            numbers.entry(versions::file(photo).into_owned()).or_default().push(i);
        }
        let known: Vec<_> = known.into_iter().map(Mutex::new).collect();
        let make = |i: usize| -> Result<(PathBuf, Saved)> {
            let photo = &photos[i];
            ensure!(ingest::card_of(photo).is_none(), ON_CARD);
            let lock = lock.as_ref().map_err(|_| anyhow!(LOCKED))?;
            let saved = match known[i].lock().unwrap().take() {
                Some(saved) => saved?,
                None => read(photo)?.saved,
            };
            let saved = Saved { snapshots: Vec::new(), history: String::new(), ..saved };
            let mut paths = (2..).map(|number| versions::path(photo, number));
            let path = paths.find(|path| sidecar(path).symlink_metadata().is_err()).expect("there are enough numbers");
            let saved = write(lock, &path, saved)?.saved;
            Ok((path, saved))
        };
        let groups: Vec<_> = numbers.into_values().collect();
        let made: Vec<_> = groups.into_par_iter().flat_map_iter(|all| all.into_iter().map(|i| (i, make(i))).collect::<Vec<_>>()).collect();
        let mut results: Vec<Option<Result<PathBuf>>> = photos.iter().map(|_| None).collect();
        for (i, result) in made {
            let told = result.inspect(|(path, saved)| self.shared.saved(path, saved));
            results[i] = Some(told.map(|(path, _)| path).with_context(|| why(&photos[i])));
        }
        self.shared.changed();
        results.into_iter().flatten().collect()
    }

    /// What the file of a photo is like now, for [`Library::delete_version`].
    pub fn stamp(&mut self, photo: &Path) -> Option<u64> {
        self.photo(photo).file.stamp
    }

    /// Only if its file is still what it was when the user was asked, by its [`Library::stamp`].
    /// Another window may have deleted it and made a new one, which got the same name.
    pub fn delete_version(&mut self, version: &Path, stamp: Option<u64>) -> Result<()> {
        let why = || format!("{} couldn’t be deleted", folder::name(version));
        ensure!(versions::number(version).is_some(), "Only versions can be deleted");
        ensure!(ingest::card_of(version).is_none(), ON_CARD);
        let _lock = Lock::new().with_context(why)?;
        let now = std::fs::read(sidecar(version)).ok().map(|text| self::stamp(&text));
        ensure!(
            now.is_none() || now == stamp,
            "{} was changed in another window. Have a look at it before you delete it",
            folder::name(version)
        );
        match std::fs::remove_file(sidecar(version)) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e).with_context(why),
            _ => {}
        }
        self.forget([version]);
        Ok(())
    }

    /// These aren't there anymore, so nothing may be saved for them.
    pub fn forget<'a>(&mut self, photos: impl IntoIterator<Item = &'a Path>) {
        for photo in photos {
            self.photos.remove(photo);
            self.known.remove(photo);
            self.shared.news.lock().unwrap().remove(photo);
        }
        self.shared.changed();
    }

    /// Undo or redo the last step of `path`. If other photos were changed in the same step since the
    /// program was started, and not again since then, it's the same for them. Returns how many photos
    /// that is about.
    pub fn go(&mut self, path: &Path, way: Way) -> Result<usize> {
        self.finish();
        let group = self.photo(path).steps(way).last().map(|step| step.group);
        // First, because it says if another window changed this one.
        self.photo(path).go(Lock::new().ok().as_ref(), path, way)?;
        let Some(group) = group else { return Ok(0) };
        let others = self.grouped.iter().find(|(other, _)| *other == group);
        let mut others = others.map_or(Vec::new(), |(_, all)| all.clone());
        let is_next = |photo: &Photo| photo.steps(way).last().is_some_and(|step| step.group == group);
        others.retain(|other| other != path && self.photos.get(other).is_none_or(is_next));
        if others.is_empty() {
            return Ok(1);
        }
        let count = others.len() + 1;
        self.add_job(Job { group, rest: others, work: Work::Go(way), failed: Vec::new() });
        self.work(Duration::ZERO).map(|()| count)
    }

    fn forget_some(&mut self) {
        // The last step with several photos can always be taken back for all of them, also if it was too
        // large for a file.
        let is_last = |photo: &Photo| {
            let steps = [&photo.history.undo, &photo.history.redo];
            steps.iter().any(|steps| steps.last().is_some_and(|step| step.group == self.group))
        };
        let mut old: Vec<_> = self
            .photos
            .iter()
            .filter(|(_, photo)| photo.is_saved() && (photo.is_told || !is_last(photo)))
            .map(|(path, photo)| ((photo.can_undo() || photo.can_redo(), photo.used), path.clone()))
            .collect();
        old.sort_unstable();
        for (_, path) in old.into_iter().take(self.photos.len().saturating_sub(KEEP)) {
            if let Some(photo) = self.photos.remove(&path) {
                self.know(&path, photo.summary());
            }
        }
    }

    /// Photos that aren't those of one folder, and what the index of the library says about them.
    pub fn know_all<'a>(&mut self, photos: impl Iterator<Item = (&'a PathBuf, Summary)>) {
        self.folder = PathBuf::new();
        self.folders.fetch_add(1, Ordering::Relaxed);
        self.known.clear();
        for (path, summary) in photos {
            if summary != Summary::default() {
                self.know(path, summary);
            }
        }
        self.changed();
    }

    /// Without keeping its adjustments.
    fn know(&mut self, path: &Path, summary: Summary) {
        let known = Known {
            // The next time the folder is listed this one is read again.
            changed: SystemTime::UNIX_EPOCH,
            waiting: false,
            summary,
        };
        self.known.insert(path.to_owned(), known);
    }

    /// The adjustments of a photo if they are in memory. Otherwise [`saved_edits`] has them. Neither knows
    /// about changes that go on, so ask for [`Library::finish`] before.
    pub fn edits(&self, path: &Path) -> Option<Edits> {
        self.photos.get(path).map(|photo| photo.edits.clone())
    }

    /// Like [`Library::edits`], without a change that is still going on.
    pub fn committed(&self, path: &Path) -> Option<&Edits> {
        self.photos.get(path).map(Photo::committed)
    }

    /// Take in what another window did to a photo, before showing it.
    pub fn refresh(&mut self, path: &Path) -> Result<()> {
        self.photo(path).take_in(path).map(|_| ())
    }

    /// Some adjustments are only in memory, because saving them failed.
    pub fn has_unsaved(&self) -> bool {
        self.photos.values().any(|photo| photo.failed.is_some())
    }

    /// Try again to save what couldn't be saved, unless that was tried less than `pause` ago.
    pub fn save_again(&mut self, pause: Duration) -> Result<()> {
        let is_due = |photo: &Photo| photo.failed.is_some_and(|last| last.elapsed() >= pause);
        let due = self.photos.iter().filter(|(_, photo)| is_due(photo)).map(|(path, _)| path.clone());
        let mut due: Vec<PathBuf> = due.collect();
        if due.is_empty() {
            return Ok(());
        }
        let mut failed = Vec::new();
        // One for all: the window waits for this, and would for each of them.
        match Lock::within(if pause.is_zero() { PATIENCE } else { LITTLE_PATIENCE }) {
            Ok(mut lock) => {
                lock.many = due.len() > 1;
                while !due.is_empty() && !failed.iter().any(is_disk_full) {
                    let next = due.split_off(due.len().saturating_sub(AT_ONCE));
                    let results = self.with_each(Some(&lock), next, |lock, path, photo| photo.save_with(lock, path, 0));
                    failed.extend(results.into_iter().filter_map(Result::err));
                }
            }
            Err(e) => failed.push(e),
        }
        // Not even tried, but not before the next pause is over.
        for path in due {
            if let Some(photo) = self.photos.get_mut(&path) {
                photo.failed = Some(Instant::now());
            }
        }
        let Some(first) = failed.into_iter().next() else { return Ok(()) };
        match self.photos.values().filter(|photo| photo.failed.is_some()).count() {
            0 | 1 => Err(first),
            n => Err(first.context(format!("Edits to {n} photos aren’t saved yet"))),
        }
    }

    /// Whether photos on another card were changed. Then the user has to be told that it isn't saved.
    pub fn has_new_card(&self) -> bool {
        std::mem::take(&mut self.shared.cards.lock().unwrap().is_new)
    }

    /// Nothing is written to a card, so what is about to be done to these photos has to stay in memory.
    fn hold_those_on_cards<'a>(&mut self, paths: impl Iterator<Item = &'a PathBuf>) {
        for path in on_cards(paths) {
            if !self.photos.contains_key(path) {
                let photo = Photo { used: self.uses, ..Photo::first(path, &self.shared) };
                self.photos.insert(path.clone(), photo);
            }
        }
    }

    /// Read the files in `folder` in the background, except those that are known already.
    /// `wake` is called whenever there is something for [`Library::receive`].
    pub fn list(&mut self, folder: &Path, files: Vec<Stamped>, wake: impl Fn() + Send + 'static) {
        if self.folder != folder {
            self.folder = folder.to_owned();
            self.folders.fetch_add(1, Ordering::Relaxed);
            self.known.clear();
        }
        let mut before = std::mem::take(&mut self.known);
        let mut unread = Vec::new();
        for (path, changed) in files {
            let old = before.remove(&path);
            let is_new = old.as_ref().is_none_or(|old| old.changed != changed);
            if is_new {
                unread.push((path.clone(), changed));
            }
            let known = Known {
                changed,
                waiting: is_new || old.as_ref().is_some_and(|old| old.waiting),
                summary: old.map(|old| old.summary).unwrap_or_default(),
            };
            self.known.insert(path, known);
        }
        if !before.is_empty() {
            self.changed(); // some files are gone
        }
        if unread.is_empty() {
            return;
        }
        let (tx, folders) = (self.tx.clone(), self.folders.clone());
        let current = folders.load(Ordering::Relaxed);
        thread::spawn(move || {
            for files in unread.chunks(BATCH) {
                let read = |file: &Stamped| {
                    let saved = read(&file.0).unwrap_or_default();
                    (file.clone(), saved.saved.summary())
                };
                let batch = files.iter().map(read).collect();
                if folders.load(Ordering::Relaxed) != current || tx.send(batch).is_err() {
                    return;
                }
                wake();
            }
        });
    }

    /// Take in what has been read in the background.
    pub fn receive(&mut self) {
        while let Ok(batch) = self.rx.try_recv() {
            for ((path, changed), summary) in batch {
                // Not if it was rated in the meantime.
                if let Some(known) = self.known.get_mut(&path)
                    && known.waiting
                    && known.changed == changed
                {
                    (known.waiting, known.summary) = (false, summary);
                }
            }
            self.changed();
        }
    }

    pub fn is_reading(&self) -> bool {
        self.known.values().any(|known| known.waiting)
    }

    /// Grows whenever a [`Summary`] may have changed.
    pub fn changes(&self) -> u64 {
        self.shared.changes.load(Ordering::Relaxed)
    }

    fn changed(&self) {
        self.shared.changed();
    }

    /// What was saved since the last time, for the index.
    pub fn news(&self) -> News {
        std::mem::take(&mut self.shared.news.lock().unwrap())
    }

    /// Never reads a file.
    pub fn summary(&self, path: &Path) -> Summary {
        match self.photos.get(path) {
            Some(photo) if !photo.unread => photo.summary(),
            _ => self
                .known
                .get(path)
                .map(|known| known.summary)
                .unwrap_or_default(),
        }
    }

    /// Take over what was done to photos in another program, but only where nothing was done here.
    /// Returns how many got adjustments and how many had their own.
    /// Undo takes them back.
    pub fn adopt(&mut self, imports: &[(PathBuf, Import)]) -> Adopted {
        self.finish();
        self.hold_those_on_cards(imports.iter().map(|(path, _)| path));
        let mut all = Adopted::default();
        let lock = match Lock::for_photos(imports.len()) {
            Ok(lock) => lock,
            Err(e) => {
                all.failed.push(e);
                return all;
            }
        };
        // Also says whether there were adjustments to take over, and whether that was done. And if there are new
        // keywords.
        let merge = |saved: &Saved, import: &Import| {
            let edits = import.edits.as_ref().filter(|edits| !is_default(*edits));
            let has_own = !is_untouched(&saved.edits);
            let merged = Saved {
                mark: if is_default(&saved.mark) { import.mark } else { saved.mark },
                edits: match edits {
                    Some(edits) if !has_own => edits.clone(),
                    _ => saved.edits.clone(),
                },
                snapshots: saved.snapshots.clone(),
                labels: Labels {
                    keywords: if saved.labels.keywords.is_empty() { &import.keywords } else { &saved.labels.keywords }.clone(),
                    albums: saved.labels.albums.clone(),
                },
                history: saved.history.clone(),
            };
            let is_labeled = merged.labels != saved.labels;
            (merged, (edits.map(|_| !has_own), is_labeled))
        };
        let mut done = Vec::new();
        let mut others = Vec::new();
        for (path, import) in imports {
            let Some(photo) = self.photos.get_mut(path) else {
                others.push((path, import));
                continue;
            };
            let mut change = || {
                photo.take_in(path)?;
                let (after, taken) = merge(&photo.saved(), import);
                if after != photo.saved() {
                    photo.mark = after.mark;
                    photo.labels = after.labels;
                    photo.edits = after.edits;
                    photo.doing = Some(IMPORTED.into());
                    photo.record(0);
                    photo.write(&lock, path)?;
                }
                Ok(taken)
            };
            done.push(change());
        }
        let change = |(path, import): &(&PathBuf, &Import)| {
            let before = read(path)?.saved;
            let (mut after, taken) = merge(&before, import);
            if after.edits != before.edits {
                let mut history = History::parse(&after.history);
                history.undo.push(Step::back(&before.edits, &after.edits, Some(IMPORTED.into()), 0));
                history.redo.clear();
                after.history = history.text().0;
            }
            if after != before {
                write(&lock, path, after.clone())?;
                self.shared.saved(path, &after);
            }
            Ok((after.summary(), taken))
        };
        let results: Vec<Result<_>> = others.par_iter().map(change).collect();
        for ((path, _), result) in others.into_iter().zip(results) {
            done.push(result.map(|(summary, taken)| {
                self.know(path, summary);
                taken
            }));
        }
        for result in done {
            match result {
                Ok((taken, is_labeled)) => {
                    all.adopted += usize::from(taken == Some(true));
                    all.kept += usize::from(taken == Some(false));
                    all.labeled += usize::from(is_labeled);
                }
                Err(e) => all.failed.push(e),
            }
        }
        self.changed();
        all
    }

    /// Rate or flag photos. Those that can't be saved keep what they had.
    pub fn mark(&mut self, paths: &[PathBuf], change: Change) -> Result<()> {
        self.change(paths, "rating", &|mark, _| *mark = mark.with(change))
    }

    /// Change keywords or albums of photos. Those that can't be saved keep what they had.
    pub fn label(&mut self, paths: &[PathBuf], change: &Relabel) -> Result<()> {
        let what = match change.kind {
            Kind::Keyword => "keyword",
            Kind::Album => "album",
        };
        // The library finds them in the files, and there are none on a card.
        let on_card = on_cards(paths.iter());
        if !on_card.is_empty() {
            let others: Vec<PathBuf> = paths.iter().filter(|path| !on_card.contains(path)).cloned().collect();
            return self.change(&others, what, &|_, labels| change.apply(labels)).and(Err(anyhow!(ON_CARD)));
        }
        self.change(paths, what, &|_, labels| change.apply(labels))
    }

    fn change(&mut self, paths: &[PathBuf], what: &str, change: &(dyn Fn(&mut Mark, &mut Labels) + Sync)) -> Result<()> {
        self.hold_those_on_cards(paths.iter());
        let lock = Lock::for_photos(paths.len()).with_context(|| format!("The {what} couldn’t be saved"))?;
        let mut failed = Vec::new();
        let mut others = Vec::new();
        for path in paths {
            match self.photos.get_mut(path) {
                Some(photo) => failed.extend(photo.change(&lock, path, change).err()),
                None => others.push(path),
            }
        }
        // Without keeping all of their adjustments in memory. Many small files are written much
        // faster side by side.
        let update = |path: &PathBuf| -> Result<Summary> {
            let mut saved = read(path)?.saved;
            let before = (saved.mark, saved.labels.clone());
            change(&mut saved.mark, &mut saved.labels);
            if before != (saved.mark, saved.labels.clone()) {
                saved = write(&lock, path, saved)?.saved;
                self.shared.saved(path, &saved);
            }
            Ok(saved.summary())
        };
        let results: Vec<_> = others.par_iter().map(|path| update(path)).collect();
        for (path, result) in others.into_iter().zip(results) {
            match result {
                Ok(summary) => self.know(path, summary),
                Err(e) => failed.push(e),
            }
        }
        self.changed();
        let count = failed.len();
        match failed.into_iter().next() {
            None => Ok(()),
            Some(e) if paths.len() == 1 => Err(e.context(format!("The {what} couldn’t be saved"))),
            Some(e) => Err(e.context(format!("The {what}s of {count} photos couldn’t be saved"))),
        }
    }
}

impl Photo {
    fn first(path: &Path, shared: &Arc<Shared>) -> Self {
        Self { shared: shared.clone(), ..Self::load(path) }
    }

    /// Without adjustments if the file can't be used. Saving will fail then, so nothing gets lost.
    fn load(path: &Path) -> Self {
        let file = read(path);
        let unread = file.is_err();
        let mut file = file.unwrap_or_default();
        Self {
            unread,
            told: stamp(file.saved.history.as_bytes()),
            is_told: true,
            history: History::parse(&std::mem::take(&mut file.saved.history)),
            edits: file.saved.edits.clone(),
            committed: file.saved.edits.clone(),
            mark: file.saved.mark,
            snapshots: file.saved.snapshots.clone(),
            labels: file.saved.labels.clone(),
            file,
            ..Default::default()
        }
    }

    fn saved(&self) -> Saved {
        Saved {
            mark: self.mark,
            edits: self.committed.clone(),
            snapshots: self.snapshots.clone(),
            labels: self.labels.clone(),
            history: String::new(),
        }
    }

    fn summary(&self) -> Summary {
        Summary::new(self.mark, &self.committed)
    }

    /// The file has all of it, so it can be forgotten.
    fn is_saved(&self) -> bool {
        self.failed.is_none() && self.card.is_none() && self.edits == self.committed
    }

    /// The next step is called this if anything changes until it's complete.
    pub fn call_it(&mut self, what: impl Into<String>) {
        self.doing = Some(what.into());
    }

    /// What was said with [`Photo::call_it`].
    pub fn called(&self) -> Option<String> {
        self.doing.clone()
    }

    pub fn history(&self) -> Shown {
        let steps = self.history.undo.iter().chain(self.history.redo.iter().rev());
        Shown { steps: steps.map(|step| step.what.clone()).collect(), done: self.history.undo.len() }
    }

    /// How the photo looks after the first `done` steps of its history.
    pub fn after(&self, done: usize) -> Edits {
        let mut edits = self.committed.clone();
        let History { undo, redo } = &self.history;
        undo.iter().skip(done).rev().for_each(|step| step.put(&mut edits));
        redo.iter().rev().take(done.saturating_sub(undo.len())).for_each(|step| step.put(&mut edits));
        edits
    }

    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    pub fn snapshots(&self) -> &[Snapshot] {
        &self.snapshots
    }

    /// Keep the finished adjustments under this name, or replace what has it already.
    pub fn save_snapshot(&mut self, path: &Path, name: &str) -> Result<()> {
        let edits = self.committed.clone();
        self.change_snapshots(path, |all| match all.iter_mut().find(|one| one.name == name) {
            Some(one) => one.edits = edits,
            None => all.push(Snapshot { name: name.to_owned(), edits }),
        })
    }

    pub fn remove_snapshot(&mut self, path: &Path, name: &str) -> Result<()> {
        self.change_snapshots(path, |all| all.retain(|one| one.name != name))
    }

    fn change_snapshots(&mut self, path: &Path, change: impl FnOnce(&mut Vec<Snapshot>)) -> Result<()> {
        let lock = Lock::new()?;
        self.take_in(path)?;
        let before = self.snapshots.clone();
        change(&mut self.snapshots);
        let failed = self.failed;
        self.write(&lock, path)
            .inspect_err(|_| (self.snapshots, self.failed) = (before, failed))
            .context("The snapshots couldn't be saved")
    }

    /// The adjustments without a change that is still going on.
    pub fn committed(&self) -> &Edits {
        &self.committed
    }

    /// If another window changed the file, combine that with what was done here, as an undo step.
    /// Returns whether adjustments have changed.
    fn take_in(&mut self, path: &Path) -> Result<bool> {
        if self.card.is_some() {
            let card = ingest::card_of(path);
            if card.is_none() || card == self.card {
                return Ok(false); // no window writes there
            }
            // Cards of one camera have the same names on them. This is another photo.
            *self = Self { used: self.used, ..Self::first(path, &self.shared) };
            self.shared.changed();
            return Ok(true);
        }
        let file = read(path)?;
        self.unread = false;
        if file.stamp == self.file.stamp {
            return Ok(false);
        }
        let before = std::mem::replace(&mut self.file, file).saved.edits;
        let history = std::mem::take(&mut self.file.saved.history);
        let theirs = &self.file.saved.edits;
        let is_all_saved = self.committed == before && self.failed.is_none();
        self.mark = self.file.saved.mark;
        self.snapshots = self.file.saved.snapshots.clone();
        self.labels = self.file.saved.labels.clone();
        self.shared.saved(path, &self.file.saved);
        self.edits = combined(&before, &self.edits, theirs);
        let committed = combined(&before, &self.committed, theirs);
        let own = std::mem::replace(&mut self.committed, committed);
        self.shared.changed();
        let told = stamp(history.as_bytes());
        // If everything that was done here is in the file, theirs is the whole story.
        if told != self.told && (is_all_saved || self.history.undo.is_empty() && *theirs == self.committed) {
            let theirs = History::parse(&history);
            if theirs.can_go() {
                (self.history, self.told, self.is_told) = (theirs, told, true);
                return Ok(own != self.committed);
            }
        }
        if own == self.committed {
            return Ok(false);
        }
        let step = |before: &Edits, after: &Edits| Step::back(before, after, Some("Another window".into()), 0);
        if *theirs != own && *theirs != self.committed {
            self.history.undo.extend([step(&own, theirs), step(theirs, &self.committed)]);
        } else {
            self.history.undo.push(step(&own, &self.committed));
        }
        self.history.redo.clear();
        Ok(true)
    }

    fn change(&mut self, lock: &Lock, path: &Path, change: &dyn Fn(&mut Mark, &mut Labels)) -> Result<()> {
        self.take_in(path)?;
        let before = (self.mark, self.labels.clone());
        change(&mut self.mark, &mut self.labels);
        if before == (self.mark, self.labels.clone()) {
            return Ok(());
        }
        let failed = self.failed;
        self.write(lock, path).inspect_err(|_| ((self.mark, self.labels), self.failed) = (before, failed))
    }

    /// Record one undo step and save, if anything changed. Call this when a change is complete,
    /// not for every movement of a slider.
    pub fn commit(&mut self, path: &Path) -> Result<()> {
        if self.edits == self.committed {
            self.doing = None;
            return Ok(());
        }
        self.save(path)
    }

    /// One undo step, if anything changed.
    fn record(&mut self, group: u64) {
        if self.edits != self.committed {
            self.history.undo.push(Step::back(&self.committed, &self.edits, self.doing.take(), group));
            self.history.redo.clear();
            self.committed = self.edits.clone();
        }
    }

    fn change_edits(
        &mut self,
        lock: Option<&Lock>,
        path: &Path,
        group: u64,
        change: &(impl Fn(&Path, &mut Edits) + Sync),
    ) -> Result<()> {
        // Not on top of something that nobody knows. If it was known before, it is saved later.
        if let Err(e) = self.take_in(path)
            && self.unread
            && self.edits == self.committed
        {
            return Err(e);
        }
        change(path, &mut self.edits);
        if self.edits == self.committed {
            return Ok(());
        }
        self.save_with(lock, path, group)
    }

    fn steps(&self, way: Way) -> &Vec<Step> {
        match way {
            Way::Undo => &self.history.undo,
            Way::Redo => &self.history.redo,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.history.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.history.redo.is_empty()
    }

    pub fn undo(&mut self, path: &Path) -> Result<()> {
        self.go(Lock::new().ok().as_ref(), path, Way::Undo)
    }

    pub fn redo(&mut self, path: &Path) -> Result<()> {
        self.go(Lock::new().ok().as_ref(), path, Way::Redo)
    }

    /// Take the last step from one list, and put the way back on the other.
    fn go(&mut self, lock: Option<&Lock>, path: &Path, way: Way) -> Result<()> {
        self.go_steps(lock, path, way, 1)
    }

    /// Go back or forward to how the photo was after the first `done` steps of its history.
    pub fn go_to(&mut self, path: &Path, done: usize) -> Result<()> {
        let now = self.history.undo.len();
        let way = if done < now { Way::Undo } else { Way::Redo };
        self.go_steps(Lock::new().ok().as_ref(), path, way, now.abs_diff(done))
    }

    fn go_steps(&mut self, lock: Option<&Lock>, path: &Path, way: Way, count: usize) -> Result<()> {
        if count == 0 || self.steps(way).is_empty() {
            return Ok(());
        }
        // Otherwise it would take back what nobody has seen here yet.
        if let Ok(true) = self.take_in(path) {
            self.save_with(lock, path, 0)?;
            bail!("Another window changed this photo. This is how it looks now; Undo takes that back");
        }
        let History { undo, redo } = &mut self.history;
        let (from, to) = match way {
            Way::Undo => (undo, redo),
            Way::Redo => (redo, undo),
        };
        for step in (0..count).map_while(|_| from.pop()) {
            to.push(step.go(&mut self.committed));
        }
        self.edits = self.committed.clone();
        self.save_with(lock, path, 0)
    }

    /// The step counts even if it can't be saved. Then [`Library::save_again`] does it later.
    fn save(&mut self, path: &Path) -> Result<()> {
        self.save_with(Lock::new().ok().as_ref(), path, 0)
    }

    fn save_with(&mut self, lock: Option<&Lock>, path: &Path, group: u64) -> Result<()> {
        let lock = lock.context(LOCKED).and_then(|lock| self.take_in(path).map(|_| lock));
        self.record(group);
        lock.and_then(|lock| self.write(lock, path))
            .inspect_err(|_| self.failed = Some(Instant::now()))
            .with_context(|| {
                let name = folder::name(path);
                format!("Edits to {name} aren't saved yet")
            })
    }

    /// Only right after [`Photo::take_in`], with the same lock.
    fn write(&mut self, lock: &Lock, path: &Path) -> Result<()> {
        self.shared.changed();
        if self.card.is_none() {
            self.card = ingest::card_of(path);
        }
        if let Some(card) = &self.card {
            self.shared.not_saved(card);
            (self.failed, self.unread) = (None, false);
            return Ok(());
        }
        self.failed = Some(Instant::now());
        let saved = self.saved();
        let (mut history, is_told) = self.history.text();
        // Steps to redo alone are no reason for a file.
        if self.history.undo.is_empty() && is_default(&saved) && versions::number(path).is_none() {
            history = String::new();
        }
        self.is_told = is_told && (!history.is_empty() || !self.history.can_go());
        self.told = stamp(history.as_bytes());
        self.file = write(lock, path, Saved { history, ..saved })?;
        self.file.saved.history = String::new();
        self.failed = None;
        self.shared.saved(path, &self.file.saved);
        Ok(())
    }
}

/// What two windows made of `before`. If both changed the same setting, `mine` counts.
fn combined(before: &Edits, mine: &Edits, theirs: &Edits) -> Edits {
    if theirs == before {
        return mine.clone();
    }
    if mine == before || mine == theirs {
        return theirs.clone();
    }
    let combine = || {
        let [before, mine, mut theirs] =
            [before, mine, theirs].map(|edits| serde_json::to_value(edits).ok());
        for (name, value) in mine?.as_object()? {
            if before.as_ref()?.get(name) != Some(value) {
                theirs.as_mut()?.as_object_mut()?.insert(name.clone(), value.clone());
            }
        }
        serde_json::from_value(theirs?).ok()
    };
    combine().unwrap_or_else(|| mine.clone())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

pub fn sidecar(photo: &Path) -> PathBuf {
    with_suffix(photo, ".latent")
}

/// The photo that a file with saved edits belongs to.
pub fn photo_of(sidecar: &Path) -> Option<PathBuf> {
    let is_ours = sidecar
        .extension()
        .is_some_and(|extension| extension == "latent");
    is_ours.then(|| sidecar.with_extension(""))
}

fn read(photo: &Path) -> Result<OnDisk> {
    let path = sidecar(photo);
    let text = match std::fs::read(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Nobody deleted the adjustments if a disk was unplugged.
            let folder = path.parent().filter(|folder| !folder.as_os_str().is_empty());
            if folder.is_some_and(|folder| !folder.is_dir()) {
                bail!("The folder of the photo is gone");
            }
            return Ok(OnDisk::default());
        }
        other => other.with_context(|| format!("Can't read {}", path.display()))?,
    };
    let mut sidecar: Sidecar =
        serde_json::from_slice(&text).with_context(|| format!("{} is damaged", path.display()))?;
    // What somebody finished before has to stay as it was.
    if sidecar.version < LENS_VERSION && sidecar.edits != Edits::default() {
        sidecar.edits.lens = Lens::OFF;
    }
    if sidecar.version < REGIONS_VERSION {
        let snapshots = sidecar.snapshots.iter_mut().map(|snapshot| &mut snapshot.edits);
        for edits in snapshots.chain([&mut sidecar.edits]).filter(|edits| **edits != Edits::default()) {
            edits.clip_highlights |= sidecar.version < RECOVERY_VERSION;
            if sidecar.version < BASICS_VERSION {
                (edits.plain_sharpness, edits.plain_color) = (true, true);
            }
            (edits.plain_regions, edits.fixed_basics) = (true, true);
        }
        // Undo and redo bring back what was made with them, and don't say so. Only these two: 1.2.1 gave such
        // files a low version, so it doesn't tell which of the others belong to them.
        if sidecar.edits == Edits::default() && !sidecar.history.is_empty() {
            (sidecar.edits.plain_regions, sidecar.edits.fixed_basics) = (true, true);
        }
    }
    if sidecar.version > VERSION {
        bail!("{} was made by a newer version of Latent", path.display());
    }
    let mut saved = Saved {
        mark: Mark {
            rating: sidecar.mark.rating.min(5),
            ..sidecar.mark
        },
        edits: sidecar.edits.sanitized(),
        snapshots: sidecar.snapshots,
        labels: sidecar.labels,
        history: sidecar.history,
    };
    for snapshot in &mut saved.snapshots {
        snapshot.edits = std::mem::take(&mut snapshot.edits).sanitized();
    }
    Ok(OnDisk { saved, stamp: Some(stamp(&text)) })
}

fn stamp(text: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A photo without anything of this has no file. A version is there as long as its file is.
fn write(lock: &Lock, photo: &Path, saved: Saved) -> Result<OnDisk> {
    let path = sidecar(photo);
    if is_default(&saved) && versions::number(photo).is_none() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(OnDisk { saved, stamp: None }),
        };
    }
    let text = text_of(&saved)?;
    if lock.many { replace_quickly(&path, &text)? } else { replace_file(&path, &text)? }
    Ok(OnDisk { saved, stamp: Some(stamp(&text)) })
}

/// What to write into the file of a photo that is new and starts with these edits. `what` made them, and
/// undo takes that back. Nothing if there is nothing to write.
pub fn first_file(edits: &Edits, what: String) -> Result<Option<Vec<u8>>> {
    if is_default(edits) {
        return Ok(None);
    }
    let undo = vec![Step::back(&Edits::default(), edits, Some(what), 0)];
    let (history, _) = History { undo, ..Default::default() }.text();
    text_of(&Saved { edits: edits.clone(), history, ..Default::default() }).map(Some)
}

fn text_of(saved: &Saved) -> Result<Vec<u8>> {
    let sidecar = Sidecar {
        version: match (is_default(&saved.labels), saved.snapshots.is_empty()) {
            _ if saved.has_new_removals() => REMOVE_VERSION,
            _ if saved.has_groups_or_names() => GROUP_VERSION,
            _ if saved.has_regions() => REGIONS_VERSION,
            _ if saved.has_film() => FILM_VERSION,
            _ if saved.has_basics() => BASICS_VERSION,
            _ if saved.recovers() => RECOVERY_VERSION,
            _ if saved.has_new_masks() => MASK_VERSION,
            (false, _) => LABEL_VERSION,
            (true, false) => SNAPSHOT_VERSION,
            (true, true) => SNAPSHOT_VERSION - 1,
        },
        mark: saved.mark,
        edits: saved.edits.clone(),
        snapshots: saved.snapshots.clone(),
        labels: saved.labels.clone(),
        history: saved.history.clone(),
    };
    Ok(serde_json::to_vec_pretty(&sidecar)?)
}

/// Write a whole file or nothing: a crash or a full disk never leaves half of one behind. Neither does a
/// power failure, because the file gets its name only after the disk has all of it.
pub fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_with(path, |mut file| {
        file.write_all(bytes)?;
        Ok(file.sync_all()?)
    })
}

/// Without waiting for the disk: for many files at once, and for what can be made again.
pub fn replace_quickly(path: &Path, bytes: &[u8]) -> Result<()> {
    replace_with(path, |mut file| Ok(file.write_all(bytes)?))
}

/// The same for files that are too large to have in RAM first.
pub fn replace_with(path: &Path, write: impl FnOnce(File) -> Result<()>) -> Result<()> {
    let why = || format!("Can't write {}", path.display());
    let (temporary, file) = temporary(path).with_context(why)?;
    let result = write(file).and_then(|()| Ok(std::fs::rename(&temporary, path)?));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result.with_context(why)
}

/// Gives a finished file its name, but never replaces another one: then the error is `AlreadyExists`.
pub(crate) fn name_new(draft: &Path, to: &Path) -> std::io::Result<()> {
    File::options().write(true).create_new(true).open(to)?;
    // Now it's ours, and empty.
    std::fs::rename(draft, to).inspect_err(|_| _ = std::fs::remove_file(to))
}

/// A new file next to `path`, never one that is there already.
pub(crate) fn temporary(path: &Path) -> std::io::Result<(PathBuf, File)> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = with_suffix(path, &format!(".{}-{count}.tmp", std::process::id()));
        match File::options().write(true).create_new(true).open(&name) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            other => return other.map(|file| (name, file)),
        }
    }
}

/// The file that this was going to be, and the process that was writing it. Only for exactly the names that
/// [`temporary`] makes.
fn draft_of(draft: &Path) -> Option<(PathBuf, u32)> {
    let name = draft.file_name()?.to_str()?;
    let (name, numbers) = name.strip_suffix(".tmp")?.rsplit_once('.')?;
    let (process, count) = numbers.split_once('-')?;
    let (process, count): (u32, u64) = (process.parse().ok()?, count.parse().ok()?);
    let is_exact = !name.is_empty() && numbers == format!("{process}-{count}");
    is_exact.then(|| (draft.with_file_name(name), process))
}

/// Deletes what is left in `folder` of files that Latent was writing when it was ended, if `is_ours` knows
/// the file they were going to be. It has to be sure: this is a folder of the user.
pub(crate) fn remove_old_drafts(folder: &Path, is_ours: impl Fn(&Path) -> bool) {
    remove_drafts(folder, SystemTime::now(), is_ours);
}

fn remove_drafts(folder: &Path, now: SystemTime, is_ours: impl Fn(&Path) -> bool) {
    for draft in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()) {
        let Some((_, process)) = draft_of(&draft).filter(|(file, _)| is_ours(file)) else { continue };
        let Ok(about) = draft.symlink_metadata() else { continue };
        // Copies of photos have the time of the photo, so it's also about when the file was made.
        let is_old = |time: SystemTime| now.duration_since(time).is_ok_and(|age| age > OLD_DRAFT);
        let is_old = about.modified().is_ok_and(is_old) && about.created().map_or(true, is_old);
        if about.is_file() && is_old && !system::is_running(process) {
            let _ = std::fs::remove_file(&draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{crop::Crop, mask::{self, How}};

    /// A folder that counts as a card in tests, with a photo in it. Real ones are never looked at.
    fn card(folder: &Folder) -> PathBuf {
        std::fs::create_dir_all(folder.0.join("DCIM/100")).unwrap();
        std::fs::write(folder.0.join(ingest::TEST_CARD), "").unwrap();
        folder.0.join("DCIM/100/DSC1.ARW")
    }

    #[test]
    fn nothing_is_written_to_a_card_but_edits_and_stars_work() {
        let folder = Folder::new("card");
        let path = card(&folder);
        let other = path.with_file_name("DSC2.ARW");
        std::fs::write(sidecar(&other), r#"{"version": 1, "rating": 2, "edits": {}}"#).unwrap();
        let files = || std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        let mut library = Library::default();
        library.photo(&path);
        assert!(!library.has_new_card(), "looking is fine");
        library.photo(&path).edits = brighter(1.0);
        library.photo(&path).commit(&path).unwrap();
        assert!(library.has_new_card() && !library.has_new_card(), "only once");
        let both = [path.clone(), other.clone()];
        library.mark(&both, Change::Rating(5)).unwrap();
        library.change_together(both.to_vec(), None, |_, edits| edits.contrast = 7.0).unwrap();
        let import = Import { mark: mark(3, Flag::Pick), ..Default::default() };
        let third = path.with_file_name("DSC3.ARW");
        assert!(library.adopt(&[(third.clone(), import)]).failed.is_empty());
        assert_eq!(library.summary(&third).mark, mark(3, Flag::Pick));
        library.photo(&path).save_snapshot(&path, "Bright").unwrap();
        // What would only make sense in a file.
        assert!(library.label(&both, &Relabel::add(Kind::Album, "Best")).is_err());
        assert!(library.new_versions(&both).iter().all(Result::is_err));
        assert_eq!(files(), 1);
        assert!(!library.has_new_card() && !library.has_unsaved());
        assert!(library.news().is_empty(), "the index knows only what is in files");

        // They stay, also when many others are opened and when the card is gone.
        for i in 0..KEEP + 3 * SPARE {
            library.photo(&folder.0.join(format!("{i}.ARW")));
        }
        let away = folder.0.with_extension("away");
        std::fs::rename(&folder.0, &away).unwrap();
        library.photo(&path).edits.shadows = 3.0;
        library.photo(&path).commit(&path).unwrap();
        std::fs::rename(&away, &folder.0).unwrap();
        assert!(!library.has_unsaved());
        assert_eq!(library.photo(&path).edits, Edits { contrast: 7.0, shadows: 3.0, ..brighter(1.0) });
        library.photo(&path).undo(&path).unwrap();
        assert_eq!(library.photo(&path).edits, Edits { contrast: 7.0, ..brighter(1.0) });
        assert_eq!([&path, &other].map(|path| library.summary(path).mark.rating), [5, 5]);
        assert_eq!(files(), 1);
        assert_eq!(about(&other).unwrap().0.mark.rating, 2);
    }

    #[test]
    fn many_unsaved_photos_do_not_wait_one_by_one() {
        let folder = Folder::new("wait");
        let paths: Vec<_> = (0..20).map(|i| folder.0.join(format!("{i}.ARW"))).collect();
        let mut library = Library::default();
        for path in &paths {
            std::fs::create_dir(sidecar(path)).unwrap();
            library.photo(path).edits = brighter(1.0);
            assert!(library.photo(path).commit(path).is_err());
        }
        thread::sleep(Duration::from_millis(5));
        let lock = Lock::new().unwrap();
        let start = Instant::now();
        let error = library.save_again(Duration::from_millis(1)).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2));
        drop(lock);
        assert!(format!("{error:#}").contains("20 photos"), "{error:#}");
        assert!(library.save_again(Duration::from_secs(60)).is_ok(), "all of them have been tried just now");
        for path in &paths {
            std::fs::remove_dir(sidecar(path)).unwrap();
        }
        library.save_again(Duration::ZERO).unwrap();
        assert!(!library.has_unsaved() && paths.iter().all(|path| saved_edits(path).unwrap() == brighter(1.0)));
    }

    #[test]
    fn a_full_disk_is_recognized() {
        let full = || Err::<(), _>(std::io::Error::from(ErrorKind::StorageFull)).context("Can't write").context("Edits");
        assert!(is_disk_full(&full().unwrap_err()) && !is_disk_full(&anyhow!("full")));
    }

    #[test]
    fn only_old_drafts_of_latent_are_deleted() {
        let folder = Folder::new("drafts");
        // No process has a number like this.
        let gone = 4_294_967_291u32;
        let ours = [format!("DSC1.ARW.{gone}-7.tmp"), format!("DSC1.ARW.latent.{gone}-0.tmp")];
        let own = format!("DSC1.ARW.{}-7.tmp", std::process::id());
        let others = [
            own,
            "DSC1.ARW".into(),
            "DSC1.ARW.tmp".into(),
            format!("DSC1.ARW.{gone}-07.tmp"),
            format!("DSC1.ARW.0{gone}-7.tmp"),
            format!("DSC1.ARW.+{gone}-7.tmp"),
            format!("DSC1.ARW.{gone}-8.TMP"),
            format!("DSC1.ARW.{gone}-7-1.tmp"),
            format!("notes.txt.{gone}-7.tmp"),
            format!(".{gone}-7.tmp"),
        ];
        for name in ours.iter().chain(&others) {
            std::fs::write(folder.0.join(name), "").unwrap();
        }
        std::fs::create_dir(folder.0.join(format!("DSC2.ARW.{gone}-7.tmp"))).unwrap();
        let is_ours = |file: &Path| folder::is_photo(file) || photo_of(file).is_some();
        remove_drafts(&folder.0, SystemTime::now(), is_ours);
        assert_eq!(folder.files().len(), 13, "they are new");
        remove_drafts(&folder.0, SystemTime::now() + 2 * OLD_DRAFT, is_ours);
        assert_eq!(folder.files().len(), 11);
        assert!(others.iter().all(|name| folder.0.join(name).exists()));
        // Exactly what Latent makes.
        let (path, _) = temporary(&folder.photo()).unwrap();
        assert_eq!(draft_of(&path), Some((folder.photo(), std::process::id())));
    }

    /// `cargo test --release --lib what_a_save_costs -- --ignored --nocapture`
    #[test]
    #[ignore = "measures"]
    fn what_a_save_costs() {
        let folder = Folder::new("cost");
        let measure = |name: &str, work: &mut dyn FnMut(usize)| {
            let mut times: Vec<_> = (0..200).map(|i| {
                let start = Instant::now();
                work(i);
                start.elapsed()
            }).collect();
            times.sort_unstable();
            println!("{name}: {:.2?}, 95% below {:.2?}, at most {:.2?}", times[100], times[190], times[199]);
        };
        let mut library = Library::default();
        let path = folder.photo();
        measure("one save of an edit", &mut |i| {
            library.photo(&path).edits = brighter(i as f32 / 100.0 + 0.01);
            library.photo(&path).commit(&path).unwrap();
        });
        for size in [4_000, 380_000] {
            let text = vec![b'x'; size];
            measure(&format!("{size} bytes, flushed"), &mut |_| replace_file(&path, &text).unwrap());
            measure(&format!("{size} bytes, not flushed"), &mut |_| replace_quickly(&path, &text).unwrap());
        }
    }

    fn one_more(library: &mut Library, photo: &Path) -> PathBuf {
        library.new_versions(&[photo.to_owned()]).remove(0).unwrap()
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("latent-library-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn photo(&self) -> PathBuf {
            self.0.join("DSC1.ARW")
        }

        fn files(&self) -> Vec<OsString> {
            let files = std::fs::read_dir(&self.0).unwrap();
            let mut files: Vec<_> = files.map(|f| f.unwrap().file_name()).collect();
            // Each system lists them in an order of its own.
            files.sort();
            files
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn brighter(exposure: f32) -> Edits {
        Edits {
            exposure,
            ..Default::default()
        }
    }

    #[test]
    fn edits_survive_a_restart() {
        let folder = Folder::new("restart");
        let path = folder.photo();
        let edits = Edits {
            shadows: 33.0,
            temperature: -12.5,
            crop: Crop {
                turns: 1,
                angle: 2.5,
                perspective: Default::default(),
                rect: [0.1, 0.2, 0.8, 0.9],
            },
            ..brighter(0.35)
        };
        let mut library = Library::default();
        library.photo(&path).edits = edits.clone();
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(folder.files(), ["DSC1.ARW.latent"]);
        assert_eq!(Library::default().photo(&path).edits, edits);
    }

    #[test]
    fn undo_and_redo_are_saved_and_no_edits_means_no_file() {
        let folder = Folder::new("undo");
        let path = folder.photo();
        let mut photo = Photo::load(&path);
        for exposure in [1.0, 2.0] {
            photo.edits = brighter(exposure);
            photo.commit(&path).unwrap();
            photo.commit(&path).unwrap(); // nothing new: not an extra step
        }
        photo.undo(&path).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(1.0));
        photo.undo(&path).unwrap();
        assert!(folder.files().is_empty() && !photo.can_undo());
        photo.redo(&path).unwrap();
        photo.redo(&path).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(2.0));
        photo.undo(&path).unwrap();
        photo.edits = brighter(3.0);
        photo.commit(&path).unwrap();
        assert!(!photo.can_redo());
    }

    #[test]
    fn files_we_cannot_use_are_never_overwritten() {
        let folder = Folder::new("damaged");
        let path = folder.photo();
        for text in ["{ not json", r#"{"version": 99, "edits": {"exposure": 1}}"#] {
            std::fs::write(sidecar(&path), text).unwrap();
            let mut photo = Photo::load(&path);
            assert_eq!(photo.edits, Edits::default());
            photo.edits = brighter(1.0);
            assert!(photo.commit(&path).is_err());
            assert_eq!(std::fs::read_to_string(sidecar(&path)).unwrap(), text);
        }
    }

    #[test]
    fn missing_and_extreme_values_are_harmless() {
        let folder = Folder::new("extreme");
        let path = folder.photo();
        let text = r#"{"version": 1, "edits": {"exposure": 900, "future": true}}"#;
        std::fs::write(sidecar(&path), text).unwrap();
        // Finished before there was a lens correction, so it stays without.
        assert_eq!(Photo::load(&path).edits, Edits { lens: Lens::OFF, clip_highlights: true, plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..brighter(5.0) });
        std::fs::write(sidecar(&path), text.replace(": 1,", ": 6,")).unwrap();
        assert_eq!(Photo::load(&path).edits, Edits { plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..brighter(5.0) });
        std::fs::write(sidecar(&path), text.replace(": 1,", ": 7,")).unwrap();
        assert_eq!(Photo::load(&path).edits, Edits { plain_regions: true, fixed_basics: true, ..brighter(5.0) });
        std::fs::write(sidecar(&path), text.replace(": 1,", ": 9,")).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(5.0));
    }

    #[test]
    fn two_windows_do_not_overwrite_each_other() {
        let folder = Folder::new("two");
        let path = folder.photo();
        let one = std::slice::from_ref(&path);
        let [mut a, mut b] = [Library::default(), Library::default()];
        a.photo(&path);
        b.photo(&path).edits = brighter(1.0);
        b.photo(&path).commit(&path).unwrap();
        // Rating it doesn't bring back how it was before.
        a.mark(one, Change::Rating(4)).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(1.0));
        assert_eq!(a.photo(&path).edits, brighter(1.0));

        // Both change something at the same time.
        b.photo(&path).edits.contrast = 7.0;
        b.photo(&path).commit(&path).unwrap();
        a.photo(&path).edits.shadows = 9.0;
        a.photo(&path).commit(&path).unwrap();
        let both = Edits { contrast: 7.0, shadows: 9.0, ..brighter(1.0) };
        assert_eq!(Photo::load(&path).edits, both);
        assert_eq!(a.photo(&path).mark.rating, 4);
        // One step at a time.
        a.photo(&path).undo(&path).unwrap();
        assert_eq!(Photo::load(&path).edits, Edits { contrast: 7.0, ..brighter(1.0) });
        a.photo(&path).undo(&path).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(1.0));

        // The same setting: the last one counts, and the other isn't lost.
        b.refresh(&path).unwrap();
        b.photo(&path).edits = brighter(2.0);
        b.photo(&path).commit(&path).unwrap();
        a.photo(&path).edits = brighter(3.0);
        a.photo(&path).commit(&path).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(3.0));
        a.photo(&path).undo(&path).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(2.0));

        // Undo never takes back what nobody has seen in this window.
        assert!(b.photo(&path).edits == brighter(2.0));
        b.photo(&path).edits = brighter(4.0);
        b.photo(&path).commit(&path).unwrap();
        assert!(a.photo(&path).undo(&path).is_err());
        assert_eq!((a.photo(&path).edits.exposure, Photo::load(&path).edits.exposure), (4.0, 4.0));
        a.photo(&path).undo(&path).unwrap();
        assert_eq!(Photo::load(&path).edits, brighter(2.0));
    }

    #[test]
    fn windows_that_save_at_the_same_moment_keep_everything() {
        let folder = Folder::new("same-moment");
        let path = folder.photo();
        let changes: [fn(&mut Edits, f32); 3] =
            [|edits, v| edits.contrast = v, |edits, v| edits.shadows = v, |edits, v| edits.whites = v];
        thread::scope(|scope| {
            for change in changes {
                let path = &path;
                scope.spawn(move || {
                    let mut library = Library::default();
                    for i in 1..=40 {
                        change(&mut library.photo(path).edits, i as f32);
                        library.photo(path).commit(path).unwrap();
                    }
                });
            }
        });
        let edits = Photo::load(&path).edits;
        assert_eq!([edits.contrast, edits.shadows, edits.whites], [40.0; 3]);
        assert_eq!(folder.files().len(), 1);
    }

    #[test]
    fn snapshots_are_kept_apart_from_undo_and_shared_between_windows() {
        let folder = Folder::new("snapshots");
        let path = folder.photo();
        let names = |photo: &Photo| photo.snapshots().iter().map(|one| one.name.clone()).collect::<Vec<_>>();
        let version = || {
            let text = std::fs::read(sidecar(&path)).unwrap();
            serde_json::from_slice::<serde_json::Value>(&text).unwrap()["version"].clone()
        };
        let [mut a, mut b] = [Photo::load(&path), Photo::load(&path)];
        let older = |stops| Edits { clip_highlights: true, plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..brighter(stops) };
        a.edits = older(1.0);
        a.commit(&path).unwrap();
        assert_eq!(version(), 2, "older versions can still use it");
        a.save_snapshot(&path, "bright").unwrap();
        assert_eq!(version(), 3);
        b.save_snapshot(&path, "also").unwrap();
        a.undo(&path).unwrap();
        assert!(Photo::load(&path).edits == Edits::default());
        assert_eq!(names(&Photo::load(&path)), ["bright", "also"]);
        assert_eq!(names(&a), ["bright", "also"]);
        assert_eq!(a.snapshots()[0].edits, older(1.0));
        // The same name again replaces it.
        a.edits = older(2.0);
        a.commit(&path).unwrap();
        a.save_snapshot(&path, "bright").unwrap();
        assert_eq!(names(&a), ["bright", "also"]);
        assert_eq!(Photo::load(&path).snapshots()[0].edits, older(2.0));
        // Rating a photo that isn't open keeps them.
        Library::default().mark(std::slice::from_ref(&path), PICK).unwrap();
        a.remove_snapshot(&path, "also").unwrap();
        assert_eq!((names(&a), a.mark.flag), (vec!["bright".to_owned()], Flag::Pick));
        a.remove_snapshot(&path, "bright").unwrap();
        assert_eq!(version(), 2);
        // What can't be saved isn't shown as if it was.
        std::fs::write(sidecar(&path), "{ not json").unwrap();
        assert!(a.save_snapshot(&path, "new").is_err() && a.snapshots().is_empty());
    }

    #[test]
    fn an_open_photo_never_replaces_a_file_from_a_newer_version() {
        let folder = Folder::new("newer");
        let path = folder.photo();
        let mut library = Library::default();
        library.photo(&path);
        let text = r#"{"version": 99, "edits": {"exposure": 1}}"#;
        std::fs::write(sidecar(&path), text).unwrap();
        assert!(library.mark(std::slice::from_ref(&path), PICK).is_err());
        library.photo(&path).edits = brighter(2.0);
        assert!(library.photo(&path).commit(&path).is_err());
        assert_eq!(std::fs::read_to_string(sidecar(&path)).unwrap(), text);
    }

    #[test]
    fn what_could_not_be_saved_is_saved_later() {
        let folder = Folder::new("later");
        let path = folder.photo();
        let mut library = Library::default();
        // A folder in the place of the file.
        library.photo(&path).edits = brighter(1.0);
        std::fs::create_dir(sidecar(&path)).unwrap();
        assert!(library.photo(&path).commit(&path).is_err());
        assert!(library.has_unsaved());
        assert!(library.save_again(Duration::from_secs(60)).is_ok(), "too early");
        assert!(library.save_again(Duration::ZERO).is_err() && library.has_unsaved());
        // It is still there to be undone, and never dropped to save memory.
        assert!(library.photo(&path).can_undo());
        for i in 0..KEEP + 3 * SPARE {
            library.photo(&folder.0.join(format!("{i}.ARW")));
        }
        std::fs::remove_dir(sidecar(&path)).unwrap();
        library.save_again(Duration::ZERO).unwrap();
        assert!(!library.has_unsaved());
        assert_eq!(Photo::load(&path).edits, brighter(1.0));
    }

    #[test]
    fn a_missing_folder_does_not_undo_anything() {
        let folder = Folder::new("unplugged");
        let path = folder.photo();
        let mut library = Library::default();
        library.photo(&path).edits = brighter(1.0);
        library.photo(&path).commit(&path).unwrap();
        std::fs::remove_dir_all(&folder.0).unwrap();
        assert!(library.refresh(&path).is_err());
        assert_eq!(library.photo(&path).edits, brighter(1.0));
    }

    #[test]
    fn only_some_photos_stay_in_memory() {
        let folder = Folder::new("many");
        let path = |i: usize| folder.0.join(format!("{i}.ARW"));
        let mut library = Library::default();
        for i in 0..10 {
            library.photo(&path(i)).edits = brighter(1.0);
            library.photo(&path(i)).commit(&path(i)).unwrap();
        }
        for i in 10..KEEP * 3 {
            library.photo(&path(i));
            assert!(library.photos.len() <= KEEP + SPARE);
        }
        // Those with something to undo stay the longest.
        assert!((0..10).all(|i| library.photo(&path(i)).can_undo()));
        for i in 0..KEEP * 2 {
            library.photo(&path(i)).edits = brighter(2.0);
            library.photo(&path(i)).commit(&path(i)).unwrap();
        }
        assert!(library.photos.len() <= KEEP + SPARE);
        assert!(!library.photos.contains_key(&path(0)));
        assert!(library.summary(&path(0)).edited);
        assert_eq!(library.photo(&path(0)).edits, brighter(2.0));
    }

    #[test]
    fn versions_have_their_own_edits_and_file() {
        let folder = Folder::new("versions");
        let path = folder.photo();
        let mut library = Library::default();
        library.photo(&path).edits = brighter(1.0);
        library.photo(&path).commit(&path).unwrap();
        library.mark(&[path.clone()], Change::Rating(3)).unwrap();
        let second = one_more(&mut library, &path);
        assert_eq!((library.photo(&second).edits.clone(), library.summary(&second).mark.rating), (brighter(1.0), 3));
        library.photo(&second).edits = Edits::default();
        library.photo(&second).commit(&second).unwrap();
        library.mark(&[second.clone()], Change::Rating(0)).unwrap();
        let third = one_more(&mut library, &second);
        assert_eq!(library.photo(&path).edits, brighter(1.0));
        // Also one without any adjustments.
        assert_eq!(folder.files(), ["DSC1.ARW.2.latent", "DSC1.ARW.3.latent", "DSC1.ARW.latent"]);
        let stamp = library.stamp(&second);
        library.delete_version(&second, stamp).unwrap();
        assert!(library.delete_version(&path, None).is_err());
        assert_eq!(folder.files(), ["DSC1.ARW.3.latent", "DSC1.ARW.latent"]);
        assert_eq!(one_more(&mut library, &third), second, "its number is free again");
    }

    #[test]
    fn the_history_is_still_there_after_a_restart() {
        let folder = Folder::new("history");
        let path = folder.photo();
        let mut library = Library::default();
        for exposure in [1.0, 2.0, 3.0] {
            library.photo(&path).edits.exposure = exposure;
            library.photo(&path).commit(&path).unwrap();
        }
        library.photo(&path).edits = Edits::default();
        library.photo(&path).call_it("Reset");
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(folder.files().len(), 1, "even without adjustments");
        let steps = ["Exposure +1.00", "Exposure +2.00", "Exposure +3.00", "Reset"].map(String::from).to_vec();

        let mut library = Library::default();
        assert_eq!(library.photo(&path).history(), Shown { steps: steps.clone(), done: 4 });
        let states: Vec<_> = (0..=4).map(|done| library.photo(&path).after(done).exposure).collect();
        assert_eq!(states, [0.0, 1.0, 2.0, 3.0, 0.0]);
        library.photo(&path).go_to(&path, 1).unwrap();
        assert_eq!(library.photo(&path).edits, brighter(1.0));
        let states: Vec<_> = (0..=4).map(|done| library.photo(&path).after(done).exposure).collect();
        assert_eq!(states, [0.0, 1.0, 2.0, 3.0, 0.0]);

        let mut library = Library::default();
        assert_eq!(library.photo(&path).history(), Shown { steps, done: 1 });
        library.photo(&path).go_to(&path, 3).unwrap();
        assert_eq!(library.photo(&path).edits, brighter(3.0));
        // Stars don't lose it, also if nobody opened the photo.
        let mut library = Library::default();
        library.mark(&[path.clone()], Change::Rating(4)).unwrap();
        assert_eq!(library.photo(&path).history().done, 3);
        // Something new takes the place of what was taken back.
        library.photo(&path).edits.contrast = 5.0;
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(library.photo(&path).history().steps.len(), 4);
        assert_eq!(Library::default().photo(&path).history().steps[3], "Contrast +5");
        // Adjustments are worth more than their history.
        let text = std::fs::read_to_string(sidecar(&path)).unwrap();
        std::fs::write(sidecar(&path), text.replace("what", "why")).unwrap();
        let mut library = Library::default();
        assert_eq!((library.photo(&path).edits.contrast, library.photo(&path).history().done), (5.0, 0));
    }

    #[test]
    fn photos_that_were_changed_together_go_back_together() {
        let folder = Folder::new("together");
        let home = folder.0.clone();
        let path = move |i: usize| home.join(format!("DSC{i}.ARW"));
        let count = KEEP + SPARE + 50;
        let mut library = Library::default();
        library.photo(&path(1)).edits = Edits { contrast: 5.0, ..Default::default() };
        library.photo(&path(1)).commit(&path(1)).unwrap();
        // The open one has its change already.
        library.photo(&path(0)).edits = brighter(1.0);
        let start = Instant::now();
        library
            .change_together((0..count).map(&path).collect(), None, move |photo, edits| {
                if !photo.ends_with("DSC0.ARW") {
                    edits.exposure = 1.0;
                }
            })
            .unwrap();
        assert!(library.is_working() && folder.files().len() < count, "the window can go on meanwhile");
        // Whoever needs one gets it as it will be.
        assert_eq!(library.photo(&path(7)).edits, brighter(1.0));
        library.finish();
        assert!(!library.is_working() && library.photos.len() <= KEEP + 1);
        println!("{count} photos in {:?}", start.elapsed());
        assert_eq!(folder.files().len(), count);
        assert_eq!(library.photo(&path(1)).edits, Edits { contrast: 5.0, ..brighter(1.0) });
        // None is forgotten while it can be taken back.
        library.photo(&path(count));
        // This one has gone on alone.
        library.photo(&path(2)).edits = brighter(2.0);
        library.photo(&path(2)).commit(&path(2)).unwrap();
        assert_eq!(library.go(&path(0), Way::Undo).unwrap(), count - 1);
        library.finish();
        assert_eq!(folder.files().len(), 2, "the others have no adjustments and no file");
        assert_eq!(library.photo(&path(1)).edits.exposure, 0.0);
        assert_eq!(library.photo(&path(2)).edits, brighter(2.0));
        assert_eq!(library.go(&path(3), Way::Redo).unwrap(), count - 1);
        library.finish();
        assert_eq!(library.photo(&path(0)).edits, brighter(1.0));
        assert_eq!(library.go(&path(2), Way::Undo).unwrap(), 1);
        assert_eq!(library.go(&path(2), Way::Undo).unwrap(), count);
        library.finish();
        assert_eq!(folder.files().len(), 1);

        // Nothing is done to a file that can't be read.
        let damaged = path(count + 1);
        std::fs::write(sidecar(&damaged), "{ not json").unwrap();
        let result = library.change_together(vec![damaged.clone(), path(5)], None, |_, edits| edits.exposure = 3.0);
        assert!(result.is_err() && library.photo(&damaged).edits == Edits::default());
        assert_eq!(std::fs::read(sidecar(&damaged)).unwrap(), b"{ not json");
        assert_eq!(library.photo(&path(5)).edits, brighter(3.0));
    }

    #[test]
    fn steps_with_several_photos_are_known_after_they_were_out_of_memory() {
        let folder = Folder::new("grouped");
        let path = |i: usize| folder.0.join(format!("DSC{i}.ARW"));
        let mut library = Library::default();
        for value in [1.0, 2.0] {
            let photos = (0..3).map(|i| path(i + value as usize * 10)).chain([path(0), path(1)]).collect();
            library.change_together(photos, None, move |_, edits| edits.exposure += value).unwrap();
        }
        // Not the latest one, and one of them was gone for a while.
        library.photos.remove(&path(11));
        assert_eq!(library.go(&path(10), Way::Undo).unwrap(), 3);
        assert_eq!(library.photo(&path(11)).edits.exposure, 0.0);
        assert_eq!(library.photo(&path(0)).edits.exposure, 3.0, "it has gone on");
        // Another start doesn't know which ones they were, so it's only this one.
        let mut library = Library::default();
        assert_eq!(library.go(&path(0), Way::Undo).unwrap(), 1);
        assert_eq!((library.photo(&path(0)).edits.exposure, library.photo(&path(1)).edits.exposure), (1.0, 3.0));
    }

    #[test]
    fn stars_keep_the_history_of_another_window_and_what_was_undone() {
        let folder = Folder::new("both");
        let path = folder.photo();
        let mut here = Library::default();
        let change = |library: &mut Library, value: f32| {
            library.photo(&path).edits.exposure = value;
            library.photo(&path).commit(&path).unwrap();
        };
        change(&mut here, 1.0);
        let mut there = Library::default();
        // Ends as it was here, which is no reason to forget how it got there.
        for value in [2.0, 3.0, 1.0] {
            change(&mut there, value);
        }
        here.mark(&[path.clone()], Change::Rating(3)).unwrap();
        for mut library in [here, Library::default()] {
            assert_eq!(library.photo(&path).history().done, 4);
        }
        let mut library = Library::default();
        library.photo(&path).go_to(&path, 0).unwrap();
        let mut library = Library::default();
        assert_eq!(library.photo(&path).history().steps.len(), 4, "the stars keep the file, and that keeps the steps");
        library.photo(&path).go_to(&path, 2).unwrap();
        assert_eq!(library.photo(&path).edits, brighter(2.0));
        library.photo(&path).go_to(&path, 0).unwrap();
        library.mark(&[path.clone()], Change::Rating(0)).unwrap();
        assert!(folder.files().is_empty(), "nothing is left to keep");
    }

    #[test]
    fn older_versions_leave_masks_alone_that_they_do_not_know() {
        let folder = Folder::new("unknown-masks");
        let path = folder.photo();
        let version = || {
            let text = std::fs::read_to_string(sidecar(&path)).unwrap();
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["version"].as_u64().unwrap() as u32
        };
        let with = |adjust| {
            let masks = crate::mask::Masks::new(vec![Mask { adjust, ..Default::default() }]);
            Edits { masks, clip_highlights: true, plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..Default::default() }
        };
        let mut library = Library::default();
        library.photo(&path).edits = with(crate::mask::Adjust { exposure: 1.0, ..Default::default() });
        library.photo(&path).commit(&path).unwrap();
        assert!(version() < MASK_VERSION);
        library.photo(&path).edits = with(crate::mask::Adjust { hue: 10.0, ..Default::default() });
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(version(), MASK_VERSION);
        library.photo(&path).save_snapshot(&path, "Green").unwrap();
        library.photo(&path).edits = with(crate::mask::Adjust { exposure: 1.0, ..Default::default() });
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(version(), MASK_VERSION, "a snapshot has one");
        library.photo(&path).edits = Edits { plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..brighter(1.0) };
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(version(), RECOVERY_VERSION, "they would show it differently");
        assert!(!Photo::load(&path).edits.clip_highlights);
        library.photo(&path).edits = Edits { plain_regions: true, fixed_basics: true, ..brighter(1.0) };
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(version(), BASICS_VERSION, "this too");
        assert!(Photo::load(&path).edits.plain_regions && Photo::load(&path).edits.fixed_basics);
        let mut film = Edits { plain_regions: true, fixed_basics: true, ..brighter(1.0) };
        film.style.profile = crate::edits::Name::new("film:kodak_portra_400");
        film.style.film.exposure = 2.0;
        library.photo(&path).edits = film.clone();
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(version(), FILM_VERSION, "they would drop its exposure");
        assert_eq!(Photo::load(&path).edits.style, film.style);
        library.photo(&path).edits = brighter(1.0);
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(version(), REGIONS_VERSION, "they would flatten it");
        assert_eq!(Photo::load(&path).edits, brighter(1.0));

        // Inverted ones and copies are nothing new. Names and masks in others are.
        let shape = |x: f32| mask::Shape::Linear { full: [x, 0.5], none: [0.9, 0.5] };
        let part = |how, x| mask::Part { how, inverted: false, shape: shape(x) };
        let mut one = Mask { parts: vec![part(How::Add, 0.1), part(How::Subtract, 0.2)], ..Default::default() };
        one.invert();
        let mut save = |masks: Vec<Mask>| {
            library.photo(&path).edits = Edits { masks: mask::Masks::new(masks), ..Default::default() };
            library.photo(&path).commit(&path).unwrap();
            assert_eq!(Photo::load(&path).edits, library.photo(&path).edits);
            version()
        };
        assert_eq!(save(vec![one.clone(), one.copied()]), REGIONS_VERSION);
        assert_eq!(save(vec![Mask { name: "Face".into(), ..one.clone() }]), GROUP_VERSION, "they would drop the name");
        let mut both = one.clone();
        assert!(both.combine(How::Intersect, &one));
        assert_eq!(save(vec![both]), GROUP_VERSION, "they can't read it");
        assert_eq!(save(vec![one]), REGIONS_VERSION);

        // Spots only if they are removed in the new way.
        use crate::heal::{NEWEST, Repair, Spot, Spots};
        let old = Spot { dabs: Arc::new(vec![[0.5, 0.5]]), radius: 0.01, ..Default::default() };
        let new = Spot { method: NEWEST, ..old.clone() };
        let mut save = |spot: &Spot| {
            library.photo(&path).edits = Edits { spots: Spots::new(vec![spot.clone()]), ..Default::default() };
            library.photo(&path).commit(&path).unwrap();
            assert_eq!(Photo::load(&path).edits, library.photo(&path).edits);
            version()
        };
        assert_eq!(save(&old), REGIONS_VERSION);
        assert_eq!(save(&Spot { repair: Repair::Heal, ..new.clone() }), REGIONS_VERSION);
        assert_eq!(save(&new), REMOVE_VERSION, "they would put something else there");
        library.photo(&path).save_snapshot(&path, "Clean").unwrap();
        library.photo(&path).edits = brighter(1.0);
        library.photo(&path).commit(&path).unwrap();
        assert_eq!(version(), REMOVE_VERSION, "a snapshot has one");
    }

    #[test]
    fn masks_from_before_they_had_names_look_the_same() {
        let folder = Folder::new("old-masks");
        let path = folder.photo();
        // As 1.3.0 wrote it.
        let text = r#"{"version": 9, "edits": {"exposure": 0.5, "masks": [{"on": true, "amount": 100.0, "parts": [
            {"how": "Add", "inverted": false, "shape": {"Linear": {"full": [0.2, 0.5], "none": [0.8, 0.5]}}},
            {"how": "Subtract", "inverted": true, "shape": {"Radial": {"center": [0.5, 0.5], "radii": [0.2, 0.3], "angle": 0.0, "feather": 50.0}}}
        ], "adjust": {"exposure": 1.0}, "found": {"of": 5, "sure": 1.0}}]}}"#;
        std::fs::write(sidecar(&path), text).unwrap();
        let edits = Photo::load(&path).edits;
        let radial = mask::Radial { center: [0.5, 0.5], radii: [0.2, 0.3], angle: 0.0, feather: 50.0 };
        let parts = vec![
            mask::Part { how: How::Add, inverted: false, shape: mask::Shape::Linear { full: [0.2, 0.5], none: [0.8, 0.5] } },
            mask::Part { how: How::Subtract, inverted: true, shape: mask::Shape::Radial(radial) },
        ];
        let adjust = mask::Adjust { exposure: 1.0, ..Default::default() };
        let found = Some(mask::Found { of: 5, sure: 1.0 });
        let masks = mask::Masks::new(vec![Mask { parts, adjust, found, ..Default::default() }]);
        assert_eq!(edits, Edits { exposure: 0.5, masks, ..Default::default() });
        // Only in both, as it was drawn then: 1 minus the inverted one.
        let weights = mask::draw(&edits.masks[0].parts, [90, 60], Default::default(), None);
        assert_eq!([weights[30 * 90 + 2], weights[30 * 90 + 88]], [0, 0]);
        assert!(weights[30 * 90 + 45].abs_diff(127) < 6);
        // It stays readable for 1.3.0 as long as nothing new is in it.
        let mut library = Library::default();
        library.photo(&path).edits.contrast = 5.0;
        library.photo(&path).commit(&path).unwrap();
        let text = std::fs::read_to_string(sidecar(&path)).unwrap();
        assert!(text.contains("\"version\": 9") && !text.contains("\"name\""));
    }

    #[test]
    fn a_version_is_only_deleted_if_it_is_the_one_that_was_shown() {
        let folder = Folder::new("stale");
        let path = folder.photo();
        let (mut here, mut there) = (Library::default(), Library::default());
        let version = one_more(&mut here, &path);
        let seen = here.stamp(&version);
        let stamp = there.stamp(&version);
        there.delete_version(&version, stamp).unwrap();
        assert_eq!(one_more(&mut there, &path), version);
        there.photo(&version).edits = brighter(2.0);
        there.photo(&version).commit(&version).unwrap();
        assert!(here.delete_version(&version, seen).is_err());
        assert_eq!(saved_edits(&version).unwrap(), brighter(2.0));
        // Several of the same photo get numbers of their own.
        let made = here.new_versions(&[path.clone(), version.clone(), path.clone()]);
        let made: Vec<_> = made.into_iter().map(Result::unwrap).collect();
        assert_eq!(made, [3, 4, 5].map(|number| versions::path(&path, number)));
        assert_eq!(saved_edits(&made[1]).unwrap(), brighter(2.0));
    }

    #[test]
    fn imports_can_be_undone_and_do_not_bring_back_what_was_deleted() {
        let folder = Folder::new("adopt");
        let path = folder.photo();
        let masks = crate::mask::Masks::new(vec![Default::default()]);
        let edits = Edits { masks, ..brighter(1.0) };
        let import = Import { edits: Some(edits.clone()), ..Default::default() };
        let imports = [(path.clone(), import)];
        let mut library = Library::default();
        let adopted = library.adopt(&imports);
        assert_eq!((adopted.adopted, adopted.kept, adopted.failed.len()), (1, 0, 0));
        assert!(library.photos.is_empty());
        assert_eq!(library.photo(&path).edits, edits);
        library.photo(&path).undo(&path).unwrap();
        assert_eq!(library.photo(&path).edits, Edits::default());
        library.photo(&path).redo(&path).unwrap();

        library.photo(&path).edits.masks = Default::default();
        library.photo(&path).commit(&path).unwrap();
        for mut library in [library, Library::default()] {
            let adopted = library.adopt(&imports);
            assert_eq!((adopted.adopted, adopted.kept), (0, 1));
            assert_eq!(library.photo(&path).edits, brighter(1.0));
        }
        // Keywords only if there are none, and not again after they were taken away and others added.
        let words = |list: &[&str]| -> BTreeSet<String> { list.iter().map(|word| (*word).to_owned()).collect() };
        let imports = [(path.clone(), Import { keywords: words(&["rabbit", "hat"]), ..Default::default() })];
        let mut library = Library::default();
        for is_open in [true, false] {
            if is_open {
                library.photo(&path);
            }
            let adopted = library.adopt(&imports);
            assert_eq!((adopted.adopted, adopted.kept, adopted.labeled), (0, 0, 1));
            assert_eq!(about(&path).unwrap().1.keywords, words(&["hat", "rabbit"]));
            library.label(&[path.clone()], &Relabel::remove(Kind::Keyword, "hat")).unwrap();
            assert_eq!(library.adopt(&imports).labeled, 0);
            assert_eq!(about(&path).unwrap().1.keywords, words(&["rabbit"]));
            library.label(&[path.clone()], &Relabel::remove(Kind::Keyword, "rabbit")).unwrap();
            library = Library::default();
        }

        std::fs::write(sidecar(&path), "{ not json").unwrap();
        let adopted = Library::default().adopt(&imports);
        assert_eq!((adopted.adopted, adopted.failed.len()), (0, 1));
    }

    #[test]
    fn saving_leaves_other_files_alone() {
        let folder = Folder::new("temporary");
        let path = folder.0.join("a.jpg");
        let other = folder.0.join("a.jpg.tmp");
        std::fs::write(&other, "mine").unwrap();
        replace_file(&path, b"new").unwrap();
        assert!(replace_with(&path, |_| bail!("full")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read(&other).unwrap(), b"mine");
        assert_eq!(folder.files().len(), 2);
        // Many at once.
        (0..64).into_par_iter().for_each(|i: u8| replace_file(&path, &[i; 5000]).unwrap());
        let last = std::fs::read(&path).unwrap();
        assert!(last.len() == 5000 && last.iter().all(|v| *v == last[0]));
        assert_eq!(folder.files().len(), 2);
    }

    const PICK: Change = Change::Flag(Flag::Pick);

    fn mark(rating: u8, flag: Flag) -> Mark {
        Mark { rating, flag }
    }

    /// Wait for the background reader.
    fn wait(library: &mut Library) {
        let start = std::time::Instant::now();
        while library.is_reading() && start.elapsed().as_secs() < 5 {
            library.receive();
            thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!library.is_reading());
    }

    #[test]
    fn ratings_are_saved_apart_from_the_edits() {
        let folder = Folder::new("rating");
        let path = folder.photo();
        let one = std::slice::from_ref(&path);
        let mut library = Library::default();
        library.photo(&path).edits = brighter(1.0);
        library.photo(&path).commit(&path).unwrap();
        library.mark(one, Change::Rating(4)).unwrap();
        library.mark(one, PICK).unwrap();
        // Undo doesn't touch them.
        library.photo(&path).undo(&path).unwrap();
        assert!(!library.photo(&path).can_undo());
        let again = Library::default().photo(&path).saved();
        assert_eq!(
            (again.mark, again.edits),
            (mark(4, Flag::Pick), Edits::default())
        );
        // Neither does a change that isn't finished get saved with a rating.
        library.photo(&path).edits = brighter(2.0);
        library.mark(one, Change::Rating(5)).unwrap();
        assert_eq!(Photo::load(&path).edits, Edits::default());
        library.photo(&path).edits = Edits::default();
        library.mark(one, Change::Rating(0)).unwrap();
        assert_eq!(folder.files().len(), 1);
        library.mark(one, Change::Flag(Flag::None)).unwrap();
        assert!(folder.files().is_empty());
    }

    #[test]
    fn keywords_and_albums_stay_with_the_photo_and_older_versions_leave_them_alone() {
        let folder = Folder::new("labels");
        let photo = folder.photo();
        let other = folder.0.join("DSC2.ARW");
        let both = [photo.clone(), other.clone()];
        let mut library = Library::default();
        library.photo(&photo).edits = brighter(1.0);
        library.photo(&photo).commit(&photo).unwrap();
        library.news();
        library.label(&both, &Relabel::add(Kind::Album, "Best of 2026")).unwrap();
        library.label(&both[..1], &Relabel::add(Kind::Keyword, "rabbit")).unwrap();
        let news = library.news();
        assert_eq!(news.len(), 2);
        assert!(news[&photo].1.keywords.contains("rabbit") && news[&photo].0.edited);
        assert!(library.news().is_empty());

        // Undo and copying settings don't touch them.
        library.photo(&photo).undo(&photo).unwrap();
        let version = |photo: &Path| {
            let text = std::fs::read(sidecar(photo)).unwrap();
            serde_json::from_slice::<serde_json::Value>(&text).unwrap()["version"].clone()
        };
        assert_eq!(version(&photo), REGIONS_VERSION, "redo brings back what older ones would show differently");
        let (summary, labels) = about(&photo).unwrap();
        assert!(!summary.edited && labels.albums.contains("Best of 2026") && labels.keywords.len() == 1);

        // Another window adds one while this one has the photo open.
        Library::default().label(&both, &Relabel::add(Kind::Keyword, "hat")).unwrap();
        let rename = Relabel { kind: Kind::Album, remove: Some("Best of 2026".into()), add: Some("Best".into()) };
        library.label(&both, &rename).unwrap();
        let rename = Relabel { kind: Kind::Album, remove: Some("Missing".into()), add: Some("New".into()) };
        library.label(&both, &rename).unwrap();
        let labels = about(&photo).unwrap().1;
        assert_eq!(labels.keywords.iter().collect::<Vec<_>>(), ["hat", "rabbit"]);
        assert_eq!(labels.albums.iter().collect::<Vec<_>>(), ["Best"]);

        // Nothing is left of a photo that has nothing.
        for relabel in [Relabel::remove(Kind::Album, "Best"), Relabel::remove(Kind::Keyword, "hat")] {
            library.label(&both[1..], &relabel).unwrap();
        }
        assert!(!sidecar(&other).exists() && sidecar(&photo).exists());
    }

    #[test]
    fn ratings_of_photos_that_were_never_opened_keep_their_edits() {
        let folder = Folder::new("unopened");
        let paths = ["a.ARW", "b.ARW"].map(|name| folder.0.join(name));
        let mut photo = Photo::load(&paths[0]);
        photo.edits = brighter(1.0);
        photo.commit(&paths[0]).unwrap();
        let mut library = Library::default();
        let before = library.changes();
        library.mark(&paths, Change::Rating(3)).unwrap();
        assert!(library.photos.is_empty() && library.changes() > before);
        for (path, edited) in paths.iter().zip([true, false]) {
            let expected = Summary {
                mark: mark(3, Flag::None),
                edited,
                unsure: false,
            };
            assert_eq!(library.summary(path), expected);
            assert_eq!(Photo::load(path).saved().summary(), expected);
        }
        assert_eq!(Photo::load(&paths[0]).edits, brighter(1.0));
    }

    #[test]
    fn files_from_before_and_after_this_version() {
        let folder = Folder::new("old");
        let path = folder.photo();
        let load = |text: &str| {
            std::fs::write(sidecar(&path), text).unwrap();
            Photo::load(&path)
        };
        let old = load(r#"{"version": 1, "edits": {"exposure": 1}}"#);
        // There was no lens correction yet, and what the sensor clipped was thrown away.
        let expected = Edits { lens: Lens::OFF, clip_highlights: true, plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..brighter(1.0) };
        assert_eq!((old.mark, old.edits), (Mark::default(), expected));
        let newer = load(r#"{"version": 5, "edits": {"exposure": 1}, "snapshots": [{"name": "A", "edits": {"contrast": 1}}]}"#);
        assert_eq!(newer.edits, Edits { clip_highlights: true, plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..brighter(1.0) });
        assert!(newer.snapshots[0].edits.clip_highlights && newer.snapshots[0].edits.plain_color);
        // Then highlights were recovered, but nothing was sharpened by itself.
        let newer = load(r#"{"version": 6, "edits": {"exposure": 1}, "snapshots": [{"name": "A", "edits": {"contrast": 1}}]}"#);
        assert_eq!(newer.edits, Edits { plain_regions: true, fixed_basics: true, plain_sharpness: true, plain_color: true, ..brighter(1.0) });
        assert!(!newer.snapshots[0].edits.clip_highlights && newer.snapshots[0].edits.plain_color);
        let rated = load(r#"{"version": 6, "rating": 3, "edits": {}}"#);
        assert!(!rated.edits.plain_color, "nobody has edited it");
        let much = load(r#"{"version": 1, "rating": 77, "flag": "reject", "label": "red"}"#);
        assert_eq!(much.mark, mark(5, Flag::Reject));
        assert!(!much.saved().summary().edited);
        assert!(much.edits.lens.on, "nobody has edited it");
    }

    #[test]
    fn what_undo_brings_back_looks_as_it_did() {
        let folder = Folder::new("old-undo");
        let path = folder.photo();
        let version = || {
            let text = std::fs::read(sidecar(&path)).unwrap();
            serde_json::from_slice::<serde_json::Value>(&text).unwrap()["version"].as_u64().unwrap() as u32
        };
        let dark = Edits { highlights: -50.0, ..Default::default() };
        let old = |edits: &Edits| Edits { plain_regions: true, fixed_basics: true, ..edits.clone() };
        // 1.2.1 wrote this for a slider that was moved and moved back.
        let steps = History { undo: vec![Step::back(&Edits::default(), &dark, None, 0), Step::back(&dark, &Edits::default(), None, 0)], redo: vec![] };
        let text = serde_json::json!({"version": 2, "edits": {}, "history": steps.text().0}).to_string();
        std::fs::write(sidecar(&path), &text).unwrap();
        assert!(!Library::default().summary(&path).edited);
        let mut photo = Photo::load(&path);
        assert!(!photo.saved().summary().edited, "nothing is left of it");
        photo.undo(&path).unwrap();
        assert_eq!(photo.edits, old(&dark));
        assert_eq!(version(), BASICS_VERSION);
        assert_eq!(Photo::load(&path).edits, old(&dark));
        // Edits from Lightroom may still take its place.
        std::fs::write(sidecar(&path), &text).unwrap();
        let import = Import { edits: Some(brighter(1.0)), ..Default::default() };
        assert_eq!(Library::default().adopt(&[(path.clone(), import)]).adopted, 1);
        assert_eq!(Photo::load(&path).edits, brighter(1.0));

        // The same with redo.
        let steps = History { undo: vec![], redo: vec![Step::back(&dark, &Edits::default(), None, 0)] };
        let text = serde_json::json!({"version": 2, "rating": 3, "edits": {}, "history": steps.text().0}).to_string();
        std::fs::write(sidecar(&path), text).unwrap();
        let mut photo = Photo::load(&path);
        photo.redo(&path).unwrap();
        assert_eq!(photo.edits, old(&dark));

        // Nobody has done anything here.
        std::fs::write(sidecar(&path), r#"{"version": 2, "rating": 3, "edits": {}}"#).unwrap();
        let mut photo = Photo::load(&path);
        assert_eq!(photo.edits, Edits::default());
        // And what is done now stays the way it is now, also after it was taken back and read again.
        photo.edits = dark.clone();
        photo.commit(&path).unwrap();
        photo.edits = Edits::default();
        photo.commit(&path).unwrap();
        assert_eq!(version(), REGIONS_VERSION);
        let mut photo = Photo::load(&path);
        assert_eq!(photo.edits, Edits::default());
        photo.undo(&path).unwrap();
        assert_eq!(photo.edits, dark);
    }

    #[test]
    fn damaged_files_are_not_rated_over() {
        let folder = Folder::new("damaged-rating");
        let path = folder.photo();
        let one = std::slice::from_ref(&path);
        for text in [
            "{ not json",
            r#"{"version": 99, "rating": 2}"#,
            r#"{"version": 1, "flag": "?"}"#,
        ] {
            std::fs::write(sidecar(&path), text).unwrap();
            let mut library = Library::default();
            for _ in ["not opened", "opened"] {
                assert!(library.mark(one, PICK).is_err());
                assert_eq!(library.summary(&path), Summary::default());
                assert_eq!(std::fs::read_to_string(sidecar(&path)).unwrap(), text);
                library.photo(&path);
            }
        }
    }

    #[test]
    fn a_folder_is_read_in_the_background_and_only_once() {
        let folder = Folder::new("list");
        let path = folder.photo();
        let stamp = |at: u64| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at);
        let set = |rating| {
            let saved = Saved {
                mark: mark(rating, Flag::None),
                ..Default::default()
            };
            write(&Lock::new().unwrap(), &path, saved).unwrap();
        };
        let mut library = Library::default();
        let list = |library: &mut Library, at| {
            library.list(&folder.0, vec![(path.clone(), stamp(at))], || {});
        };
        set(2);
        list(&mut library, 1);
        assert_eq!(library.summary(&path), Summary::default());
        wait(&mut library);
        assert_eq!(library.summary(&path).mark.rating, 2);
        set(3);
        list(&mut library, 1); // looks unchanged
        assert!(!library.is_reading());
        list(&mut library, 2);
        assert_eq!(
            library.summary(&path).mark.rating,
            2,
            "the old one until it is read"
        );
        // A rating that is given before the reader is done wins.
        library
            .mark(std::slice::from_ref(&path), Change::Rating(5))
            .unwrap();
        thread::sleep(std::time::Duration::from_millis(50));
        library.receive();
        assert_eq!(library.summary(&path).mark.rating, 5);
        library.list(&folder.0, vec![], || {});
        assert_eq!(library.summary(&path), Summary::default());
    }
}
