//! The colors of the monitor. Latent works out sRGB, with values below 0 or above 1 for colors that sRGB
//! doesn't have; a monitor with other colors needs other numbers to show the same. Its ICC profile says which. Only the photo itself goes through this, as the
//! last step of `fs` in `image.wgsl`. Exports go through the same step if they are for another color space
//! (`space.rs`), but never through the monitor's.

use std::sync::Arc;

use eframe::egui;

use crate::{
    look::{decode, decode_any, encode},
    table::{Rgb, multiply},
};

/// Points of the curves. Evenly spread over sRGB values, where they are close to straight lines.
pub const STEPS: usize = 65;

type Matrix = [[f32; 3]; 3];

/// Linear sRGB in the colors of ICC profiles: XYZ in the light D50.
const SRGB: Matrix = [
    [0.436_065_7, 0.385_151_5, 0.143_078_4],
    [0.222_493_2, 0.716_887, 0.060_616_9],
    [0.013_916_0, 0.097_076_4, 0.714_096_1],
];

/// From sRGB to what the monitor needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    /// From linear sRGB to the linear colors of the monitor.
    pub matrix: Matrix,
    /// What to send for this much light of each color. The fourth number is for the shader.
    pub curve: [[f32; 4]; STEPS],
    /// Instead of `curve`: exact, also where the curve would be too steep for its points.
    pub power: Option<f32>,
}

impl Display {
    /// `None` if the profile isn't of the usual simple kind, or if it is for sRGB anyway.
    pub fn from_icc(profile: &[u8]) -> Option<Self> {
        if profile.get(16..20)? != b"RGB " || profile.get(20..24)? != b"XYZ " || profile.get(36..40)? != b"acsp" {
            return None;
        }
        let column = |name| xyz(tag(profile, name)?);
        let [r, g, b] = [column(b"rXYZ")?, column(b"gXYZ")?, column(b"bXYZ")?];
        let monitor: Matrix = std::array::from_fn(|row| [r[row], g[row], b[row]]);
        // Together they have to make white. If not, the profile is wrong.
        let white: [f32; 3] = monitor.map(|row| row.iter().sum());
        if white.iter().zip([0.9642, 1.0, 0.8249]).any(|(sum, d50)| (sum - d50).abs() > 0.05) {
            return None;
        }
        let matrix = Self::from_srgb(&monitor)?;
        let curves = [b"rTRC", b"gTRC", b"bTRC"].map(|name| tag(profile, name).and_then(Tone::read));
        let [Some(r), Some(g), Some(b)] = curves else { return None };
        let curve = std::array::from_fn(|i| {
            let light = decode(i as f32 / (STEPS - 1) as f32);
            [r.value_for(light), g.value_for(light), b.value_for(light), 0.0]
        });
        let display = Self { matrix, curve, power: None };
        let changes = |rgb: Rgb| display.show(rgb).iter().zip(rgb).any(|(a, b)| (a - b).abs() > 1.5 / 255.0);
        let colors = (0..125).map(|i| [i % 5, i / 5 % 5, i / 25].map(|v| v as f32 / 4.0));
        colors.into_iter().any(changes).then_some(display)
    }

    /// From linear sRGB to a device with these linear colors, which are in XYZ in the light D50.
    pub fn from_srgb(device: &Matrix) -> Option<Matrix> {
        let back = inverse(device)?;
        let mut matrix: Matrix =
            std::array::from_fn(|row| std::array::from_fn(|c| (0..3).map(|i| back[row][i] * SRGB[i][c]).sum()));
        // White is as bright as it gets, whatever was rounded.
        for row in &mut matrix {
            let sum: f32 = row.iter().sum();
            row.iter_mut().for_each(|v| *v /= sum);
        }
        Some(matrix)
    }

    /// The same as in the shader.
    pub fn show(&self, rgb: Rgb) -> Rgb {
        let light = multiply(&self.matrix, rgb.map(decode_any));
        if let Some(power) = self.power {
            return light.map(|v| v.clamp(0.0, 1.0).powf(1.0 / power));
        }
        std::array::from_fn(|c| {
            let at = encode(light[c].clamp(0.0, 1.0)) * (STEPS - 1) as f32;
            let low = (at as usize).min(STEPS - 2);
            let [a, b] = [self.curve[low][c], self.curve[low + 1][c]];
            a + (b - a) * (at - low as f32)
        })
    }
}

/// Tell everything that draws in this window which monitor it is for.
pub fn choose(ctx: &egui::Context, display: Option<Arc<Display>>) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique("display"), display));
}

