//! Lens profiles of Lightroom and Camera Raw (`.lcp`), read where they are installed. Finds the one
//! for a photo and works out what it says about its zoom, aperture and distance. The formulas are
//! from Adobe's description of the format; how it goes from one measurement to the next was found by
//! comparing with 32 photos that Lightroom had corrected.

use std::path::{Path, PathBuf};

use crate::{
    lens::{Curve, FAR, Shot},
    profile, shelf,
    system,
    xml::{Node, unescape},
};

/// Adobe's unit for focal lengths. Not the 36 mm that a sensor has.
const WIDTH: f32 = 35.0;

#[derive(Debug)]
pub struct Profile {
    /// The name of the file, which is what edits remember.
    pub file: String,
    pub name: String,
    /// How much smaller the sensor was than 36 x 24 mm.
    crop: f32,
    measured: Vec<Measurement>,
}

/// What the lens did with one setting.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Measurement {
    focal: f32,
    /// In meters.
    distance: f32,
    /// In stops from f/1.
    aperture: f32,
    /// The focal length in units of the photo's longer side, if it was measured, too.
    exact_focal: Option<f32>,
    center: [f32; 2],
    bend: [f32; 3],
    dark: Option<[f32; 3]>,
    /// Size and bend of red and blue, compared with green.
    colors: Option<[[f32; 4]; 2]>,
}

impl Profile {
    /// The best one for a raw photo. `None` if there is none for this lens.
    pub fn find(shot: &Shot) -> Option<Self> {
        let names: Vec<Vec<String>> = shot.lens.iter().map(|name| words(name)).collect();
        let focal = shot.range.map(|[short, long, ..]| {
            if short == long { format!("{short}mm") } else { format!("{short}-{long}mm") }
        });
        let mut best: Option<(f32, PathBuf, String)> = None;
        for path in installed() {
            // There are thousands, so their names have to do at first.
            let file = words(&stem(&path));
            let fits = focal.as_ref().is_some_and(|focal| file.contains(focal))
                || names.iter().any(|name| shared(name, &file) > 0.6);
            if !fits {
                continue;
            }
            let Ok(bytes) = profile::read(&path) else { continue };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let points = Header::read(&text).points(shot, &names);
            if points > 0.0 && best.as_ref().is_none_or(|best| points > best.0) {
                best = Some((points, path, text));
            }
        }
        let (_, path, text) = best?;
        Self::parse(&path.file_name()?.to_string_lossy(), &text)
    }

    /// The one with this file name.
    pub fn named(file: &str) -> Option<Self> {
        let path = installed().into_iter().find(|path| path.file_name().is_some_and(|name| name == file))?;
        Self::parse(file, &String::from_utf8_lossy(&profile::read(&path).ok()?))
    }

    fn parse(file: &str, text: &str) -> Option<Self> {
        let root = Node::parse(text);
        let list = root.find("photoshop:CameraProfiles")?.find("rdf:Seq")?;
        let all: Vec<&Node> = list.children.iter().filter_map(|item| {
            // Values are either attributes of a node inside, or nodes themselves.
            item.child("rdf:Description").or(Some(item))
        }).collect();
        let first = all.first()?;
        let name = value(first, "LensPrettyName").or_else(|| value(first, "ProfileName"))?;
        let measured: Vec<Measurement> = all.iter().filter_map(|node| measurement(node)).collect();
        (!measured.is_empty()).then(|| Self {
            file: file.to_owned(),
            name,
            crop: number(first, "SensorFormatFactor").filter(|v| *v > 0.1).unwrap_or(1.0),
            measured,
        })
    }

