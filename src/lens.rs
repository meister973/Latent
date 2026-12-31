//! Straightens what lenses bend, brightens the corners they darken and lines up the colors they
//! spread. Pure math: where the numbers come from is in `lens_maker.rs` and `lens_profiles.rs`.
//!
//! *Recorded* places are where the sensor saw something, *corrected* ones where a perfect lens would
//! have put it. Textures, masks and healing are recorded; the crop and the screen are corrected.
//! Radii are in units of half the photo's diagonal, so 1 is a corner.

use std::sync::{Arc, Mutex};

use crate::{
    edits,
    edits::Name,
    fringes::Fringes,
    lens_profiles, lensfun,
    raw::{Flips, Negative},
};

/// How many radii the shader gets. The same number is in `image.wgsl`.
pub const STEPS: usize = 129;
/// Radii go on past the corners, because there may be more to see there.
pub(crate) const FAR: f32 = 1.3;
/// Nothing sensible needs more than this. Numbers in files can be wrong.
const MOST_BENT: f32 = 0.6;
const MOST_DARK: f32 = 16.0;

/// What a lens does at each distance from its middle, sampled evenly from 0 to [`FAR`].
#[derive(Clone, Debug, PartialEq)]
pub struct Curve {
    /// The middle of the lens, in units of the stored photo.
    pub center: [f32; 2],
    /// By corrected radius: the recorded radius divided by it, for red, green and blue.
    bend: Vec<[f32; 3]>,
    /// By recorded radius: how much brighter it has to be.
    gain: Vec<f32>,
}

/// Enough for the shader to not see the steps after another round of interpolation.
const SAMPLES: usize = 513;

impl Curve {
    pub fn new(bend: impl Fn(f32) -> [f32; 3], gain: impl Fn(f32) -> f32) -> Self {
        let radii = || (0..SAMPLES).map(|i| i as f32 / (SAMPLES - 1) as f32 * FAR);
        let sane = |v: f32, most: f32| if v.is_finite() { v.clamp(1.0 / most, most) } else { 1.0 };
        Self {
            center: [0.5; 2],
            bend: radii().map(|r| bend(r).map(|v| sane(v, 1.0 + MOST_BENT))).collect(),
            gain: radii().map(|r| sane(gain(r), MOST_DARK)).collect(),
        }
    }

    /// The same with another middle.
    pub fn around(self, center: [f32; 2]) -> Self {
        Self { center, ..self }
    }

    /// Whether it says where red and blue are.
    fn has_colors(&self) -> bool {
        self.bend.iter().any(|[red, green, blue]| (red / green - 1.0).abs().max((blue / green - 1.0).abs()) > 1e-6)
    }

    /// The same with `colors`: red and blue radius by the recorded one of green, divided by it.
    fn with_colors(mut self, colors: impl Fn(f32) -> [f32; 2]) -> Self {
        for (i, bend) in self.bend.iter_mut().enumerate() {
            let green = bend[1];
            let [red, blue] = colors(i as f32 / (SAMPLES - 1) as f32 * FAR * green);
            *bend = [green * red, green, green * blue];
        }
        self
    }

    fn sample<const N: usize>(list: &[[f32; N]], r: f32) -> [f32; N] {
        let at = (r / FAR * (SAMPLES - 1) as f32).clamp(0.0, (SAMPLES - 1) as f32);
        let i = (at as usize).min(SAMPLES - 2);
        let part = at - i as f32;
        std::array::from_fn(|c| list[i][c] + (list[i + 1][c] - list[i][c]) * part)
    }

    pub fn bend_at(&self, r: f32) -> [f32; 3] {
        Self::sample(&self.bend, r)
    }

    pub fn gain_at(&self, r: f32) -> f32 {
        Self::sample(self.gain.as_chunks::<1>().0, r)[0]
    }

