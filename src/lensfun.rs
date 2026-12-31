//! The free lens database of the lensfun project, which is part of the program (`data/README.md`).
//! For lenses that neither the camera nor an installed Adobe profile knows, and to choose one by
//! hand. It is unpacked for each question and never kept. The formulas are from the documentation
//! of its format.

use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;

use crate::{
    lens::{Curve, Shot},
    lens_profiles::{like, mix, words},
    xml::Node,
};

/// What edits remember is this and the name of the lens.
pub const PREFIX: &str = "lensfun:";
const DATA: &[u8] = include_bytes!("../data/lensfun.xml.z");

#[derive(Debug)]
pub struct Profile {
    /// With [`PREFIX`].
    pub file: String,
    pub name: String,
    /// Each measured on one kind of sensor.
    bends: Set<Bend>,
    colors: Set<Colors>,
    darks: Set<Dark>,
}

/// All measurements of one kind.
#[derive(Debug)]
struct Set<T> {
    /// How much smaller the sensor was than 36 x 24 mm.
    crop: f32,
    /// Half its diagonal, in units of half its short side.
    short: f32,
    all: Vec<T>,
}

impl<T> Default for Set<T> {
    fn default() -> Self {
        Self { crop: 1.0, short: 1.0, all: Vec::new() }
    }
}

/// Recorded by corrected radius, as factors of 1, r, r^2, r^3 and r^4.
#[derive(Debug)]
struct Bend {
    focal: f32,
    terms: [f32; 5],
}

/// Radius of red and blue by that of green, as factors of 1, r and r^2 each.
#[derive(Debug)]
struct Colors {
    focal: f32,
    terms: [f32; 6],
}

#[derive(Debug)]
struct Dark {
    focal: f32,
    /// In stops from f/1.
    aperture: f32,
    /// In meters.
    distance: f32,
    terms: [f32; 3],
}

fn data() -> String {
    let bytes = decompress_to_vec_zlib_with_limit(DATA, 1 << 24).unwrap_or_default();
    String::from_utf8(bytes).unwrap_or_default()
}

/// What is inside each `<name>`, without reading the rest.
fn each<'a>(text: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let (start, end) = (format!("<{name}>"), format!("</{name}>"));
    let mut rest = text;
    std::iter::from_fn(move || {
        let from = rest.find(&start)? + start.len();
        let to = from + rest[from..].find(&end)?;
        let inside = &rest[from..to];
        rest = &rest[to..];
        Some(inside)
    })
}

/// The beginning of a lens or camera, before the numbers.
struct Header<'a> {
    text: &'a str,
    /// The one that every entry of this lens has, and maybe a nicer one.
    models: Vec<String>,
    maker: String,
    mounts: Vec<&'a str>,
    crop: f32,
}

impl<'a> Header<'a> {
    fn read(text: &'a str) -> Self {
        let head = &text[..text.find("<calibration>").unwrap_or(text.len())];
        let root = Node::parse(head);
        let all = |name: &'static str| root.children.iter().filter(move |node| node.name == name);
        Self {
            text,
            models: all("model").map(|node| node.text().into_owned()).collect(),
            maker: all("maker").last().map(|node| node.text().into_owned()).unwrap_or_default(),
            mounts: each(head, "mount").collect(),
            crop: number(root.child("cropfactor")).unwrap_or(1.0),
        }
    }

    /// Fisheyes have their own way to bend, and nobody wants them straight.
    fn is_straight(&self) -> bool {
        each(self.text, "type").all(|kind| kind.trim() == "rectilinear")
    }

    /// To show it, with the maker in front.
    fn title(&self) -> String {
        let name = self.models.last().map_or("", |name| name);
        let first = |text: &str| words(text).into_iter().next();
        // "fixed lens" says nothing.
        let name = if name.starts_with("fixed lens") { &self.models[0] } else { name };
        if first(name) == first(&self.maker) { name.to_owned() } else { format!("{} {name}", self.maker) }
    }
}

fn number(node: Option<&Node>) -> Option<f32> {
    node?.text().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0)
}

struct Camera {
    mount: String,
    crop: f32,
}