    /// `size` is that of the photo in pixels.
    pub fn curve(&self, shot: &Shot, size: [f32; 2]) -> Option<Curve> {
        let long = size[0].max(size[1]);
        let half = size[0].hypot(size[1]) / 2.0 / long;
        let crop = shot.focal_35 / shot.focal;
        // The file rounds it, so better take the one that was measured.
        let is_other = crop.is_finite() && crop > 0.1 && (crop / self.crop - 1.0).abs() > 0.05;
        let crop = if is_other { crop } else { self.crop };
        let focal = if shot.focal > 0.0 { shot.focal } else { self.measured[0].focal };
        let focal_of = |m: &Measurement| match m.exact_focal {
            Some(exact) => exact * crop / self.crop,
            None => m.focal * crop / WIDTH,
        };
        let distance = |m: &Measurement| 1.0 / m.distance.max(0.01);
        let near = if shot.distance > 0.0 { 1.0 / shot.distance } else { 0.0 };
        let all: Vec<&Measurement> = self.measured.iter().collect();
        let stop = if shot.aperture > 0.0 { 2.0 * shot.aperture.log2() } else { f32::INFINITY };

        let [unit, x, y, k1, k2, k3] = mix(&all, |m| m.focal.max(0.1).ln(), focal.max(0.1).ln(), &|all| {
            mix(all, distance, near, &|all| {
                let m = all[0];
                [focal_of(m).ln(), m.center[0], m.center[1], m.bend[0], m.bend[1], m.bend[2]]
            })
        });
        let unit = half / unit.exp();
        let dark: Vec<&Measurement> = all.iter().filter(|m| m.dark.is_some()).copied().collect();
        let dark = if dark.is_empty() {
            [0.0; 3]
        } else {
            mix(&dark, |m| m.focal.max(0.1).ln(), focal.max(0.1).ln(), &|all| {
                mix(all, |m| m.aperture, stop, &|all| {
                    mix(all, distance, near, &|all| all[0].dark.unwrap_or_default())
                })
            })
        };
        let colors: Vec<&Measurement> = all.iter().filter(|m| m.colors.is_some()).copied().collect();
        let colors = (!colors.is_empty()).then(|| {
            mix::<_, 8>(&colors, |m| m.focal.max(0.1).ln(), focal.max(0.1).ln(), &|all| {
                mix(all, distance, near, &|all| {
                    let [red, blue] = all[0].colors.unwrap_or_default();
                    std::array::from_fn(|i| if i < 4 { red[i] } else { blue[i - 4] })
                })
            })
        });
        // 1 / (1 + a q + b q^2 + c q^3), as the beginning of a series. That is how Adobe does it, and
        // it stays sensible where the original gets too close to 0.
        let [a, b, c] = dark;
        let light = |q: f32| {
            let fourth = a.powi(4) + b * b + 2.0 * a * c - 3.0 * a * a * b;
            1.0 + q * (-a + q * (a * a - b + q * (2.0 * a * b - a.powi(3) - c + q * fourth)))
        };
        // With strong vignetting the beginning turns around where the whole keeps rising, which
        // would leave the corners darker than the middle. From there on it stays as it is.
        let turn = (0..256).map(|i| (i as f32 / 256.0 * FAR * unit).powi(2)).find(|&q| {
            let next = q + (FAR * unit).powi(2) / 256.0;
            let whole = |q: f32| 1.0 + q * (a + q * (b + q * c));
            light(next) < light(q) && whole(next) < whole(q)
        });
        let turn = turn.unwrap_or(f32::INFINITY);
        let curve = Curve::new(
            |r| {
                let q = (r * unit).powi(2);
                let bend = 1.0 + q * (k1 + q * (k2 + q * k3));
                let q = q * bend * bend;
                let [red, blue] = colors.map_or([1.0; 2], |c| {
                    [&c[..4], &c[4..]].map(|c| c[0] * (1.0 + q * (c[1] + q * (c[2] + q * c[3]))))
                });
                [bend * red, bend, bend * blue]
            },
            |r| light((r * unit).powi(2).min(turn)),
        );
        Some(curve.around([x, y]))
    }
}

/// Between the two measurements on either side of `at`, or the nearest one. `what` gets all that share
/// the same `key`.
pub(crate) fn mix<T, const N: usize>(
    all: &[&T],
    key: impl Fn(&T) -> f32,
    at: f32,
    what: &dyn Fn(&[&T]) -> [f32; N],
) -> [f32; N] {
    let below = all.iter().map(|m| key(m)).filter(|v| *v <= at).fold(f32::NEG_INFINITY, f32::max);
    let above = all.iter().map(|m| key(m)).filter(|v| *v >= at).fold(f32::INFINITY, f32::min);
    let of = |value: f32| {
        what(&all.iter().filter(|m| key(m) == value).copied().collect::<Vec<_>>())
    };
    if !below.is_finite() || below == above {
        return of(above);
    }
    if !above.is_finite() {
        return of(below);
    }
    let share = (at - below) / (above - below);
    let (from, to) = (of(below), of(above));
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * share)
}

