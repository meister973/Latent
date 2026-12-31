//! What is different from one system to the next: folders, the names of keys, and what a Mac asks a
//! program to do. The rest of Latent doesn't know where it runs, except for finding Adobe's files.

use std::path::{Path, PathBuf};

use anyhow::Result;
use eframe::egui::{Context, Key, Modifiers};

#[cfg(target_os = "macos")]
use crate::mac;

pub const MAC: bool = cfg!(target_os = "macos");

/// What the place for deleted files is called.
pub const TRASH: &str = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
pub const MOVE_TO_TRASH: &str = if cfg!(windows) { "Move to Recycle Bin" } else { "Move to Trash" };
/// The program that shows files.
pub const SHOW_FILE: &str = if MAC { "Show in Finder" } else { "Show in Explorer" };

/// Where models, crashes and the few settings of the program itself are kept.
pub fn own_folder() -> Option<PathBuf> {
    let from = |name| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        return Some(from("LOCALAPPDATA")?.join("Latent"));
    }
    let home = || from("HOME");
    if MAC {
        return Some(home()?.join("Library/Application Support/Latent"));
    }
    let base = from("XDG_DATA_HOME").or_else(|| Some(home()?.join(".local/share")));
    Some(base?.join("latent"))
}

/// Shortcuts are written the way Windows calls them. This is how they are called here.
pub fn keys(text: &str) -> String {
    if MAC { on_mac(text) } else { text.to_owned() }
}

fn on_mac(text: &str) -> String {
    match text {
        "F11" => return "⌃⌘F".into(),
        "Alt+F4" => return "⌘Q".into(),
        "Mouse wheel" => return "Pinch or wheel".into(),
        _ => {}
    }
    let names = [
        ("Ctrl or Shift+click", "⌘ or ⇧ click"),
        ("Shift+click", "⇧ click"),
        ("Alt+click", "⌥ click"),
        ("Ctrl+Y", "⇧⌘Z"),
        ("Ctrl+Shift+", "⇧⌘"),
        ("Ctrl+", "⌘"),
        ("Shift+", "⇧"),
        ("Alt", "Option"),
    ];
    names.iter().fold(text.to_owned(), |text, (from, to)| text.replace(from, to))
}

/// Whether the key for shortcuts is held. Windows says Ctrl and Alt while AltGr types a sign like [.
pub fn is_ctrl(keys: Modifiers) -> bool {
    keys.command && !keys.alt
}

/// Whether the key to delete something was pressed. Small keyboards of Macs only have Backspace, and
/// call it Delete.
pub fn delete_pressed(ctx: &Context) -> bool {
    ctx.input(|i| i.key_pressed(Key::Delete) || MAC && i.key_pressed(Key::Backspace))
}

/// Longer ones, `SHFileOperationW` doesn't take.
#[cfg(windows)]
const LONGEST_PATH: usize = 259;

/// Whether this is a card or a stick, as far as Windows knows. Some readers look like a hard disk.
pub fn is_removable(_drive: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        const DRIVE_REMOVABLE: u32 = 2;
        let name: Vec<u16> = _drive.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the name ends with a zero.
        let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(name.as_ptr()) };
        kind == DRIVE_REMOVABLE
    }
    #[cfg(not(windows))]
    false
}

/// Whether there is a process with this number. If in doubt, there is.
pub fn is_running(process: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError},
            System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        // SAFETY: no pointers go in, and what comes out is closed once.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
            if handle.is_null() {
                return GetLastError() != ERROR_INVALID_PARAMETER;
            }
            CloseHandle(handle);
        }
        true
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(process) = libc::pid_t::try_from(process) else { return false };
        // SAFETY: signal 0 only asks.
        let found = unsafe { libc::kill(process, 0) } == 0;
        found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    Path::new("/proc").join(process.to_string()).exists()
}

/// The user can put it back from there. An error if there is no trash for this file: then it stays.
pub fn to_trash(file: &Path) -> Result<()> {
    if cfg!(test) {
        // Not into the one of the person who runs the tests.
        let trash = file.with_file_name(".trash");
        std::fs::create_dir_all(&trash)?;
        return Ok(std::fs::rename(file, trash.join(file.file_name().unwrap_or_default()))?);
    }
    to_real_trash(file)
}

pub(crate) fn to_real_trash(_file: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    return mac::to_trash(_file);
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
            SHFILEOPSTRUCTW, SHFileOperationW,
        };
        // It takes a list that ends with an empty name.
        let names: Vec<u16> = std::path::absolute(_file)?.as_os_str().encode_wide().chain([0, 0]).collect();
        anyhow::ensure!(
            names.len() - 2 <= LONGEST_PATH,
            "Its name with all folders has {} letters, and the {TRASH} takes up to {LONGEST_PATH}. Move it to a \
             folder that isn’t as deep",
            names.len() - 2
        );
        // Where there is no recycle bin, like on a network drive, Windows asks before it deletes something.
        let flags = FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT;
        let mut what =
            SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: names.as_ptr(), fFlags: flags as u16, ..Default::default() };
        // SAFETY: the names end with two zeros, and are there until it is done.
        let failed = unsafe { SHFileOperationW(&mut what) };
        anyhow::ensure!(failed == 0, "Windows can’t move it to the {TRASH} (error {failed:#x})");
        anyhow::ensure!(what.fAnyOperationsAborted == 0, "It stays where it is");
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    anyhow::bail!("Latent doesn’t know where the {TRASH} is on this system")
}

