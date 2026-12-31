//! Small pictures of the photos of the library, kept on this computer: for photos on drives that aren't
//! connected, and so that the grid doesn't open every raw again. They are only copies and may be deleted
//! at any time.

use std::{
    ffi::OsString,
    fs::Metadata,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::RwLock,
    time::SystemTime,
};

use image::{RgbImage, codecs::jpeg::JpegEncoder};

use crate::{edits::Edits, library};

/// Changes when the pictures would look different.
const MAGIC: &[u8; 8] = b"LTNTTH01";
/// Then the size of the photo, when it was changed, and its edits.
const HEAD: usize = MAGIC.len() + 3 * 8;
const QUALITY: u8 = 82;

/// All of them together. The ones that were made first go first.
const ROOM: u64 = 600_000_000;

pub struct Store {
    /// Has a folder for each one of the library.
    home: PathBuf,
    roots: RwLock<Vec<PathBuf>>,
}

/// What a small picture was made from.
#[derive(Clone, Copy, PartialEq)]
pub struct Source([u64; 3]);

impl Source {
    pub fn new(photo: &Metadata, edits: Option<&Edits>) -> Self {
        let changed = photo.modified().ok().and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
        let edits = edits.map_or(0, |edits| hash(&serde_json::to_vec(edits).unwrap_or_default()));
        Self([photo.len(), changed.map_or(0, |since| since.as_millis() as u64), edits])
    }
}

fn hash(value: &(impl Hash + ?Sized)) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl Store {
    pub fn new(home: PathBuf, roots: &[PathBuf]) -> Self {
        Self { home, roots: RwLock::new(roots.to_vec()) }
    }

    fn folder(&self, root: &Path) -> PathBuf {
        self.home.join(format!("{:016x}", hash(root)))
    }

    /// The library has these folders now. What was kept for others is deleted.
    pub fn set_roots(&self, roots: &[PathBuf]) {
        let old = std::mem::replace(&mut *self.roots.write().unwrap(), roots.to_vec());
        for root in old.iter().filter(|root| !roots.contains(root)) {
            let _ = std::fs::remove_dir_all(self.folder(root));
        }
    }

    /// `None` for photos that aren't in the library.
    fn place(&self, photo: &Path) -> Option<PathBuf> {
        let roots = self.roots.read().unwrap();
        let root = roots.iter().find(|root| photo.starts_with(root))?;
        let inside = photo.strip_prefix(root).ok()?;
        Some(self.folder(root).join(format!("{:016x}", hash(inside))))
    }

    /// With `None`, whatever there is, because the photo can't be read now.
    pub fn load(&self, photo: &Path, source: Option<Source>) -> Option<RgbImage> {
        let file = std::fs::read(self.place(photo)?).ok()?;
        let (head, picture) = file.split_at_checked(HEAD)?;
        let numbers = head.strip_prefix(MAGIC)?.as_chunks::<8>().0;
        let kept = Source(std::array::from_fn(|i| u64::from_le_bytes(numbers[i])));
        if source.is_some_and(|source| source != kept) {
            return None;
        }
        Some(image::load_from_memory_with_format(picture, image::ImageFormat::Jpeg).ok()?.into_rgb8())
    }

    /// It isn't worth a message if that fails.
    pub fn save(&self, photo: &Path, source: Source, picture: &RgbImage) {
        let Some(place) = self.place(photo) else { return };
        let mut file = MAGIC.to_vec();
        source.0.iter().for_each(|number| file.extend(number.to_le_bytes()));
        let is_made = JpegEncoder::new_with_quality(&mut file, QUALITY).encode_image(picture).is_ok();
        if is_made && place.parent().is_some_and(|folder| std::fs::create_dir_all(folder).is_ok()) {
            let _ = library::replace_quickly(&place, &file);
        }
    }

    /// Delete old ones if there are too many. Takes a moment.
    pub fn tidy(&self) {
        self.tidy_to(ROOM);
    }

    fn tidy_to(&self, room: u64) {
        let known: Vec<OsString> = self.roots.read().unwrap().iter().filter_map(|root| Some(self.folder(root).file_name()?.to_owned())).collect();
        let mut all = Vec::new();
        for folder in std::fs::read_dir(&self.home).into_iter().flatten().flatten() {
            if !known.contains(&folder.file_name()) {
                continue; // another window may have just added it
            }
            for file in std::fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                if let Ok(about) = file.metadata() {
                    all.push((about.modified().unwrap_or(SystemTime::UNIX_EPOCH), about.len(), file.path()));
                }
            }
        }
        let mut total: u64 = all.iter().map(|(_, size, _)| size).sum();
        if total <= room {
            return;
        }
        all.sort();
        for (_, size, path) in all {
            // With some room for new ones.
            if total <= room / 10 * 9 {
                break;
            }
            if std::fs::remove_file(path).is_ok() {
                total -= size;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_pictures_are_kept_for_the_library_only_and_until_something_changes() {
        let home = std::env::temp_dir().join(format!("latent-thumbs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let photos = home.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        let photo = photos.join("DSC1.ARW");
        std::fs::write(&photo, "raw").unwrap();
        let picture = RgbImage::from_pixel(256, 171, image::Rgb([200, 90, 40]));
        let store = Store::new(home.join("thumbs"), std::slice::from_ref(&photos));
        let source = |edits| Source::new(&photo.metadata().unwrap(), edits);
        assert!(store.load(&photo, None).is_none());
        store.save(&photo, source(None), &picture);
        let kept = store.load(&photo, Some(source(None))).unwrap();
        assert!(kept.dimensions() == (256, 171) && kept.get_pixel(9, 9).0[0].abs_diff(200) < 4);

        // With edits, or after the photo changed, it has to be made again.
        let edits = Edits { exposure: 1.0, ..Default::default() };
        assert!(store.load(&photo, Some(source(Some(&edits)))).is_none());
        std::fs::write(&photo, "another raw").unwrap();
        assert!(store.load(&photo, Some(source(None))).is_none());
        std::fs::remove_file(&photo).unwrap();
        assert!(store.load(&photo, None).is_some(), "it is all there is now");

        let other = home.join("elsewhere.ARW");
        store.save(&other, Source([0; 3]), &picture);
        assert!(store.load(&other, None).is_none());
        for i in 0..20 {
            store.save(&photos.join(format!("{i}.ARW")), Source([i, 0, 0]), &picture);
        }
        let count = || std::fs::read_dir(store.folder(&photos)).map_or(0, |all| all.count());
        assert_eq!(count(), 21);
        let size = std::fs::metadata(store.place(&photo).unwrap()).unwrap().len();
        store.tidy_to(size * 21);
        assert_eq!(count(), 21);
        store.tidy_to(size * 10);
        assert_eq!(count(), 9);
        store.set_roots(&[]);
        assert_eq!(count(), 0);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