fn camera(text: &str, shot: &Shot) -> Option<Camera> {
    let without_maker = |model: &str, maker: &str| {
        let maker = words(maker);
        let mut words = words(model);
        words.retain(|word| maker.first() != Some(word));
        words
    };
    let wanted = without_maker(&shot.model, &shot.make);
    if wanted.is_empty() {
        return None;
    }
    let maker = words(&shot.make);
    each(text, "camera").map(Header::read).find_map(|camera| {
        let is_it = camera.models.iter().any(|model| without_maker(model, &camera.maker) == wanted)
            // Some makers have changed their names since, like Pentax and OM.
            && (words(&camera.maker).first() == maker.first()
                || camera.models.iter().any(|model| *model == shot.model));
        is_it.then(|| Camera { mount: camera.mounts.first().map_or("", |v| v).to_owned(), crop: camera.crop })
    })
}

/// How much smaller the sensor of this camera is than 36 x 24 mm.
pub fn crop(shot: &Shot) -> Option<f32> {
    camera(&data(), shot).map(|camera| camera.crop)
}

/// What the photo says, or the camera if that is more exact.
fn crop_of(shot: &Shot, camera: Option<&Camera>) -> Option<f32> {
    let said = Some(shot.focal_35 / shot.focal).filter(|v| v.is_finite() && *v > 0.1);
    let known = camera.map(|camera| camera.crop);
    match (said, known) {
        // Focal lengths are rounded. If they are far apart, only a part of the sensor was used.
        (Some(said), Some(known)) if (said / known - 1.0).abs() > 0.08 => Some(said),
        (said, known) => known.or(said),
    }
}

impl Profile {
    /// The best one for a photo.
    pub fn find(shot: &Shot) -> Option<Self> {
        let text = data();
        let camera = camera(&text, shot);
        let crop = crop_of(shot, camera.as_ref());
        let names: Vec<_> = shot.lens.iter().map(|name| words(name)).filter(|name| !name.is_empty()).collect();
        let mount = camera.as_ref().map_or("", |camera| &camera.mount);
        let mut best: Option<(f32, String)> = None;
        let mut built_in = None;
        for lens in each(&text, "lens").map(Header::read) {
            // Measured on a smaller sensor, it doesn't say what happens in the corners.
            if !lens.is_straight() || crop.is_some_and(|crop| lens.crop > crop * 1.04) {
                continue;
            }
            let same_mount = lens.mounts.contains(&mount);
            // Mounts in small letters belong to one camera, whose lens can't be taken off.
            let fixed = mount.starts_with(|c: char| c.is_lowercase());
            if fixed && same_mount && built_in.is_none() && !lens.models.iter().any(|name| name.contains(", with")) {
                built_in = Some(lens.models[0].clone());
            }
            let maker = words(&lens.maker);
            let own = lens.models.iter().map(|model| words(model)).collect::<Vec<_>>();
            let alike = names.iter().flat_map(|name| own.iter().map(|own| like(name, own, &maker))).fold(0.0, f32::max);
            let points = alike + if same_mount { 0.1 } else { 0.0 };
            if alike > 0.7 && best.as_ref().is_none_or(|best| points > best.0) {
                best = Some((points, lens.models[0].clone()));
            }
        }
        let name = best.map(|(_, name)| name).or(built_in)?;
        Self::read(&text, &name, crop)
    }

    /// The one that edits remember by this name.
    pub fn named(file: &str, shot: &Shot) -> Option<Self> {
        let text = data();
        let crop = crop_of(shot, camera(&text, shot).as_ref());
        Self::read(&text, file.strip_prefix(PREFIX)?, crop)
    }