/// Shows where a file is, in the Finder or the Explorer.
pub fn show_file(file: &Path) -> Result<()> {
    let mut command;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command = std::process::Command::new("explorer.exe");
        // It doesn't understand the usual quotes around all of it.
        command.raw_arg(format!("/select,\"{}\"", std::path::absolute(file)?.display()));
    }
    #[cfg(not(windows))]
    {
        command = std::process::Command::new("open");
        command.arg("-R").arg(std::path::absolute(file)?);
    }
    let mut running = command.spawn()?;
    // Or it stays in the list of programs until Latent ends.
    std::thread::spawn(move || running.wait());
    Ok(())
}

/// Opens a page in the browser.
pub fn show_page(address: &str) -> Result<()> {
    let program = if cfg!(windows) { "explorer.exe" } else { "open" };
    let mut running = std::process::Command::new(program).arg(address).spawn()?;
    // See `show_file`.
    std::thread::spawn(move || running.wait());
    Ok(())
}

/// Computers with less are asked for less. Those sold with 8 GB have a bit less than that for programs,
/// or exactly 8 GiB.
const ENOUGH: u64 = 10 << 30;

/// The memory of this computer in GB, if that isn't much.
pub fn little_memory() -> Option<u64> {
    little(memory()?)
}

fn little(bytes: u64) -> Option<u64> {
    (bytes < ENOUGH).then_some(bytes.div_ceil(1 << 30))
}

/// In bytes.
fn memory() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: the structure says how large it is.
        let worked = unsafe { GlobalMemoryStatusEx(&mut status) };
        (worked != 0).then_some(status.ullTotalPhys)
    }
    #[cfg(target_os = "macos")]
    return Some(objc2_foundation::NSProcessInfo::processInfo().physicalMemory());
    #[cfg(not(any(windows, target_os = "macos")))]
    None
}

/// Like 10.0.26100 or 15.5.
pub fn version() -> Option<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
        let mut about = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: the structure says how large it is. This one tells the truth, unlike GetVersionEx.
        let failed = unsafe { windows_sys::Wdk::System::SystemServices::RtlGetVersion(&mut about) };
        let OSVERSIONINFOW { dwMajorVersion, dwMinorVersion, dwBuildNumber, .. } = about;
        (failed == 0).then(|| format!("{dwMajorVersion}.{dwMinorVersion}.{dwBuildNumber}"))
    }
    #[cfg(not(windows))]
    {
        let about = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
        product_version(&about)
    }
}

#[cfg(any(test, not(windows)))]
fn product_version(about: &str) -> Option<String> {
    let (_, rest) = about.split_once("<key>ProductVersion</key>")?;
    let (_, rest) = rest.split_once("<string>")?;
    Some(rest.split_once("</string>")?.0.to_owned())
}

/// The window is there now, so [`opened`] and [`wants_to_quit`] can wake it.
pub fn started(_ctx: &Context) {
    #[cfg(target_os = "macos")]
    mac::started(_ctx);
}

/// A photo or folder that was opened in the Finder, or dropped on the icon in the Dock.
pub fn opened() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return mac::opened();
    #[cfg(not(target_os = "macos"))]
    None
}

/// Whether the user quit the program other than by closing the window. That only gets here while it is
/// [`set_busy`]; else the program is gone.
pub fn wants_to_quit() -> bool {
    #[cfg(target_os = "macos")]
    return mac::wants_to_quit();
    #[cfg(not(target_os = "macos"))]
    false
}

/// Something would be lost if the program ended now.
pub fn set_busy(_busy: bool) {
    #[cfg(target_os = "macos")]
    mac::set_busy(_busy);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_are_found() {
        assert!(is_running(std::process::id()));
        assert!(!is_running(4_294_967_291));
    }

    #[test]
    #[cfg(windows)]
    fn paths_that_are_too_long_for_the_trash_are_explained() {
        // There is no such file, so nothing can happen to it.
        let long = std::env::temp_dir().join("latent-no-such-folder").join("a".repeat(240)).join("DSC1.ARW");
        assert!(to_real_trash(&long).unwrap_err().to_string().contains("isn’t as deep"));
    }

    #[test]
    fn computers_with_8_gb_have_little_memory() {
        assert!(memory().is_some_and(|bytes| bytes > 1 << 30));
        assert_eq!(little(8 << 30), Some(8));
        assert_eq!(little(7_900_000_000), Some(8), "the graphics took some of it");
        assert_eq!(little(8_300_000_000), Some(8));
        assert_eq!(little(4 << 30), Some(4));
        assert_eq!(little(16_900_000_000), None);
    }

    #[test]
    fn keys_have_their_names_on_a_mac() {
        for (windows, mac) in [
            ("Ctrl+Shift+O", "⇧⌘O"),
            ("Ctrl+Z  Ctrl+Y", "⌘Z  ⇧⌘Z"),
            ("Ctrl+[  Ctrl+]", "⌘[  ⌘]"),
            ("Ctrl or Shift+click", "⌘ or ⇧ click"),
            ("Shift+click adds to it, Alt+click removes", "⇧ click adds to it, ⌥ click removes"),
            ("Paint over the photo. Hold Alt to erase", "Paint over the photo. Hold Option to erase"),
            ("Alt+F4", "⌘Q"),
            ("F11", "⌃⌘F"),
            ("Shift+A", "⇧A"),
            ("Esc", "Esc"),
        ] {
            assert_eq!(on_mac(windows), mac);
        }
    }

    #[test]
    fn the_version_of_macos_is_found() {
        let about = "<dict>\n\t<key>ProductName</key>\n\t<string>macOS</string>\n\
                     \t<key>ProductVersion</key>\n\t<string>15.5</string>\n</dict>";
        assert_eq!(product_version(about).as_deref(), Some("15.5"));
        assert_eq!(product_version("nothing"), None);
        assert!(version().is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit())));
    }
}
