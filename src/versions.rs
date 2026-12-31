//! Several versions of one photo, each with its own edits, stars, albums and export.
//!
//! A version is only a file with edits: `DSC1.ARW.2.latent` next to `DSC1.ARW` and `DSC1.ARW.latent`.
//! Everywhere else it is called `DSC1.ARW.2`, like a photo with that name. Whoever needs the photo itself asks
//! [`file`] for it.

use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use eframe::egui;

use crate::{folder, pages};

/// The number of a version, or `None` for the photo itself.
pub fn number(path: &Path) -> Option<u32> {
    let end = path.extension()?.to_str()?;
    let is_number = !end.starts_with('0') && end.bytes().all(|c| c.is_ascii_digit());
    let number = end.parse().ok().filter(|number| is_number && *number >= 2)?;
    folder::is_photo(Path::new(path.file_stem()?)).then_some(number)
}

/// Where the photo of a version is. Everything else is its own file.
pub fn file(path: &Path) -> Cow<'_, Path> {
    match number(path) {
        Some(_) => path.with_extension("").into(),
        None => path.into(),
    }
}

/// What a version of a photo, or of another version of it, is called.
pub fn path(photo: &Path, number: u32) -> PathBuf {
    let mut name = file(photo).into_owned().into_os_string();
    name.push(format!(".{number}"));
    name.into()
}

/// Undo doesn't bring it back, so better ask. `None` until the user has decided.
pub fn ask(ctx: &egui::Context, path: &Path) -> Option<bool> {
    let question = format!("Delete {} and everything that was done to it?", folder::name(path));
    let hint = "The photo itself and its other versions stay.";
    pages::confirm(ctx, "Delete version", &question, hint, "Delete")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_have_the_file_of_their_photo() {
        let photo = Path::new("a/DSC1.ARW");
        assert_eq!((number(photo), file(photo)), (None, photo.into()));
        let version = path(photo, 2);
        assert_eq!(version, Path::new("a/DSC1.ARW.2"));
        assert_eq!((number(&version), file(&version)), (Some(2), photo.into()));
        assert_eq!(path(&version, 13), Path::new("a/DSC1.ARW.13"));
        for other in ["DSC1.2", "notes.txt.2", "DSC1.ARW.1", "DSC1.ARW.02", "DSC1.ARW.+2", "DSC1.ARW.latent", "2", ""] {
            assert_eq!(number(Path::new(other)), None, "{other}");
        }
    }
}