    /// Several entries can be about the same lens, on other sensors or with other measurements. Each
    /// kind comes from the smallest sensor that covers the photo.
    fn read(text: &str, name: &str, crop: Option<f32>) -> Option<Self> {
        let mut found: Vec<_> = each(text, "lens")
            .filter(|lens| lens.contains("<calibration>"))
            .map(Header::read)
            .filter(|lens| lens.models.first().is_some_and(|model| model == name))
            .collect();
        let most = crop.unwrap_or(0.0) * 1.04;
        found.sort_by(|a, b| {
            let key = |lens: &Header| (lens.crop > most, if lens.crop > most { lens.crop } else { -lens.crop });
            key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut profile = Self {
            file: format!("{PREFIX}{name}"),
            name: found.first()?.title(),
            bends: Set::default(),
            colors: Set::default(),
            darks: Set::default(),
        };
        for lens in found {
            let root = Node::parse(lens.text);
            let Some(list) = root.child("calibration") else { continue };
            let shape = root.child("aspect-ratio").and_then(|node| {
                let text = node.text();
                let (long, short) = text.split_once(':').unwrap_or((&text, "1"));
                Some(long.parse::<f32>().ok()? / short.parse::<f32>().ok()?)
            });
            let short = shape.filter(|v| (0.2..5.0).contains(v)).unwrap_or(1.5).hypot(1.0);
            let of = |name: &'static str| list.children.iter().filter(move |node| node.name == name);
            fill(&mut profile.bends, lens.crop, short, of("distortion").filter_map(bend));
            fill(&mut profile.colors, lens.crop, short, of("tca").filter_map(colors));
            fill(&mut profile.darks, lens.crop, short, of("vignetting").filter_map(dark));
        }
        let is_empty = profile.bends.all.is_empty() && profile.darks.all.is_empty() && profile.colors.all.is_empty();
        (!is_empty).then_some(profile)
    }

    pub fn curve(&self, shot: &Shot) -> Curve {
        let crop = |own: f32| {
            let crop = shot.focal_35 / shot.focal;
            if crop.is_finite() && crop > 0.1 { crop } else { own }
        };
        let first = [
            self.bends.all.first().map(|m| m.focal),
            self.darks.all.first().map(|m| m.focal),
            self.colors.all.first().map(|m| m.focal),
        ];
        let focal = if shot.focal > 0.0 { shot.focal } else { first.into_iter().flatten().next().unwrap_or(1.0) };
        let at = focal.ln();
        let log = |focal: f32| focal.max(0.1).ln();

        let all: Vec<&Bend> = self.bends.all.iter().collect();
        let bends = if all.is_empty() { [1.0, 0.0, 0.0, 0.0, 0.0] } else { mix(&all, |m| log(m.focal), at, &|all| all[0].terms) };
        let bend_unit = self.bends.short * self.bends.crop / crop(self.bends.crop);

        let all: Vec<&Colors> = self.colors.all.iter().collect();
        let colors = if all.is_empty() { [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] } else { mix(&all, |m| log(m.focal), at, &|all| all[0].terms) };
        let color_unit = self.colors.short * self.colors.crop / crop(self.colors.crop);

        let all: Vec<&Dark> = self.darks.all.iter().collect();
        let stop = if shot.aperture > 0.0 { 2.0 * shot.aperture.log2() } else { f32::INFINITY };
        let near = if shot.distance > 0.0 { 1.0 / shot.distance } else { 0.0 };
        let darks = if all.is_empty() {
            [0.0; 3]
        } else {
            mix(&all, |m| log(m.focal), at, &|all| {
                mix(all, |m| m.aperture, stop, &|all| {
                    mix(all, |m| 1.0 / m.distance.max(0.01), near, &|all| all[0].terms)
                })
            })
        };
        let dark_unit = self.darks.crop / crop(self.darks.crop);

        Curve::new(
            |r| {
                let t = r * bend_unit;
                let green = bends.iter().rev().fold(0.0, |sum, term| sum * t + term);
                let t = r * green * color_unit;
                let apart = |c: &[f32]| green * (c[0] + t * (c[1] + t * c[2]));
                [apart(&colors[..3]), green, apart(&colors[3..])]
            },
            |r| {
                let q = (r * dark_unit).powi(2);
                1.0 / (1.0 + q * (darks[0] + q * (darks[1] + q * darks[2]))).max(0.05)
            },
        )
    }
}

fn fill<T>(set: &mut Set<T>, crop: f32, short: f32, all: impl Iterator<Item = T>) {
    if set.all.is_empty() {
        *set = Set { crop, short, all: all.collect() };
    }
}

fn value(node: &Node, name: &str) -> Option<f32> {
    node.attribute(name)?.parse().ok().filter(|v: &f32| v.is_finite())
}

fn bend(node: &Node) -> Option<Bend> {
    let of = |name: &str| value(node, name).unwrap_or(0.0);
    let terms = match node.attribute("model")? {
        "poly3" => [1.0 - of("k1"), 0.0, of("k1"), 0.0, 0.0],
        "poly5" => [1.0, 0.0, of("k1"), 0.0, of("k2")],
        "ptlens" => {
            let [a, b, c] = ["a", "b", "c"].map(of);
            [1.0 - a - b - c, c, b, a, 0.0]
        }
        _ => return None,
    };
    Some(Bend { focal: value(node, "focal")?, terms })
}

fn colors(node: &Node) -> Option<Colors> {
    let of = |name: &str, none: f32| value(node, name).unwrap_or(none);
    let terms = match node.attribute("model")? {
        "linear" => [of("kr", 1.0), 0.0, 0.0, of("kb", 1.0), 0.0, 0.0],
        "poly3" => [of("vr", 1.0), of("cr", 0.0), of("br", 0.0), of("vb", 1.0), of("cb", 0.0), of("bb", 0.0)],
        _ => return None,
    };
    Some(Colors { focal: value(node, "focal")?, terms })
}

fn dark(node: &Node) -> Option<Dark> {
    if node.attribute("model") != Some("pa") {
        return None;
    }
    Some(Dark {
        focal: value(node, "focal")?,
        aperture: 2.0 * value(node, "aperture").filter(|v| *v > 0.0)?.log2(),
        distance: value(node, "distance").unwrap_or(1000.0),
        terms: ["k1", "k2", "k3"].map(|name| value(node, name).unwrap_or(0.0)),
    })
}

/// A lens to choose by hand.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// For [`Profile::named`].
    pub file: String,
    pub name: String,
}

/// Everything there is, by name.
pub fn choices() -> Vec<Choice> {
    let text = data();
    let lenses = each(&text, "lens").filter(|lens| lens.contains("<calibration>")).map(Header::read);
    let mut all: Vec<Choice> = lenses
        .filter(|lens| lens.is_straight() && !lens.models.is_empty())
        .map(|lens| Choice { file: format!("{PREFIX}{}", lens.models[0]), name: lens.title() })
        .collect();
    all.sort_by_cached_key(|choice| (choice.name.to_lowercase(), choice.file.clone()));
    all.dedup_by(|a, b| a.file == b.file);
    all
}

/// Those that have all typed words somewhere. "30" doesn't find "300mm".
pub fn search<'a>(all: &'a [Choice], typed: &str) -> impl Iterator<Item = &'a Choice> {
    let plain = |text: &str| text.to_lowercase().replace("f/", "f");
    let typed: Vec<String> = plain(typed).split_whitespace().map(str::to_owned).collect();
    all.iter().filter(move |choice| {
        let name = plain(&choice.name);
        typed.iter().all(|word| {
            name.match_indices(word.as_str()).any(|(at, _)| {
                let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
                let (before, after) = (name[..at].chars().next_back(), name[at + word.len()..].chars().next());
                !(digit(before) && digit(word.chars().next()) || digit(word.chars().next_back()) && digit(after))
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use rayon::prelude::*;

    use super::*;

    fn shot(make: &str, model: &str, lens: &str, focal: f32) -> Shot {
        let lens = if lens.is_empty() { Vec::new() } else { vec![lens.into()] };
        Shot { make: make.into(), model: model.into(), lens, focal, aperture: 8.0, ..Default::default() }
    }

    #[test]
    fn lenses_are_recognized_however_they_are_spelled() {
        for (make, model, lens, expected) in [
            ("NIKON CORPORATION", "NIKON Z 6", "NIKKOR Z 24-70mm f/4 S", Some("Nikkor Z 24-70mm f/4 S")),
            ("NIKON CORPORATION", "NIKON D3500", "18.0-55.0 mm f/3.5-5.6", None), // there are several
            ("FUJIFILM", "X-T4", "XF16-55mmF2.8 R LM WR", Some("XF16-55mmF2.8 R LM WR")),
            ("FUJIFILM", "X-T5", "XF16-55mmF2.8 R LM WR II", Some("XF16-55mmF2.8 R LM WR II")),
            ("SONY", "ILCE-7M3", "FE 16-35mm F2.8 GM", Some("FE 16-35mm f/2.8 GM")),
            ("SONY", "ILCE-7M3", "FE 16-35mm F2.8 GM XVII", None),
            ("SONY", "ILCE-7M3", "FE 17-35mm F2.8 GM", None),
            ("Canon", "Canon EOS 5D Mark III", "EF70-200mm f/2.8L IS II USM", Some("Canon EF 70-200mm f/2.8L IS II USM")),
            ("SONY", "ILCE-7M3", "", None),
        ] {
            let found = Profile::find(&shot(make, model, lens, 24.0));
            let found = found.as_ref().map(|found| &found.file[PREFIX.len()..]);
            if lens.ends_with("XVII") || lens.starts_with("18.0") {
                // Anything may come out as long as it has this zoom range.
                assert!(found.is_none_or(|name| name.contains("16-35mm") || name.contains("18-55mm")), "{lens}: {found:?}");
            } else {
                assert_eq!(found, expected, "{lens}");
            }
        }
    }

    #[test]
    fn a_lens_that_belongs_to_its_camera_needs_no_name() {
        let found = Profile::find(&shot("Canon", "Canon PowerShot G3", "", 8.0)).unwrap();
        assert!(found.name.contains("PowerShot G3"), "{}", found.name);
    }

    #[test]
    fn cameras_say_how_large_their_sensor_is() {
        for (make, model, expected) in [
            ("Canon", "Canon EOS R50", 1.6),
            ("FUJIFILM", "X-T4", 1.53),
            ("OLYMPUS CORPORATION", "E-M1MarkII", 2.0),
            ("SONY", "ILCE-7M4", 1.0),
        ] {
            let crop = crop(&shot(make, model, "", 50.0)).unwrap_or_else(|| panic!("no {model}"));
            assert!((crop - expected).abs() < 0.03, "{model}: {crop}");
        }
        assert_eq!(crop(&shot("Nobody", "Nothing", "", 50.0)), None);
    }

    const LENS: &str = r#"<lens><maker>Some</maker><model>Some 20mm f/2</model><mount>A</mount>
        <cropfactor>1.5</cropfactor><calibration><distortion model="poly3" focal="20" k1="-0.02"/>
        <tca model="linear" focal="20" kr="1.001" kb="0.999"/></calibration></lens>
        <lens><maker>Some</maker><model>Some 20mm f/2</model><mount>A</mount><cropfactor>1</cropfactor>
        <calibration><vignetting model="pa" focal="20" aperture="2" distance="1000" k1="-0.5" k2="0" k3="0"/>
        </calibration></lens>"#;

    #[test]
    fn formulas_use_the_units_of_the_sensor_they_were_measured_with() {
        let shot = |focal_35: f32| Shot { focal: 20.0, focal_35, aperture: 2.0, ..Default::default() };
        // On the same kind of sensor. Half the short side of 3:2 is 1/1.803 of half the diagonal.
        let curve = Profile::read(LENS, "Some 20mm f/2", Some(1.5)).unwrap().curve(&shot(30.0));
        let [red, green, blue] = curve.bend_at(1.0);
        let expected = 1.02 - 0.02 * 3.25;
        assert!((green - expected).abs() < 1e-4, "{green} {expected}");
        assert!((red / green - 1.001).abs() < 1e-5 && (blue / green - 0.999).abs() < 1e-5);
        // Its vignetting was measured on a larger one, so the corner is only at 2/3.
        let expected = 1.0 / (1.0 - 0.5 / 2.25);
        assert!((curve.gain_at(1.0) - expected).abs() < 1e-3, "{}", curve.gain_at(1.0));
        // Half the sensor sees half of it.
        let curve = Profile::read(LENS, "Some 20mm f/2", Some(3.0)).unwrap().curve(&shot(60.0));
        assert!((curve.bend_at(1.0)[1] - (1.02 - 0.02 * 3.25 / 4.0)).abs() < 1e-4);
    }

    #[test]
    fn every_lens_can_be_chosen_and_found_by_typing() {
        let all = choices();
        assert!(all.len() > 1000, "{}", all.len());
        let found: Vec<_> = search(&all, "sigma 30mm F1.4").map(|choice| &choice.name).collect();
        assert!(!found.is_empty() && found.iter().all(|name| name.contains("30mm")), "{found:?}");
        assert!(search(&all, "sigma 30").all(|choice| !choice.name.contains("300")));
        assert_eq!(search(&all, "no such lens").count(), 0);
        // They all work, also for a camera that says nothing.
        let text = data();
        all.par_iter().for_each(|choice| {
            let profile = Profile::read(&text, choice.file.strip_prefix(PREFIX).unwrap(), None);
            if let Some(profile) = profile {
                let curve = profile.curve(&Shot::default());
                assert!(curve.bend_at(1.0).iter().all(|v| (0.6..1.7).contains(v)), "{}", choice.name);
            }
        });
    }
}