fn value(node: &Node, name: &str) -> Option<String> {
    let name = format!("stCamera:{name}");
    let inner = node.child("rdf:Description");
    let attribute = node.attribute(&name).or_else(|| inner?.attribute(&name));
    if let Some(value) = attribute {
        return Some(unescape(value).into_owned());
    }
    let child = node.child(&name).or_else(|| inner?.child(&name))?;
    Some(child.text().into_owned())
}

fn number(node: &Node, name: &str) -> Option<f32> {
    let text = value(node, name)?;
    // Some are fractions.
    let number = match text.split_once('/') {
        Some((above, below)) => above.parse::<f32>().ok()? / below.parse::<f32>().ok()?,
        None => text.parse().ok()?,
    };
    number.is_finite().then_some(number)
}

fn measurement(node: &Node) -> Option<Measurement> {
    // Fisheyes have another model, and nobody wants them straight.
    let model = node.find("stCamera:PerspectiveModel")?;
    let list = |node: &Node, name: &str| {
        [1, 2, 3].map(|i| number(node, &format!("{name}{i}")).unwrap_or(0.0))
    };
    let color = |name: &str| {
        let node = model.find(&format!("stCamera:{name}"))?;
        let [a, b, c] = list(node, "RadialDistortParam");
        Some([number(node, "ScaleFactor").unwrap_or(1.0), a, b, c])
    };
    let center = ["ImageXCenter", "ImageYCenter"].map(|name| number(model, name).unwrap_or(0.5));
    let dark = model.find("stCamera:VignetteModel");
    Some(Measurement {
        focal: number(node, "FocalLength").unwrap_or(0.0),
        distance: number(node, "FocusDistance").unwrap_or(1e4),
        aperture: number(node, "ApertureValue").unwrap_or(0.0),
        exact_focal: number(model, "FocalLengthX").filter(|v| *v > 0.01),
        center: if center.iter().all(|v| (0.4..0.6).contains(v)) { center } else { [0.5; 2] },
        bend: list(model, "RadialDistortParam"),
        dark: dark.map(|node| list(node, "VignetteModelParam")),
        colors: color("ChromaticRedGreenModel").zip(color("ChromaticBlueGreenModel")).map(|(r, b)| [r, b]),
    })
}

/// What a profile is for. Reads only the first measurement, because all say the same.
struct Header {
    make: String,
    model: String,
    is_raw: bool,
    names: Vec<String>,
    pretty: String,
    range: Option<[f32; 4]>,
    crop: f32,
}

impl Header {
    fn read(text: &str) -> Self {
        let first = text.find("<rdf:li").map_or("", |start| {
            let rest = &text[start..];
            rest.find("PerspectiveModel").or(rest.find("FisheyeModel")).map_or(rest, |end| {
                &rest[..rest[..end].rfind('<').unwrap_or(end)]
            })
        });
        let root = Node::parse(first);
        let item = root.child("rdf:li");
        let node = item.and_then(|item| item.child("rdf:Description")).or(item);
        let text = |name: &str| node.and_then(|node| value(node, name)).unwrap_or_default();
        let others = node.and_then(|node| node.find("stCamera:AlternateLensNames")?.find("rdf:Seq"));
        let others = others.iter().flat_map(|list| &list.children).map(|name| name.text().into_owned());
        let range: Vec<f32> = text("LensInfo")
            .split_whitespace()
            .filter_map(|part| {
                let (above, below) = part.split_once('/')?;
                Some(above.parse::<f32>().ok()? / below.parse::<f32>().ok()?)
            })
            .collect();
        Self {
            make: text("Make"),
            model: text("Model"),
            is_raw: text("CameraRawProfile").eq_ignore_ascii_case("true"),
            names: std::iter::once(text("Lens")).chain(others).filter(|name| !name.is_empty()).collect(),
            pretty: text("LensPrettyName"),
            range: range.try_into().ok(),
            crop: text("SensorFormatFactor").parse().unwrap_or(1.0),
        }
    }