    /// The user's settings applied to it, for a stored photo of `size` pixels.
    pub fn table(&self, wanted: &edits::Lens, size: [f32; 2]) -> Table {
        let straight = wanted.distortion / 100.0;
        let bright = wanted.vignetting / 100.0;
        let bend = |r: f32| {
            let [red, green, blue] = self.bend_at(r);
            let bent = 1.0 + (green - 1.0) * straight;
            // How far apart the colors are doesn't depend on how much of the rest is undone.
            let apart = |v: f32| if wanted.fringes { bent * v / green } else { bent };
            [apart(red), bent, apart(blue)]
        };
        let half = size[0].hypot(size[1]) / 2.0;
        let units = size.map(|side| side / half.max(1.0));
        let zoom = zoom(|r| bend(r)[1], self.center, units);
        let points = (0..STEPS)
            .map(|i| {
                let r = i as f32 / (STEPS - 1) as f32 * FAR;
                let [red, green, blue] = bend(r / zoom);
                let gain = 1.0 + (self.gain_at(r / zoom * green) - 1.0) * bright;
                [red / zoom, green / zoom, blue / zoom, gain]
            })
            .collect::<Vec<_>>();
        let apart = points.iter().any(|[r, g, b, _]| (r - g).abs().max((b - g).abs()) > 2e-6);
        Table { center: self.center, units, points, fringes: apart }
    }
}

/// How much the corrected photo has to be enlarged so that it is just full, without empty edges.
/// Less than 1 if it can show more. Lightroom does the same.
fn zoom(bend: impl Fn(f32) -> f32, center: [f32; 2], units: [f32; 2]) -> f32 {
    const PLACES: usize = 64;
    // Which way to the edge, and how far that is.
    let mut edge = Vec::with_capacity(PLACES * 4 + 4);
    for i in 0..=PLACES {
        let along = i as f32 / PLACES as f32;
        for (axis, at) in [(0, 0.0), (0, 1.0), (1, 0.0), (1, 1.0)] {
            let mut place = [along; 2];
            place[axis] = at;
            let way = [(place[0] - center[0]) * units[0], (place[1] - center[1]) * units[1]];
            // Along the border there is no limit, only across it.
            edge.push(way[0].hypot(way[1]));
        }
    }
    let mut zoom = 1.0f32;
    for _ in 0..40 {
        let next = edge.iter().map(|r| bend(r / zoom)).fold(0.0, f32::max);
        if (next - zoom).abs() < 1e-6 {
            break;
        }
        zoom = next;
    }
    zoom
}

/// What to do for one photo with its settings. Goes to the shader as it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub center: [f32; 2],
    /// Texture coordinates times this are in units of half the diagonal.
    pub units: [f32; 2],
    /// By corrected radius: recorded radius of red, green and blue divided by it, and the gain.
    pub points: Vec<[f32; 4]>,
    /// The colors are at different places.
    pub fringes: bool,
}

impl Table {
    /// The shader multiplies radii with this to find the point.
    pub const SCALE: f32 = (STEPS - 1) as f32 / FAR;

    /// The point for this corrected radius.
    pub fn at(&self, r: f32) -> [f32; 4] {
        let at = (r * Self::SCALE).min((STEPS - 1) as f32);
        let i = (at as usize).min(STEPS - 2);
        let part = at - i as f32;
        std::array::from_fn(|c| self.points[i][c] + (self.points[i + 1][c] - self.points[i][c]) * part)
    }

    /// Where the sensor saw what belongs here. Both in units of the stored photo.
    pub fn recorded(&self, corrected: [f32; 2]) -> [f32; 2] {
        let way = [corrected[0] - self.center[0], corrected[1] - self.center[1]];
        let bend = self.at((way[0] * self.units[0]).hypot(way[1] * self.units[1]))[1];
        std::array::from_fn(|i| self.center[i] + way[i] * bend)
    }

    /// The way back.
    pub fn corrected(&self, recorded: [f32; 2]) -> [f32; 2] {
        let way = [recorded[0] - self.center[0], recorded[1] - self.center[1]];
        let goal = (way[0] * self.units[0]).hypot(way[1] * self.units[1]);
        let mut r = goal;
        for _ in 0..30 {
            r = (r + goal / self.at(r)[1]) / 2.0;
        }
        let bend = self.at(r)[1];
        std::array::from_fn(|i| self.center[i] + way[i] / bend)
    }
}

/// A [`Table`] for places in the upright photo.
#[derive(Clone, Debug)]
pub struct Upright {
    pub table: Arc<Table>,
    pub orientation: Flips,
}

impl Upright {
    pub fn recorded(&self, corrected: [f32; 2]) -> [f32; 2] {
        let stored = self.orientation.upright_to_stored(corrected);
        self.orientation.stored_to_upright(self.table.recorded(stored))
    }

