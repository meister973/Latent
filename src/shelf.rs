//! Finds the profiles, presets and LUTs that Lightroom, Photoshop and others have installed, and
//! keeps the few that are in use in memory. Nothing is copied or changed.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};

use crate::{
    edits::Name,
    film,
    presets::{self, Preset},
    profile::{self, CameraProfile, Creative, Title},
    system,
    table::Cube,
};

/// How many files of each kind stay in memory.
const KEEP: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Profile,
    Preset,
    Lut,
    /// Part of the program, so not among [`items`].
    Film,
}

/// Something to choose.
#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub group: String,
    pub name: String,
    /// What to write into [`crate::edits::Style`], or the file of a preset.
    pub key: Name,
    sort: String,
    uuid: String,
    /// For this camera only.
    camera: Option<String>,
}

impl Item {
    /// `camera` as in [`crate::raw::ColorParams`].
    pub fn suits(&self, camera: Name) -> bool {
        let wanted = self.camera.as_ref();
        wanted.is_none_or(|wanted| simple(wanted) == simple(camera.get()))
    }
}

/// Everything except camera profiles, which [`camera_profiles`] finds. Reads all files the first
/// time, which takes a moment.
pub fn items() -> Arc<[Item]> {
    let mut items = lock(&ITEMS);
    items.get_or_insert_with(|| find_items().into()).clone()
}

/// Without waiting for [`items`].
pub fn items_if_ready() -> Option<Arc<[Item]>> {
    ITEMS.try_lock().ok()?.clone()
}

static ITEMS: Mutex<Option<Arc<[Item]>>> = Mutex::new(None);

/// The folder for the user's own files.
pub fn own_folder() -> Option<PathBuf> {
    Some(system::own_folder()?.join("Looks"))
}

pub(crate) fn environment(name: &str, below: &str) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os(name)?).join(below))
}

#[cfg(windows)]
pub(crate) fn camera_raw() -> Vec<PathBuf> {
    let below = r"Adobe\CameraRaw";
    ["ProgramData", "APPDATA"].into_iter().filter_map(|name| environment(name, below)).collect()
}

#[cfg(not(windows))]
pub(crate) fn camera_raw() -> Vec<PathBuf> {
    let below = "Library/Application Support/Adobe/CameraRaw";
    let mut all = vec![Path::new("/").join(below)];
    all.extend(environment("HOME", below));
    all
}

/// Where the newer Lightroom keeps what belongs to an account.
pub(crate) fn lightroom_data() -> Option<PathBuf> {
    match system::MAC {
        true => environment("HOME", "Library/Application Support/Adobe/Lightroom CC/Data"),
        false => environment("LOCALAPPDATA", r"Adobe\Lightroom CC\Data"),
    }
}

/// The folder that has a folder for each of Adobe's programs.
pub(crate) fn adobe_programs() -> Option<PathBuf> {
    if system::MAC { Some("/Applications".into()) } else { environment("ProgramFiles", "Adobe") }
}

/// Folders below `from` that match, or nothing.
pub(crate) fn folders(from: Option<PathBuf>, matches: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let entries = from.and_then(|from| std::fs::read_dir(from).ok());
    let folders = entries.into_iter().flatten().flatten().filter(|entry| {
        matches(&entry.file_name().to_string_lossy())
    });
    folders.map(|entry| entry.path()).collect()
}

/// All files below `folder`, except in links that could lead in circles.
pub(crate) fn files(folder: &Path, depth: usize) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .flat_map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_file() => vec![entry.path()],
            Ok(kind) if kind.is_dir() && depth > 0 => files(&entry.path(), depth - 1),
            _ => Vec::new(),
        })
        .collect()
}