    /// How well it fits a photo. 0 if it is for something else.
    fn points(&self, shot: &Shot, names: &[Vec<String>]) -> f32 {
        let first = |make: &str| words(make).into_iter().next();
        // The others are for JPEGs, in which cameras have corrected some already.
        if !self.is_raw || first(&self.make) != first(&shot.make) {
            return 0.0;
        }
        let same_name = self.names.iter().any(|own| {
            let own = words(own);
            names.contains(&own)
        });
        let same_range = self.range.zip(shot.range).is_some_and(|(own, range)| {
            own.iter().zip(range).all(|(a, b)| (a - b).abs() < 0.11 || b == 0.0)
        });
        let pretty = words(&self.pretty);
        let same_build = |name: &&Vec<String>| build(name) == build(&pretty);
        let alike = names.iter().filter(same_build).map(|name| shared(name, &pretty)).fold(0.0, f32::max);
        // Several makers have a 23mm F1.4.
        if !same_name && !(same_range && alike > 0.7) {
            return 0.0;
        }
        let crop = shot.focal_35 / shot.focal;
        // Measured on a smaller sensor, it doesn't say what happens in the corners.
        let covers = !crop.is_finite() || self.crop < crop * 1.1;
        let same_camera = !self.model.is_empty() && words(&self.model) == words(&shot.model);
        let mut points = 1.0 + alike * 30.0;
        points += if same_name { 50.0 } else { 0.0 };
        points += if covers { 20.0 } else { 0.0 };
        points += if same_camera { 3.0 } else { 0.0 };
        points
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

/// Splits a name so that `18.0-55.0 mm f/3.5-5.6` and `18-55mm F3.5-5.6` are the same.
pub(crate) fn words(name: &str) -> Vec<String> {
    let name = name.to_lowercase().replace("f/", "f").replace('+', " plus ").replace(" mm", "mm");
    // Not "18.0", but "18".
    let split = |c: char| !c.is_alphanumeric() && c != '.' && c != '-';
    // Some write "EF24-105mm" and "50mmF1.8".
    let mut spaced = String::new();
    for word in name.split(split) {
        let letters = word.find(|c: char| c.is_ascii_digit()).unwrap_or(0);
        let (front, rest) = word.split_at(if word[letters..].contains("mm") { letters } else { 0 });
        let (rest, end) = rest.split_at(rest.find("mm").map_or(rest.len(), |at| at + 2));
        spaced += &format!("{front} {rest} {end} ");
    }
    let words = spaced.split(' ').map(|word| {
        let word = word.trim_matches(['.', '-']);
        let parts = word.split('-').map(|part| part.replace(".0mm", "mm"));
        let parts = parts.map(|part| part.strip_suffix(".0").map(str::to_owned).unwrap_or(part));
        parts.collect::<Vec<_>>().join("-")
    });
    words.filter(|word| !word.is_empty()).collect()
}

/// The share of the words of `name` that are in `other`, too.
fn shared(name: &[String], other: &[String]) -> f32 {
    let both = name.iter().filter(|word| other.contains(word)).count();
    both as f32 / name.len().max(1) as f32
}

/// What tells apart lenses that share a name otherwise: later versions, and converters behind them.
fn build(name: &[String]) -> Vec<&str> {
    let is_one = |word: &str| {
        matches!(word, "ii" | "iii" | "iv" | "v" | "vi" | "tc" | "converter" | "teleconverter" | "extender")
            || word.strip_suffix('x').is_some_and(|number| number.parse::<f32>().is_ok())
    };
    // "Di II" and "Di III" are for kinds of cameras.
    let after_di = |i: usize| i > 0 && name[i - 1] == "di";
    let all = name.iter().enumerate().filter(|(i, word)| is_one(word) && !after_di(*i));
    all.map(|(_, word)| word.as_str()).collect()
}

/// From 0 to about 1.3: whether two names mean the same lens. `maker` may be missing in one of them.
pub(crate) fn like(name: &[String], other: &[String], maker: &[String]) -> f32 {
    let without = |name: &[String]| -> Vec<String> {
        name.iter().filter(|word| maker.first() != Some(word)).cloned().collect()
    };
    let (plain, plain_other) = (without(name), without(other));
    let zoom = |name: &[String]| name.iter().find(|word| word.ends_with("mm")).cloned();
    let aperture = |name: &[String]| {
        name.iter().find(|word| word.strip_prefix('f').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))).cloned()
    };
    let digits = |word: Option<String>| word.map(|word| word.trim_matches(|c: char| !c.is_ascii_digit()).to_owned());
    if plain == plain_other && !plain.is_empty() {
        return 1.3;
    }
    if zoom(name) != zoom(other) || digits(aperture(name)) != digits(aperture(other)) || build(name) != build(other) {
        return 0.0;
    }
    let mut full = other.to_vec();
    full.extend(maker.iter().cloned());
    // Words that only one of them has count, but less if the photo doesn't have them.
    shared(name, &full) * (0.8 + 0.2 * shared(&plain_other, name))
}