    pub fn corrected(&self, recorded: [f32; 2]) -> [f32; 2] {
        let stored = self.orientation.upright_to_stored(recorded);
        self.orientation.stored_to_upright(self.table.corrected(stored))
    }
}

/// What the file says about how the photo was taken.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shot {
    pub make: String,
    pub model: String,
    /// All names that are known for the lens.
    pub lens: Vec<String>,
    /// Shortest and longest focal length, and the largest aperture at each.
    pub range: Option<[f32; 4]>,
    /// In millimeters, as written on the lens. 0 if unknown, like the others.
    pub focal: f32,
    /// What it would be on a sensor of 36 x 24 mm.
    pub focal_35: f32,
    pub aperture: f32,
    /// To what is in focus, in meters.
    pub distance: f32,
    /// How long the shutter was open, in seconds.
    pub shutter: f32,
    pub iso: u32,
}

impl Shot {
    /// The settings of the camera, like "ISO 400   35 mm   f/1.8   1/200 s". Only what is known.
    pub fn settings(&self) -> String {
        let round = |v: f32| (v * 10.0).round() / 10.0;
        let shutter = match self.shutter {
            0.0 => String::new(),
            // Cameras write 0.3 for a third of a second, and 1/3 looks more exact than that is.
            v if v >= 0.3 => format!("{} s", round(v)),
            v => format!("1/{:.0} s", 1.0 / v),
        };
        let known = |v: f32, text: String| if v > 0.0 { text } else { String::new() };
        let all = [
            known(self.iso as f32, format!("ISO {}", self.iso)),
            known(self.focal, format!("{} mm", round(self.focal))),
            known(self.aperture, format!("f/{}", round(self.aperture))),
            shutter,
        ];
        all.into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join("   ")
    }
}

/// Numbers for a kind of lens that somebody has measured.
#[derive(Debug)]
pub enum Profile {
    /// Installed with Lightroom or Camera Raw.
    Adobe(lens_profiles::Profile),
    /// From the database that comes with this program.
    Free(lensfun::Profile),
}

impl Profile {
    /// Remembers the last one, because the next photo is usually from the same lens.
    fn find(shot: &Shot) -> Option<Arc<Self>> {
        static LAST: Mutex<Option<(Shot, Option<Arc<Profile>>)>> = Mutex::new(None);
        // The rest only matters for what the profile says, but not if it fits. A smaller part of
        // the sensor can make a difference.
        let crop = (shot.focal_35 / shot.focal * 10.0).round();
        let focal_35 = if crop.is_finite() { crop } else { 0.0 };
        let key = Shot { focal: 1.0, focal_35, aperture: 0.0, distance: 0.0, shutter: 0.0, iso: 0, ..shot.clone() };
        if let Some((last, found)) = &*lock(&LAST)
            && *last == key
        {
            return found.clone();
        }
        let adobe = lens_profiles::Profile::find(shot).map(Self::Adobe);
        let found = adobe.or_else(|| lensfun::Profile::find(shot).map(Self::Free)).map(Arc::new);
        *lock(&LAST) = Some((key, found.clone()));
        found
    }

    fn named(file: &str, shot: &Shot) -> Option<Self> {
        if file.starts_with(lensfun::PREFIX) {
            return lensfun::Profile::named(file, shot).map(Self::Free);
        }
        lens_profiles::Profile::named(file).map(Self::Adobe)
    }

    fn curve(&self, shot: &Shot, size: [f32; 2]) -> Option<Curve> {
        match self {
            Self::Adobe(profile) => profile.curve(shot, size),
            Self::Free(profile) => Some(profile.curve(shot)),
        }
    }

    /// What edits remember.
    pub fn file(&self) -> &str {
        match self {
            Self::Adobe(profile) => &profile.file,
            Self::Free(profile) => &profile.file,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Adobe(profile) => &profile.name,
            Self::Free(profile) => &profile.name,
        }
    }
}

/// All that is known about the lens of one photo.
#[derive(Default)]
pub struct Lenses {
    pub shot: Shot,
    /// What the camera wrote down about its lens.
    camera: Option<Curve>,
    /// What the photo itself shows about its colors, if the camera didn't write that down.
    fringes: Option<Fringes>,
    /// The best profile for this lens. `None` until somebody asked.
    matching: Mutex<Option<Option<Arc<Profile>>>>,
    /// The last one that somebody chose instead.
    chosen: Mutex<Option<(Name, Option<Arc<Profile>>)>>,
    last: Mutex<Option<(edits::Lens, [f32; 2], Option<Arc<Table>>)>>,
}