fn extension(path: &Path) -> String {
    path.extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn find_items() -> Vec<Item> {
    let mut settings: Vec<PathBuf> = camera_raw().iter().map(|base| base.join("Settings")).collect();
    // Synced by the newer Lightroom, one folder per account.
    let accounts = folders(lightroom_data(), |_| true);
    settings.extend(accounts.into_iter().map(|account| account.join("cr_settings")));

    let adobe = folders(adobe_programs(), |name| name.contains("Photoshop"));
    let dxo = folders(environment("ProgramFiles", "DxO"), |name| name.contains("PhotoLab"));
    let resolve = match system::MAC {
        true => Some("/Library/Application Support/Blackmagic Design/DaVinci Resolve/LUT".into()),
        false => environment("ProgramData", r"Blackmagic Design\DaVinci Resolve\Support\LUT"),
    };
    // The rest of Resolve's folders converts between formats of video cameras.
    let resolve = folders(resolve, |name| {
        matches!(name, "Film Looks" | "Sony") || name.to_lowercase().ends_with(".cube")
    });
    let mut luts: Vec<(String, PathBuf)> = Vec::new();
    luts.extend(adobe.into_iter().map(|p| ("Photoshop".into(), p.join("Presets").join("3DLUTs"))));
    luts.extend(dxo.into_iter().map(|p| ("DxO PhotoLab".into(), p.join("Lut"))));
    luts.extend(resolve.into_iter().map(|p| ("DaVinci Resolve".into(), p)));
    let own = own_folder().map(|own| own_presets(&own)).unwrap_or_default();
    if let Some(own) = own_folder() {
        settings.push(own.clone());
        luts.push(("My LUTs".into(), own));
    }

    let xmp: Vec<PathBuf> = settings
        .iter()
        .flat_map(|folder| files(folder, 8))
        .filter(|path| extension(path) == "xmp")
        .collect();
    let read = |path: &PathBuf| {
        let bytes = profile::read(path).ok()?;
        let title = Title::parse(&String::from_utf8_lossy(&bytes))?;
        let group = if title.group.is_empty() { "Other" } else { &title.group };
        title.supported.then(|| Item {
            kind: if title.is_preset { Kind::Preset } else { Kind::Profile },
            group: group.into(),
            name: title.name,
            key: Name::new(&path.to_string_lossy()),
            sort: title.sort,
            uuid: title.uuid,
            camera: title.camera,
        })
    };
    // Not with rayon: whoever waits for the list may be one of its threads, and if all of them
    // wait, nobody is left to read.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    let mut items: Vec<Item> = std::thread::scope(|scope| {
        let parts = xmp.chunks(xmp.len().div_ceil(threads).max(1));
        let read = &read;
        let read = parts.map(|part| scope.spawn(move || part.iter().filter_map(read).collect::<Vec<_>>()));
        let read: Vec<_> = read.collect();
        read.into_iter().flat_map(|part| part.join().unwrap_or_default()).collect()
    });
    for (group, folder) in luts {
        for path in files(&folder, 3) {
            if !matches!(&*extension(&path), "cube" | "3dl") {
                continue;
            }
            items.push(Item {
                kind: Kind::Lut,
                group: group.clone(),
                name: stem(&path),
                key: Name::new(&path.to_string_lossy()),
                sort: stem(&path),
                uuid: String::new(),
                camera: None,
            });
        }
    }
    // The same profile is often installed more than once.
    let mut seen = HashSet::new();
    items.retain(|item| {
        let place = (item.kind, item.group.clone(), item.name.clone(), item.camera.clone());
        seen.insert(place)
    });
    items.extend(own);
    sort(&mut items);
    items
}

/// What was made in Latent comes first.
fn sort(items: &mut [Item]) {
    let own: HashSet<String> =
        items.iter().filter(|item| presets::is_own(item.key)).map(|item| item.group.to_lowercase()).collect();
    items.sort_by_cached_key(|item| {
        let group = item.group.to_lowercase();
        (!own.contains(&group), group, item.sort.to_lowercase())
    });
}

fn own_presets(folder: &Path) -> Vec<Item> {
    let item = |(path, Preset { name, group, .. }): (PathBuf, Preset)| Item {
        kind: Kind::Preset,
        sort: name.clone(),
        group,
        name,
        key: Name::new(&path.to_string_lossy()),
        uuid: String::new(),
        camera: None,
    };
    presets::all(folder).into_iter().map(item).collect()
}