fn installed() -> Vec<PathBuf> {
    let is_profile = |path: &PathBuf| path.extension().is_some_and(|end| end.eq_ignore_ascii_case("lcp"));
    let of = |folder: &Path| shelf::files(folder, 6).into_iter().filter(is_profile).collect::<Vec<_>>();
    let mut all: Vec<PathBuf> = shelf::own_folder().iter().flat_map(|folder| of(folder)).collect();
    all.extend(shelf::camera_raw().iter().flat_map(|base| of(&base.join("LensProfiles"))));
    if all.is_empty() {
        // Lightroom brings its own.
        let mut lightroom = shelf::folders(shelf::adobe_programs(), |name| name.contains("Lightroom"));
        if system::MAC {
            let inside = |folder: &PathBuf| shelf::folders(Some(folder.clone()), |name| name.ends_with(".app"));
            let programs: Vec<_> = lightroom.iter().flat_map(inside).collect();
            lightroom.extend(programs);
            lightroom.iter_mut().for_each(|folder| folder.push("Contents"));
        }
        let folders = lightroom.iter().map(|folder| folder.join("Resources/LensProfiles"));
        all = folders.map(|folder| of(&folder)).find(|files| !files.is_empty()).unwrap_or_default();
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(attributes: &str, measured: &[(f32, f32, f32, [f32; 3], [f32; 3])]) -> String {
        let items: String = measured.iter().map(|(focal, distance, aperture, bend, dark)| format!(
            r#"<rdf:li><rdf:Description {attributes} stCamera:FocalLength="{focal}"
            stCamera:FocusDistance="{distance}" stCamera:ApertureValue="{aperture}"><stCamera:PerspectiveModel>
            <rdf:Description stCamera:RadialDistortParam1="{}" stCamera:RadialDistortParam2="{}"
            stCamera:RadialDistortParam3="{}"><stCamera:VignetteModel stCamera:VignetteModelParam1="{}"
            stCamera:VignetteModelParam2="{}" stCamera:VignetteModelParam3="{}"/></rdf:Description>
            </stCamera:PerspectiveModel></rdf:Description></rdf:li>"#,
            bend[0], bend[1], bend[2], dark[0], dark[1], dark[2]
        )).collect();
        format!("<x><photoshop:CameraProfiles><rdf:Seq>{items}</rdf:Seq></photoshop:CameraProfiles></x>")
    }

    const ZOOM: &str = r#"stCamera:Make="SONY" stCamera:CameraRawProfile="True" stCamera:Lens="28-70mm F2.8 DG DN | Contemporary 021"
        stCamera:LensInfo="280/10 700/10 28/10 28/10" stCamera:LensPrettyName="SIGMA 28-70mm F2.8 DG DN C021"
        stCamera:SensorFormatFactor="1""#;

    fn shot() -> Shot {
        Shot {
            make: "Sony".into(),
            lens: vec!["28-70mm F2.8 DG DN | Contemporary 021".into()],
            range: Some([28.0, 70.0, 2.8, 2.8]),
            focal: 28.0,
            focal_35: 28.0,
            aperture: 8.0,
            ..Default::default()
        }
    }

    #[test]
    fn names_are_compared_without_their_spelling() {
        assert_eq!(words("18.0-55.0 mm f/3.5-5.6"), words("18-55mm F3.5-5.6"));
        assert_eq!(words("Galaxy S22+ Rear"), words("Galaxy S22 Plus Rear"));
        assert_eq!(words("EF24-105mm f/4L IS USM"), ["ef", "24-105mm", "f4l", "is", "usm"]);
    }

    #[test]
    fn only_profiles_for_this_lens_and_raws_fit() {
        let points = |attributes: &str, shot: &Shot| {
            let text = profile(attributes, &[(28.0, 1e4, 6.0, [0.0; 3], [0.0; 3])]);
            let names: Vec<_> = shot.lens.iter().map(|name| words(name)).collect();
            Header::read(&text).points(shot, &names)
        };
        let good = points(ZOOM, &shot());
        assert!(good > 90.0, "{good}");
        assert_eq!(points(&ZOOM.replace("True", "False"), &shot()), 0.0);
        assert_eq!(points(&ZOOM.replace("SONY", "Canon"), &shot()), 0.0);
        let other = Shot { lens: vec!["FE 50mm F1.8".into()], range: Some([50.0, 50.0, 1.8, 1.8]), ..shot() };
        assert_eq!(points(ZOOM, &other), 0.0);
        let unnamed = points(ZOOM, &Shot { lens: vec!["28-70mm F2.8 DG DN".into()], ..shot() });
        let another = Shot { lens: vec!["Tamron 28-70mm F2.8 Di III VXD".into()], ..shot() };
        assert_eq!(points(ZOOM, &another), 0.0);
        assert!(unnamed > 0.0 && unnamed < good);
    }

    #[test]
    fn corners_are_never_darker_than_the_part_before_them() {
        // The whole formula rises to 3 in the corner, its beginning falls again before that.
        let text = profile(ZOOM, &[(28.0, 1e4, 6.0, [0.0; 3], [-2.7, 5.57, -5.0])]);
        let curve = Profile::parse("a.lcp", &text).unwrap().curve(&shot(), [6000.0, 4000.0]).unwrap();
        let gains: Vec<f32> = (0..=100).map(|i| curve.gain_at(i as f32 / 100.0)).collect();
        assert!(gains.windows(2).all(|pair| pair[1] >= pair[0] - 1e-4), "{gains:?}");
        assert!(gains[100] > 1.5 && gains[100] < 3.0, "{}", gains[100]);
    }

    #[test]
    fn settings_between_measurements_are_mixed() {
        let text = profile(ZOOM, &[
            (28.0, 1e4, 6.0, [-0.2, 0.0, 0.0], [-0.5, 0.0, 0.0]),
            (28.0, 0.5, 6.0, [-0.4, 0.0, 0.0], [-0.5, 0.0, 0.0]),
            (28.0, 1e4, 4.0, [-0.2, 0.0, 0.0], [-1.0, 0.0, 0.0]),
            (70.0, 1e4, 6.0, [0.2, 0.0, 0.0], [0.0, 0.0, 0.0]),
        ]);
        let profile = Profile::parse("a.lcp", &text).unwrap();
        assert_eq!(profile.name, "SIGMA 28-70mm F2.8 DG DN C021");
        let size = [6000.0, 4000.0];
        let at = |shot: &Shot| {
            let curve = profile.curve(shot, size).unwrap();
            (curve.bend_at(1.0)[1] - 1.0, curve.gain_at(0.5) - 1.0)
        };
        let q = |focal: f32| (6000f32.hypot(4000.0) / 2.0 / 6000.0 * 35.0 / focal).powi(2);
        let (bend, gain) = at(&shot());
        assert!((bend + 0.2 * q(28.0)).abs() < 1e-3, "{bend}");
        // The series of 1 / (1 - 0.5 q).
        let half = q(28.0) / 4.0 * 0.5;
        assert!((gain - (half + half.powi(2) + half.powi(3) + half.powi(4))).abs() < 1e-3, "{gain}");
        // In the middle of a zoom, by the ratio of the focal lengths.
        let middle = (28f32 * 70.0).sqrt();
        assert!(at(&Shot { focal: middle, focal_35: middle, ..shot() }).0.abs() < 1e-3);
        assert!((at(&Shot { distance: 1.0, ..shot() }).0 + 0.3 * q(28.0)).abs() < 1e-3);
        assert!(at(&Shot { aperture: 4.0, ..shot() }).1 > gain * 1.5);
    }
}