/// To choose what the camera wrote down, instead of the name of a file.
pub const CAMERA: &str = "camera";

impl Lenses {
    pub fn new(mut shot: Shot, camera: Option<Curve>) -> Self {
        // Some cameras don't say how large their sensor is, and profiles may be made with another.
        if shot.focal > 0.0 && shot.focal_35 <= 0.0 {
            shot.focal_35 = lensfun::crop(&shot).map_or(0.0, |crop| shot.focal * crop);
        }
        Self { shot, camera, ..Default::default() }
    }

    /// Also find out from the photo how far the colors are apart, unless the camera said so.
    pub fn measured(mut self, negative: &Negative) -> Self {
        if !self.camera.as_ref().is_some_and(Curve::has_colors) {
            self.fringes = Fringes::measure(negative);
        }
        self
    }

    /// What the camera says, together with the colors in the photo.
    pub fn of_camera(&self, size: [f32; 2]) -> Option<Curve> {
        self.camera.as_ref()?;
        self.curve(Name::new(CAMERA), size)
    }

    pub fn has_fringes(&self) -> bool {
        self.fringes.is_some()
    }

    pub fn has_camera(&self) -> bool {
        self.camera.is_some()
    }

    /// The profile for this lens. Looks through folders the first time.
    pub fn matching(&self) -> Option<Arc<Profile>> {
        let mut matching = lock(&self.matching);
        matching.get_or_insert_with(|| Profile::find(&self.shot)).clone()
    }

    /// The profile with this file name, `None` if it isn't there.
    fn profile(&self, file: Name) -> Option<Arc<Profile>> {
        if let Some(profile) = self.matching().filter(|profile| profile.file() == file.get()) {
            return Some(profile);
        }
        let mut chosen = lock(&self.chosen);
        if chosen.as_ref().is_none_or(|(last, _)| *last != file) {
            *chosen = Some((file, Profile::named(file.get(), &self.shot).map(Arc::new)));
        }
        chosen.as_ref()?.1.clone()
    }

    /// The camera knows best where the colors are, then the photo. Many profiles say nothing about
    /// them, or were made with another camera.
    fn curve(&self, wanted: Name, size: [f32; 2]) -> Option<Curve> {
        let known = self.known(wanted, size);
        if let (Some(known), Some(camera)) = (&known, &self.camera)
            && camera.has_colors()
        {
            // By corrected radius, but colors change too slowly for that to matter.
            let colors = |r: f32| {
                let [red, green, blue] = camera.bend_at(r);
                [red / green, blue / green]
            };
            return Some(known.clone().with_colors(colors));
        }
        let Some(fringes) = self.fringes else { return known };
        let known = known.unwrap_or_else(|| Curve::new(|_| [1.0; 3], |_| 1.0));
        Some(known.with_colors(|r| fringes.at(r)))
    }

    fn known(&self, wanted: Name, size: [f32; 2]) -> Option<Curve> {
        let of = |profile: Arc<Profile>| profile.curve(&self.shot, size);
        match wanted.get() {
            CAMERA => self.camera.clone(),
            "" => self.camera.clone().or_else(|| of(self.matching()?)),
            _ => of(self.profile(wanted)?),
        }
    }

    /// What is in use, to show it. `None` if nothing is known about this lens.
    pub fn describe(&self, wanted: Name) -> Option<String> {
        let camera = || self.camera.is_some().then(|| "From the camera".to_owned());
        let matching = || self.matching().map(|profile| profile.name().to_owned());
        match wanted.get() {
            CAMERA => camera(),
            "" => camera().or_else(matching),
            file => Some(match self.profile(wanted) {
                Some(profile) => profile.name().to_owned(),
                None => format!("{} (not on this computer)", file.trim_end_matches(".lcp")),
            }),
        }
    }

