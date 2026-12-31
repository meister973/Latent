//! Lightroom's settings, as they are in profiles and presets, translated to [`Edits`].

use crate::{
    edits::{COLORS, Edits, Light, Name, Points, Style, Tone},
    shelf,
    table::Curve,
    xml::{Node, unescape},
};

/// Changes `edits` as far as `node` says anything. It is the node that has settings as attributes.
pub fn apply(node: &Node, edits: &mut Edits) {
    let number = |name: &str| -> Option<f32> {
        let value = node.attribute(&format!("crs:{name}"))?;
        value.parse().ok().filter(|v: &f32| v.is_finite())
    };
    let set = |to: &mut f32, name: &str| {
        if let Some(value) = number(name) {
            *to = value;
        }
    };

    set(&mut edits.exposure, "Exposure2012");
    set(&mut edits.contrast, "Contrast2012");
    // Lightroom's sliders depend on the photo, so this only comes close. These factors gave the
    // smallest difference to 14 photos that were exported from Lightroom.
    for (to, name, factor) in [
        (&mut edits.highlights, "Highlights2012", 0.6),
        (&mut edits.shadows, "Shadows2012", 0.5),
        (&mut edits.whites, "Whites2012", 1.4),
        (&mut edits.blacks, "Blacks2012", 1.0),
    ] {
        if let Some(value) = number(name) {
            *to = (value * factor).round().clamp(-100.0, 100.0);
        }
    }
    if number("Highlights2012").or(number("Shadows2012")).is_some() {
        edits.plain_regions = false; // its sliders look at the surroundings, too
    }
    // Its usual values are 25 to 40 of 150, and 25 of 100 for color noise.
    for (to, name, factor) in [
        (&mut edits.sharpness, "Sharpness", 1.0 / 1.5),
        (&mut edits.noise, "LuminanceSmoothing", 1.0),
        (&mut edits.color_noise, "ColorNoiseReduction", 2.0),
    ] {
        if let Some(value) = number(name) {
            *to = (value * factor).round().clamp(0.0, 100.0);
        }
    }
    // Its numbers say all there is, and nothing comes on top.
    edits.plain_sharpness |= number("Sharpness").is_some();
    edits.plain_color |= number("ColorNoiseReduction").is_some();
    set(&mut edits.sharpening.radius, "SharpenRadius");
    set(&mut edits.sharpening.masking, "SharpenEdgeMasking");
    set(&mut edits.vibrance, "Vibrance");
    set(&mut edits.saturation, "Saturation");
    set(&mut edits.clarity, "Clarity2012");
    set(&mut edits.texture, "Texture");
    set(&mut edits.dehaze, "Dehaze");
    if let Some(kind) = node.attribute("crs:WhiteBalance") {
        // All others have numbers.
        let kelvin = number("Temperature").filter(|_| kind != "As Shot");
        edits.light = kelvin.map_or(Light::default(), |kelvin| Light {
            kelvin,
            tint: number("Tint").unwrap_or(0.0),
        });
    }
    set(&mut edits.temperature, "IncrementalTemperature");
    set(&mut edits.tint, "IncrementalTint");

    for (i, (color, _)) in COLORS.iter().enumerate() {
        set(&mut edits.mixer.hue[i], &format!("HueAdjustment{color}"));
        set(&mut edits.mixer.saturation[i], &format!("SaturationAdjustment{color}"));
        set(&mut edits.mixer.luminance[i], &format!("LuminanceAdjustment{color}"));
        set(&mut edits.gray_mixer[i], &format!("GrayMixer{color}"));
    }
    if let Some(gray) = node.attribute("crs:ConvertToGrayscale") {
        edits.black_white = gray.eq_ignore_ascii_case("true");
    }

    // Split toning became color grading, but its names stayed.
    let grading = &mut edits.grading;
    let tone = |tone: &mut Tone, hue: &str, saturation: &str, luminance: &str| {
        set(&mut tone.hue, hue);
        set(&mut tone.saturation, saturation);
        set(&mut tone.luminance, luminance);
    };
    let (hue, saturation) = ("SplitToningShadowHue", "SplitToningShadowSaturation");
    tone(&mut grading.shadows, hue, saturation, "ColorGradeShadowLum");
    let (hue, saturation) = ("SplitToningHighlightHue", "SplitToningHighlightSaturation");
    tone(&mut grading.highlights, hue, saturation, "ColorGradeHighlightLum");
    let (hue, saturation) = ("ColorGradeMidtoneHue", "ColorGradeMidtoneSat");
    tone(&mut grading.midtones, hue, saturation, "ColorGradeMidtoneLum");
    let (hue, saturation) = ("ColorGradeGlobalHue", "ColorGradeGlobalSat");
    tone(&mut grading.all, hue, saturation, "ColorGradeGlobalLum");
    set(&mut grading.balance, "SplitToningBalance");
    set(&mut grading.blending, "ColorGradeBlending");

    for (i, color) in ["Red", "Green", "Blue"].into_iter().enumerate() {
        set(&mut edits.calibration.hue[i], &format!("{color}Hue"));
        set(&mut edits.calibration.saturation[i], &format!("{color}Saturation"));
    }

    set(&mut edits.grain.amount, "GrainAmount");
    set(&mut edits.grain.size, "GrainSize");
    set(&mut edits.grain.roughness, "GrainFrequency");
    set(&mut edits.vignette.amount, "PostCropVignetteAmount");
    set(&mut edits.vignette.midpoint, "PostCropVignetteMidpoint");
    set(&mut edits.vignette.roundness, "PostCropVignetteRoundness");
    set(&mut edits.vignette.feather, "PostCropVignetteFeather");

    let points = |name: &str| {
        let list = node.child(&format!("crs:{name}"))?.child("rdf:Seq")?;
        Some(Points::new(list.children.iter().filter_map(curve_point)))
    };
    let curves = &mut edits.curves;
    let all = points("ToneCurvePV2012");
    if all.is_some() || number("ParametricShadows").is_some() {
        let regions = ["Shadows", "Darks", "Lights", "Highlights"]
            .map(|name| number(&format!("Parametric{name}")).unwrap_or(0.0) / 100.0);
        let splits = [("Shadow", 25.0), ("Midtone", 50.0), ("Highlight", 75.0)]
            .map(|(name, or)| number(&format!("Parametric{name}Split")).unwrap_or(or) / 100.0);
        curves.all = parametric(all.unwrap_or_default(), regions, splits);
    }
    for (curve, name) in [
        (&mut curves.red, "ToneCurvePV2012Red"),
        (&mut curves.green, "ToneCurvePV2012Green"),
        (&mut curves.blue, "ToneCurvePV2012Blue"),
    ] {
        *curve = points(name).unwrap_or(*curve);
    }
}