pub fn chosen(ctx: &egui::Context) -> Option<Arc<Display>> {
    ctx.data(|data| data.get_temp(egui::Id::unique("display"))).flatten()
}

/// A color of the photo, from 0 to 1 in sRGB, as the window needs it.
pub fn color(display: Option<&Display>, rgb: Rgb) -> egui::Color32 {
    let [r, g, b] = display.map_or(rgb, |display| display.show(rgb)).map(|v| (v * 255.0).round() as u8);
    egui::Color32::from_rgb(r, g, b)
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn fixed(bytes: &[u8], at: usize) -> Option<f32> {
    Some(number(bytes, at)? as i32 as f32 / 65536.0)
}

fn tag<'a>(profile: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let count = number(profile, 128)?.min(1000) as usize;
    let entry = (0..count).map(|i| 132 + i * 12).find(|at| profile.get(*at..at + 4) == Some(name))?;
    let [from, size] = [number(profile, entry + 4)? as usize, number(profile, entry + 8)? as usize];
    profile.get(from..from.checked_add(size)?)
}

fn xyz(tag: &[u8]) -> Option<[f32; 3]> {
    if tag.get(..4)? != b"XYZ " {
        return None;
    }
    Some([fixed(tag, 8)?, fixed(tag, 12)?, fixed(tag, 16)?])
}

/// How much light the monitor makes of a value, both from 0 to 1.
enum Tone {
    /// The five kinds of formula of ICC profiles, all as the largest one: g, a, b, c, d, e, f.
    Formula([f32; 7]),
    Table(Vec<f32>),
}