    /// `None` if there is nothing to correct. `size` is that of the stored photo.
    pub fn table(&self, wanted: &edits::Lens, size: [f32; 2]) -> Option<Arc<Table>> {
        if !wanted.on {
            return None;
        }
        let mut last = lock(&self.last);
        if let Some((for_, of, table)) = &*last
            && (for_, *of) == (wanted, size)
        {
            return table.clone();
        }
        let table = self.curve(wanted.profile, size).map(|curve| Arc::new(curve.table(wanted, size)));
        *last = Some((*wanted, size, table.clone()));
        table
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [f32; 2] = [6000.0, 4000.0];

    /// Bends straight lines outwards, like most zooms at the wide end.
    fn barrel() -> Curve {
        Curve::new(|r| [1.0 - 0.05 * r * r, 1.0 - 0.05 * r * r, 1.001 - 0.05 * r * r], |r| 1.0 + r * r)
    }

    fn lens() -> edits::Lens {
        edits::Lens::default()
    }

    #[test]
    fn camera_settings_are_written_as_on_the_camera() {
        let shot = Shot { iso: 400, focal: 35.0, aperture: 1.8, shutter: 0.005, ..Default::default() };
        assert_eq!(shot.settings(), "ISO 400   35 mm   f/1.8   1/200 s");
        assert_eq!(Shot { shutter: 2.5, focal: 4.25, ..Default::default() }.settings(), "4.3 mm   2.5 s");
        assert_eq!(Shot::default().settings(), "");
    }

    #[test]
    fn nothing_changes_without_strength() {
        let none = edits::Lens { distortion: 0.0, vignetting: 0.0, fringes: false, ..lens() };
        let table = barrel().table(&none, SIZE);
        assert!(table.points.iter().flatten().all(|v| (v - 1.0).abs() < 1e-5));
        assert!(!table.fringes && barrel().table(&lens(), SIZE).fringes);
    }

    #[test]
    fn the_corrected_photo_is_just_full() {
        for bent in [-0.08, 0.05, 0.0] {
            let curve = Curve::new(|r| [1.0 + bent * r * r; 3], |_| 1.0);
            for size in [SIZE, [4000.0, 6000.0]] {
                let table = curve.table(&lens(), size);
                let mut least = f32::INFINITY;
                for i in 0..=100 {
                    let t = i as f32 / 100.0;
                    for place in [[t, 0.0], [t, 1.0], [0.0, t], [1.0, t]] {
                        let [x, y] = table.recorded(place);
                        least = least.min(x).min(y).min(1.0 - x).min(1.0 - y);
                    }
                }
                assert!((-1e-4..1e-3).contains(&least), "{bent} {size:?}: {least}");
            }
        }
    }

    #[test]
    fn places_go_there_and_back() {
        let orientation = Flips { transpose: true, horizontal: true, vertical: false };
        let mut curve = barrel();
        curve.center = [0.51, 0.48];
        let lens = Upright { table: Arc::new(curve.table(&lens(), SIZE)), orientation };
        for place in [[0.5, 0.5], [0.0, 0.0], [0.9, 0.2], [0.3, 1.0]] {
            let back = lens.corrected(lens.recorded(place));
            assert!((0..2).all(|i| (back[i] - place[i]).abs() < 1e-5), "{place:?} {back:?}");
        }
        assert!(lens.recorded([0.9, 0.2]) != [0.9, 0.2]);
    }

    #[test]
    fn colors_come_from_the_camera_or_the_photo() {
        let apart = |lenses: &Lenses| {
            let [red, green, blue, _] = lenses.table(&lens(), SIZE)?.at(0.5);
            Some([red / green - 1.0, blue / green - 1.0])
        };
        let plain = Curve::new(|r| [1.0 - 0.05 * r * r; 3], |_| 1.0);
        let fringes = Some(Fringes::new([0.002, 0.0], [0.0; 2]));
        let near = |found: Option<[f32; 2]>, wanted: [f32; 2]| {
            found.unwrap().iter().zip(wanted).all(|(a, b)| (a - b).abs() < 2e-5)
        };
        let of = |camera, fringes| Lenses { camera, fringes, ..Default::default() };
        assert!(near(apart(&of(Some(barrel()), fringes)), [0.0, 0.001]));
        assert!(near(apart(&of(Some(plain), fringes)), [0.002, 0.0]));
        // A lens that nobody knows.
        assert!(near(apart(&of(None, fringes)), [0.002, 0.0]));
        assert_eq!(apart(&of(None, None)), None);
    }

    #[test]
    fn numbers_that_make_no_sense_do_no_harm() {
        let table = Curve::new(|r| [f32::NAN, 1e9 * r, -5.0], |r| -1.0 / r).table(&lens(), SIZE);
        assert!(table.points.iter().flatten().all(|v| v.is_finite() && *v > 0.0));
    }
}