/// Looks only for the presets that were made in Latent again, which is quick.
pub fn update_own(folder: &Path) {
    let mut items = lock(&ITEMS);
    let Some(known) = &*items else { return };
    let mut new: Vec<Item> = known.iter().filter(|item| !presets::is_own(item.key)).cloned().collect();
    new.extend(own_presets(folder));
    sort(&mut new);
    *items = Some(new.into());
}

/// Lightroom's presets name the profile they need.
pub fn find_look(uuid: &str, name: &str) -> Option<PathBuf> {
    let items = items();
    let profiles = || items.iter().filter(|item| item.kind == Kind::Profile);
    let same_id = profiles().find(|item| !uuid.is_empty() && item.uuid.eq_ignore_ascii_case(uuid));
    let found = same_id.or_else(|| profiles().find(|item| !name.is_empty() && item.name == name));
    found.map(|item| PathBuf::from(item.key.get()))
}

/// Copies a file into Latent's own folder, so that it shows up in the lists.
pub fn import(path: &Path) -> Result<()> {
    let folder = own_folder().context("There is no place for profiles on this computer")?;
    match &*extension(path) {
        "cube" | "3dl" => drop(profile::lut(path)?),
        "dcp" => drop(CameraProfile::parse(&profile::read(path)?)?),
        "xmp" => {
            let bytes = profile::read(path)?;
            let title = Title::parse(&String::from_utf8_lossy(&bytes));
            let title = title.context("This .xmp file is neither a profile nor a preset")?;
            ensure!(title.supported, "{} needs something Latent can't do", title.name);
        }
        presets::EXTENSION => {
            presets::save(&folder, &Preset::read(path)?)?;
            *lock(&ITEMS) = None;
            return Ok(());
        }
        _ => anyhow::bail!("Latent can import .xmp, .dcp, .cube, .3dl and .latent-preset files"),
    }
    std::fs::create_dir_all(&folder)?;
    let to = folder.join(path.file_name().context("The file has no name")?);
    if path != to {
        std::fs::copy(path, &to).with_context(|| format!("Can't copy to {}", folder.display()))?;
    }
    *lock(&ITEMS) = None;
    lock(&CAMERA_PROFILES.0).clear();
    Ok(())
}