impl Tone {
    fn read(tag: &[u8]) -> Option<Self> {
        let power = |g| Self::Formula([g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        match tag.get(..4)? {
            b"curv" => {
                let count = number(tag, 8)? as usize;
                let values = tag.get(12..12 + count.checked_mul(2)?)?;
                let mut values = values.chunks_exact(2).map(|v| u16::from_be_bytes([v[0], v[1]]) as f32);
                Some(match count {
                    0 => power(1.0),
                    1 => power(values.next()? / 256.0),
                    _ => Self::Table(values.map(|v| v / 65535.0).collect()),
                })
            }
            b"para" => {
                let kind = u16::from_be_bytes(tag.get(8..10)?.try_into().ok()?);
                let count = *[1, 3, 4, 5, 7].get(kind as usize)?;
                let mut p = [0.0; 7];
                for (i, p) in p.iter_mut().enumerate().take(count) {
                    *p = fixed(tag, 12 + i * 4)?;
                }
                let [g, a, b, c, d, ..] = p;
                Some(match kind {
                    0 => power(g),
                    // Nothing below where the power would start.
                    1 => Self::Formula([g, a, b, 0.0, -b / a, 0.0, 0.0]),
                    2 => Self::Formula([g, a, b, 0.0, -b / a, c, c]),
                    3 => Self::Formula([g, a, b, c, d, 0.0, 0.0]),
                    _ => Self::Formula(p),
                })
            }
            _ => None,
        }
    }

    fn light(&self, value: f32) -> f32 {
        match self {
            Self::Formula([g, a, b, c, d, e, f]) => {
                if value >= *d {
                    (a * value + b).max(0.0).powf(*g) + e
                } else {
                    c * value + f
                }
            }
            Self::Table(all) => {
                let at = value * (all.len() - 1) as f32;
                let low = (at as usize).min(all.len() - 2);
                all[low] + (all[low + 1] - all[low]) * (at - low as f32)
            }
        }
    }

    /// The other way around. Curves only go up.
    fn value_for(&self, light: f32) -> f32 {
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..24 {
            let middle = (low + high) / 2.0;
            if self.light(middle) < light {
                low = middle;
            } else {
                high = middle;
            }
        }
        (low + high) / 2.0
    }
}

fn inverse(m: &Matrix) -> Option<Matrix> {
    let minor = |r: usize, c: usize| {
        let [r1, r2, c1, c2] = [(r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3];
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let size: f32 = (0..3).map(|c| m[0][c] * minor(0, c)).sum();
    (size.abs() > 1e-6).then(|| std::array::from_fn(|r| std::array::from_fn(|c| minor(c, r) / size)))
}

/// On a Mac the window is in Display P3, and macOS turns that into what each monitor needs.
#[cfg(target_os = "macos")]
pub struct Finder {
    window: crate::mac::Wide,
    is_new: bool,
    pub found: Option<Arc<Display>>,
}

#[cfg(target_os = "macos")]
impl Finder {
    pub fn new(window: &impl raw_window_handle::HasWindowHandle) -> Option<Self> {
        let raw_window_handle::RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        let window = crate::mac::Wide::new(handle.ns_view)?;
        Some(Self { window, is_new: true, found: crate::space::Space::P3.display() })
    }

    /// The same for all monitors, so only the first time is anything different.
    pub fn update(&mut self, _again: bool) -> bool {
        std::mem::take(&mut self.is_new)
    }

    /// From now on the window is drawn in the colors that were `found`, or in sRGB.
    pub fn follow(&self, found: bool) {
        self.window.set(found);
    }
}

/// Finds the monitor that a window is on, and its profile.
#[cfg(not(target_os = "macos"))]
pub struct Finder {
    /// The number of the window.
    window: isize,
    monitor: isize,
    file: Option<std::path::PathBuf>,
    pub found: Option<Arc<Display>>,
}

#[cfg(not(target_os = "macos"))]
impl Finder {
    pub fn new(window: &impl raw_window_handle::HasWindowHandle) -> Option<Self> {
        let raw_window_handle::RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
            return None; // only Windows says which profile
        };
        Some(Self { window: handle.hwnd.get(), monitor: 0, file: None, found: None })
    }

    /// Look again if the window is on another monitor, or if `again` because the user may have
    /// changed the settings of this one. Returns whether anything is different.
    pub fn update(&mut self, again: bool) -> bool {
        let monitor = system::monitor(self.window);
        if monitor == self.monitor && !again {
            return false;
        }
        let file = system::profile(monitor);
        if monitor == self.monitor && file == self.file {
            return false;
        }
        (self.monitor, self.file) = (monitor, file);
        let profile = self.file.as_ref().and_then(|file| std::fs::read(file).ok());
        let found = profile.and_then(|profile| Display::from_icc(&profile)).map(Arc::new);
        let is_new = found != self.found;
        self.found = found;
        is_new
    }

    /// Windows shows whatever numbers it gets.
    pub fn follow(&self, _found: bool) {}
}

#[cfg(windows)]
mod system {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, ptr::null};

    use windows_sys::Win32::{Graphics::Gdi::*, UI::ColorSystem::*};

    pub fn monitor(window: isize) -> isize {
        // SAFETY: a window that is gone only gives the main monitor.
        unsafe { MonitorFromWindow(window as _, MONITOR_DEFAULTTOPRIMARY) as isize }
    }

    /// The file with the profile that is chosen in Windows. While HDR or automatic color management
    /// is on, Windows converts sRGB itself and answers with a profile for sRGB here. The older
    /// `GetICMProfile` doesn't always.
    pub fn profile(monitor: isize) -> Option<PathBuf> {
        // SAFETY: all structures say how large they are, and all texts end with a zero.
        unsafe {
            let mut about = MONITORINFOEXW::default();
            about.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(monitor as _, (&raw mut about).cast()) == 0 {
                return None;
            }
            // Its name in the registry, where the profiles are.
            let mut device = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if EnumDisplayDevicesW(about.szDevice.as_ptr(), 0, &mut device, 0) == 0 {
                return None;
            }
            let key = device.DeviceKey.as_ptr();
            const MONITORS: u32 = u32::from_be_bytes(*b"mntr");
            let mut own = 0;
            WcsGetUsePerUserProfiles(key, MONITORS, &mut own);
            let scope = if own != 0 {
                WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER
            } else {
                WCS_PROFILE_MANAGEMENT_SCOPE_SYSTEM_WIDE
            };
            let mut name = [0u16; 512];
            let bytes = size_of_val(&name) as u32;
            if WcsGetDefaultColorProfile(scope, key, CPT_ICC, CPST_NONE, 0, bytes, name.as_mut_ptr()) == 0 {
                return None;
            }
            let mut folder = [0u16; 512];
            let mut bytes = size_of_val(&folder) as u32;
            if GetColorDirectoryW(null(), folder.as_mut_ptr(), &mut bytes) == 0 {
                return None;
            }
            let text = |text: &[u16]| OsString::from_wide(text.split(|c| *c == 0).next().unwrap_or(&[]));
            Some(PathBuf::from(text(&folder)).join(text(&name)))
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    pub fn monitor(_: isize) -> isize {
        0
    }

    pub fn profile(_: isize) -> Option<std::path::PathBuf> {
        None
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Display P3, with the numbers from its published profile.
    pub const P3: Matrix = [[0.5151, 0.2920, 0.1571], [0.2412, 0.6922, 0.0666], [-0.0011, 0.0419, 0.7841]];

    pub fn profile(colors: Matrix, tone: &[u8]) -> Vec<u8> {
        let mut all = vec![0; 128];
        all[12..24].copy_from_slice(b"mntrRGB XYZ ");
        all[36..40].copy_from_slice(b"acsp");
        let names = [b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC", b"bTRC"];
        let mut data = Vec::new();
        let start = 132 + 12 * names.len();
        all.extend((names.len() as u32).to_be_bytes());
        for (i, name) in names.into_iter().enumerate() {
            let from = data.len();
            if i < 3 {
                data.extend(b"XYZ \0\0\0\0");
                (0..3).for_each(|row| data.extend(((colors[row][i] * 65536.0).round() as i32).to_be_bytes()));
            } else {
                data.extend(tone);
            }
            all.extend(name);
            all.extend(((start + from) as u32).to_be_bytes());
            all.extend(((data.len() - from) as u32).to_be_bytes());
        }
        all.extend(data);
        all
    }

    pub fn gamma(power: f32) -> Vec<u8> {
        let mut tone = b"curv\0\0\0\0\0\0\0\x01".to_vec();
        tone.extend(((power * 256.0) as u16).to_be_bytes());
        tone
    }

    fn srgb_formula() -> Vec<u8> {
        let mut tone = b"para\0\0\0\0\0\x03\0\0".to_vec();
        for v in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
            tone.extend(((v * 65536.0f32).round() as i32).to_be_bytes());
        }
        tone
    }

    fn close(a: Rgb, b: Rgb) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.004)
    }

    #[test]
    fn the_same_color_needs_smaller_numbers_on_a_wide_monitor() {
        let display = Display::from_icc(&profile(P3, &srgb_formula())).unwrap();
        // sRGB red in Display P3, as in the CSS specification's examples.
        assert!(close(display.show([1.0, 0.0, 0.0]), [0.9175, 0.2003, 0.1386]), "{:?}", display.show([1.0, 0.0, 0.0]));
        for gray in [0.0, 0.02, 0.3, 0.7, 1.0] {
            assert!(close(display.show([gray; 3]), [gray; 3]), "{gray}");
        }
    }

    #[test]
    fn curves_are_followed_backwards() {
        let display = Display::from_icc(&profile(SRGB, &gamma(1.8))).unwrap();
        for v in [0.0, 0.1, 0.5, 0.9, 1.0] {
            assert!(close(display.show([v; 3]), [decode(v).powf(1.0 / 1.8); 3]), "{v}");
        }
        // The same as a table.
        let mut table = b"curv\0\0\0\0\0\0\x04\0".to_vec();
        (0..1024).for_each(|i| table.extend((((i as f32 / 1023.0).powf(1.8) * 65535.0).round() as u16).to_be_bytes()));
        let same = Display::from_icc(&profile(SRGB, &table)).unwrap();
        assert!(close(same.show([0.2, 0.5, 0.8]), display.show([0.2, 0.5, 0.8])));
    }

    #[test]
    fn ordinary_monitors_and_unusable_profiles_change_nothing() {
        assert_eq!(Display::from_icc(&profile(SRGB, &srgb_formula())), None);
        let good = profile(P3, &gamma(2.2));
        for length in 0..good.len() {
            assert_eq!(Display::from_icc(&good[..length]), None, "{length}");
        }
        // Red and white that don't fit together.
        let mut wrong = P3;
        wrong[0][0] = 0.2;
        assert_eq!(Display::from_icc(&profile(wrong, &gamma(2.2))), None);
        let mut unknown = good.clone();
        unknown[16..20].copy_from_slice(b"CMYK");
        assert_eq!(Display::from_icc(&unknown), None);
        // Counts and places that lead nowhere.
        for at in 128..good.len() {
            let mut damaged = good.clone();
            damaged[at] = 255;
            let _ = Display::from_icc(&damaged);
        }
    }

    /// Prints what Windows says about the main monitor of this computer. Only reads.
    #[test]
    #[cfg(not(target_os = "macos"))]
    #[ignore = "depends on the computer"]
    fn this_monitor() {
        let file = system::profile(system::monitor(0));
        println!("{file:?}");
        let profile = file.and_then(|file| std::fs::read(file).ok());
        match profile.and_then(|profile| Display::from_icc(&profile)) {
            None => println!("nothing to do"),
            Some(display) => println!("{:?}\nsRGB red: {:?}", display.matrix, display.show([1.0, 0.0, 0.0])),
        }
    }
}
