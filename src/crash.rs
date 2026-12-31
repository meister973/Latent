//! Writes down why the program stopped, because its window is gone by then. Stays on this computer:
//! the user sees it under "About" and decides whether to send it.

use std::{
    path::{Path, PathBuf},
    sync::Once,
};

use crate::models;

fn file() -> Option<PathBuf> {
    Some(models::folder().ok()?.join("crash.txt"))
}

/// Call it once at the start, on the thread of the window. Others can fail without ending the program:
/// the decoder does for some files.
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let window = std::thread::current().id();
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            if std::thread::current().id() == window
                && let Some(file) = file()
            {
                let _ = std::fs::create_dir_all(file.parent().unwrap_or(&file));
                let _ = std::fs::write(file, describe(panic));
            }
            usual(panic);
        }));
    });
}

fn describe(panic: &std::panic::PanicHookInfo) -> String {
    let place = panic.location().map(|at| format!("{}:{}", at.file().replace('\\', "/"), at.line()));
    // Of a path like C:/Users/NAME/.cargo/registry/src/x/egui/src/ui.rs only the end is needed.
    let place = place.unwrap_or_default();
    let short = place.rsplit('/').take(3).collect::<Vec<_>>();
    let short = short.into_iter().rev().collect::<Vec<_>>().join("/");
    let why = panic.payload_as_str().unwrap_or("unknown");
    let why: String = why.chars().take(300).collect();
    format!("{} at {short}: {why}", crate::pages::VERSION)
}

/// What the last crash was about, if there was one.
pub fn last() -> Option<String> {
    let new = file()?;
    read(&new).or_else(|| read(&told(&new)))
}

/// The same, but only once for each crash.
pub fn news() -> Option<String> {
    take(&file()?)
}

fn take(new: &Path) -> Option<String> {
    let text = read(new)?;
    std::fs::rename(new, told(new)).ok()?;
    Some(text)
}

fn read(file: &Path) -> Option<String> {
    std::fs::read_to_string(file).ok().filter(|text| !text.is_empty())
}

/// Where the crash is kept once the user has been told about it.
fn told(new: &Path) -> PathBuf {
    new.with_file_name("last-crash.txt")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_is_only_news_once() {
        let folder = std::env::temp_dir().join(format!("latent-crash-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let new = folder.join("crash.txt");
        assert_eq!(take(&new), None);
        for what in ["first", "second"] {
            std::fs::write(&new, what).unwrap();
            assert_eq!(take(&new).as_deref(), Some(what));
            assert_eq!(take(&new), None);
            assert_eq!(read(&told(&new)).as_deref(), Some(what));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