/// A point of a curve like `0, 255`.
pub fn curve_point(node: &Node) -> Option<[f32; 2]> {
    let text = node.text();
    let (x, y) = text.split_once(',')?;
    let part = |v: &str| Some(v.trim().parse::<f32>().ok()? / 255.0);
    Some([part(x)?, part(y)?])
}

/// Lightroom's second kind of curve: four sliders that move parts of it up and down.
fn parametric(points: Points, regions: [f32; 4], splits: [f32; 3]) -> Points {
    /// How far a full slider moves the middle of its region.
    const REACH: f32 = 0.12;
    if regions == [0.0; 4] {
        return points;
    }
    let curve = Curve::through(points.get());
    let edges = [0.0, splits[0], splits[1], splits[2], 1.0];
    Points::new((0..=12).map(|i| {
        let x = i as f32 / 12.0;
        let moved: f32 = (0..4)
            .map(|i| {
                let middle = (edges[i] + edges[i + 1]) / 2.0;
                let reach = if x < middle {
                    middle.min(0.3)
                } else {
                    (1.0 - middle).min(0.3)
                };
                let near = (1.0 - ((x - middle) / reach.max(0.01)).powi(2)).max(0.0);
                regions[i] * REACH * near * near
            })
            .sum();
        let x_moved = (x + moved).clamp(0.0, 1.0);
        [x, curve.as_ref().map_or(x_moved, |curve| curve.at(x_moved))]
    }))
}

/// Whether a preset is about anything that Latent has. Some are only about lens corrections.
pub fn does_something(top: &Node) -> bool {
    let profile = top.child("crs:Look").is_some() || top.attribute("crs:CameraProfile").is_some();
    // One that only resets something shows up with settings that aren't the default.
    let mut starts = [Edits::default(), Edits::default()];
    starts[1] = Edits { exposure: 0.5, contrast: 5.0, sharpness: 5.0, noise: 5.0, ..Edits::default() };
    starts[1].curves.all = Points::new([[0.0, 0.1], [1.0, 1.0]]);
    (starts[1].grain.amount, starts[1].vignette.amount) = (5.0, 5.0);
    profile
        || starts.iter().any(|start| {
            let mut after = start.clone();
            apply(top, &mut after);
            after != *start
        })
}