/// Letters and digits only, because every program writes camera names a bit differently.
fn simple(camera: &str) -> String {
    camera.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Files that are in use, the latest first. Failures are kept too, so they aren't tried again for
/// every frame.
struct Loaded<K, T>(Mutex<Vec<(K, Result<Arc<T>, String>)>>);

impl<K: PartialEq, T> Loaded<K, T> {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn get(&self, key: K, load: impl FnOnce(&K) -> Result<T>) -> Result<Arc<T>, String> {
        let mut all = lock(&self.0);
        if let Some(i) = all.iter().position(|(known, _)| *known == key) {
            all[..=i].rotate_right(1);
        } else {
            let value = load(&key).map(Arc::new).map_err(|e| format!("{e:#}"));
            all.insert(0, (key, value));
            all.truncate(KEEP);
        }
        all[0].1.clone()
    }
}

/// The names of the profiles for a camera, with their files. Adobe's own comes first.
pub fn camera_profiles(camera: Name) -> Arc<Vec<(Name, PathBuf)>> {
    let find = |camera: &Name| Ok(find_camera_profiles(camera.get()));
    CAMERA_PROFILES.get(camera, find).unwrap_or_default()
}

static CAMERA_PROFILES: Loaded<Name, Vec<(Name, PathBuf)>> = Loaded::new();

fn find_camera_profiles(camera: &str) -> Vec<(Name, PathBuf)> {
    let wanted = simple(camera);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut add = |name: &str, path: PathBuf| {
        let name = Name::new(name);
        if !name.is_empty() && found.iter().all(|(known, _)| *known != name) {
            found.push((name, path));
        }
    };
    for base in camera_raw().iter().map(|base| base.join("CameraProfiles")) {
        const ADOBE: &str = "Adobe Standard";
        for path in files(&base.join(ADOBE), 0) {
            // There are second editions, "Adobe Standard B" and so on. The first is enough.
            if stem(&path).strip_suffix(ADOBE).is_some_and(|of| simple(of) == wanted) {
                add(ADOBE, path);
            }
        }
        for folder in folders(Some(base.join("Camera")), |name| simple(name) == wanted) {
            let mut paths = files(&folder, 0);
            paths.sort();
            for path in paths.into_iter().filter(|path| extension(path) == "dcp") {
                // File names leave out some characters.
                if let Ok(bytes) = profile::read(&path)
                    && let Some((_, name)) = profile::camera_and_name(&bytes)
                {
                    add(&name, path);
                }
            }
        }
    }
    // Profiles that people made themselves. Only the file knows which camera they are for.
    let mut own: Vec<PathBuf> = camera_raw().iter().skip(1).map(|base| base.join("CameraProfiles")).collect();
    own.extend(own_folder());
    for path in own.iter().flat_map(|folder| files(folder, 2)) {
        if extension(&path) == "dcp"
            && let Ok(bytes) = profile::read(&path)
            && let Some((camera, name)) = profile::camera_and_name(&bytes)
            && simple(&camera) == wanted
        {
            add(&name, path);
        }
    }
    found
}

pub fn camera_profile(camera: Name, name: &str) -> Option<Arc<CameraProfile>> {
    static LOADED: Loaded<PathBuf, CameraProfile> = Loaded::new();
    let all = camera_profiles(camera);
    let (_, path) = all.iter().find(|(known, _)| known.get() == name)?;
    LOADED.get(path.clone(), |path| CameraProfile::parse(&profile::read(path)?)).ok()
}

/// The exposure in stops that Adobe gives this camera. It isn't written anywhere, but the profiles
/// that imitate the camera take it back.
pub fn baseline(camera: Name) -> Option<f32> {
    let all = camera_profiles(camera);
    let own = all.iter().find(|(name, _)| name.get().starts_with("Camera "))?;
    let profile = camera_profile(camera, own.0.get())?;
    (profile.exposure != 0.0).then_some(-profile.exposure)
}

/// A creative profile, by its file.
pub fn look(key: Name) -> Result<Arc<Creative>, String> {
    static LOADED: Loaded<Name, Creative> = Loaded::new();
    LOADED.get(key, |key| load_look(*key))
}

/// Like [`look`], but always from the disk and without keeping it.
pub fn read_look(key: Name) -> Result<Arc<Creative>, String> {
    load_look(key).map(Arc::new).map_err(|e| format!("{e:#}"))
}

fn load_look(key: Name) -> Result<Creative> {
    let bytes = profile::read(Path::new(key.get()))?;
    Creative::parse(&String::from_utf8_lossy(&bytes))
}

pub fn lut(key: Name) -> Result<Arc<Cube>, String> {
    static LOADED: Loaded<Name, Cube> = Loaded::new();
    LOADED.get(key, |key| profile::lut(Path::new(key.get())))
}

/// Like [`lut`], but always from the disk and without keeping it.
pub fn read_lut(key: Name) -> Result<Arc<Cube>, String> {
    profile::lut(Path::new(key.get())).map(Arc::new).map_err(|e| format!("{e:#}"))
}

/// Whether a profile in [`crate::edits::Style`] is a file or the name of a camera profile.
pub fn is_file(key: Name) -> bool {
    !film::is_film(key.get()) && key.get().to_lowercase().ends_with(".xmp")
}

/// Whether there can be more or less of this profile.
pub fn has_amount(key: Name) -> bool {
    is_file(key) || film::stock(key.get()).is_some()
}

/// What to call something in the user interface.
pub fn title(key: Name) -> String {
    if let Some(film) = film::stock(key.get()) {
        return film.name.clone();
    }
    if is_file(key)
        && let Ok(look) = look(key)
    {
        return look.name.clone();
    }
    let path = Path::new(key.get());
    if presets::is_own(key)
        && let Ok(preset) = Preset::read(path)
    {
        return preset.name;
    }
    if matches!(&*extension(path), "xmp" | "cube" | "3dl" | presets::EXTENSION) {
        stem(path)
    } else {
        key.get().to_owned()
    }
}