/// Sets the profile. Returns whether it is on this computer.
pub fn apply_style(top: &Node, edits: &mut Edits) -> bool {
    let before = edits.style.profile;
    let look = top.child("crs:Look").and_then(|look| look.child("rdf:Description"));
    if let Some(look) = look {
        let text = |name: &str| unescape(look.attribute(name).unwrap_or_default()).into_owned();
        let amount = look.attribute("crs:Amount").and_then(|v| v.parse::<f32>().ok());
        let found = shelf::find_look(&text("crs:UUID"), &text("crs:Name"));
        if let Some(path) = found {
            edits.style = Style {
                profile: Name::new(&path.to_string_lossy()),
                amount: amount.unwrap_or(1.0) * 100.0,
                ..edits.style
            };
        }
        // Lightroom writes an empty one if there is none.
        return edits.style.profile != before || text("crs:Name").is_empty();
    } else if let Some(profile) = top.attribute("crs:CameraProfile") {
        let profile = unescape(profile);
        if !matches!(&*profile, "" | "Default Profile" | "Embedded") {
            edits.style.profile = Name::new(&profile);
        }
    }
    true
}

/// Applies a preset. It changes only what it is about, like in Lightroom.
pub fn apply_preset(text: &str, edits: &mut Edits) -> Option<()> {
    let root = Node::parse(text);
    let top = crate::profile::description(&root)?;
    apply(top, edits);
    apply_style(top, edits);
    *edits = std::mem::take(edits).sanitized();
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESET: &str = r#"<x:xmpmeta><rdf:RDF><rdf:Description crs:PresetType="Normal"
        crs:Contrast2012="+20" crs:HueAdjustmentAqua="-15" crs:ConvertToGrayscale="False"
        crs:SplitToningShadowHue="220" crs:SplitToningShadowSaturation="30" crs:GrainAmount="35">
        <crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 51</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq>
        </crs:ToneCurvePV2012></rdf:Description></rdf:RDF></x:xmpmeta>"#;

    #[test]
    fn presets_that_do_nothing_here_are_noticed() {
        let does = |settings: &str| {
            let text = format!("<rdf:Description {settings}></rdf:Description>");
            does_something(Node::parse(&text).child("rdf:Description").unwrap())
        };
        assert!(does("crs:Contrast2012=\"0\"") && does("crs:CameraProfile=\"Adobe Standard\""));
        assert!(does("crs:Sharpness=\"60\"") && !does("crs:LensProfileEnable=\"1\""));
    }

    #[test]
    fn presets_change_only_what_they_are_about() {
        let mut edits = Edits { exposure: 1.0, contrast: 5.0, ..Default::default() };
        apply_preset(PRESET, &mut edits).unwrap();
        assert_eq!((edits.exposure, edits.contrast), (1.0, 20.0));
        assert_eq!(edits.mixer.hue[4], -15.0);
        assert_eq!((edits.grading.shadows.hue, edits.grading.shadows.saturation), (220.0, 30.0));
        assert_eq!((edits.grain.amount, edits.grain.size), (35.0, 25.0));
        assert_eq!(edits.curves.all.get(), [[0.0, 0.2], [1.0, 1.0]]);
        assert!(!edits.black_white);
        assert!(apply_preset("no", &mut edits).is_none());
    }

    #[test]
    fn numbers_for_sharpening_take_the_place_of_what_raws_start_with() {
        let with = |settings: &str| {
            let mut edits = Edits::default();
            let text = format!("<rdf:Description {settings}></rdf:Description>");
            apply(Node::parse(&text).child("rdf:Description").unwrap(), &mut edits);
            edits
        };
        let usual = with("crs:Sharpness=\"40\" crs:ColorNoiseReduction=\"25\"");
        assert_eq!((usual.sharpness, usual.color_noise), (27.0, 50.0));
        assert!(usual.plain_sharpness && usual.plain_color);
        let one = with("crs:Sharpness=\"0\"");
        assert_eq!(one, Edits { plain_sharpness: true, ..Default::default() });
        assert_eq!(with("crs:Contrast2012=\"0\""), Edits::default());
    }

    #[test]
    fn region_sliders_become_a_curve() {
        let splits = [0.25, 0.5, 0.75];
        let points = parametric(Points::default(), [0.0, 1.0, 0.0, 0.0], splits);
        let curve = Curve::through(points.get()).unwrap();
        assert!(curve.at(0.375) > 0.45 && (curve.at(0.9) - 0.9).abs() < 0.01);
        assert_eq!(parametric(Points::default(), [0.0; 4], splits), Points::default());
    }
}
