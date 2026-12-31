//! What was done to a photo, step by step: what undo needs, the list in the side panel, and what is kept of
//! it in the file next to the photo.
//!
//! A step holds only the settings that are different, so hundreds of them take little memory.

use serde::{Deserialize, Serialize};

use crate::{
    crop::Crop,
    edits::{Calibration, Curves, Defringe, Edits, Grading, Grain, Lens, Light, Mixer, PointColor, Sharpening, Style, Vignette},
    heal::Spots,
    mask::Masks,
    parts::{Part, listed},
};

/// What is kept in a file, for each direction. Painted masks can be large.
const MOST: usize = 100;
const MOST_BYTES: usize = 32 << 10;

macro_rules! difference {
    ($($name:ident: $kind:ty,)*) => {
        /// The settings of one state that are different in the next one.
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        struct Settings {
            $(#[serde(skip_serializing_if = "Option::is_none")] $name: Option<Box<$kind>>,)*
        }

        impl Settings {
            /// What makes `to` out of `from`.
            #[allow(clippy::clone_on_copy)]
            fn between(from: &Edits, to: &Edits) -> Self {
                // Without `..`, so that nobody can forget a new one.
                let Edits { $($name,)* } = to;
                Self { $($name: (*$name != from.$name).then(|| Box::new($name.clone())),)* }
            }

            #[allow(clippy::clone_on_copy)]
            fn put(&self, into: &mut Edits) {
                $(if let Some(value) = &self.$name {
                    into.$name = (**value).clone();
                })*
            }
        }
    };
}

difference! {
    exposure: f32,
    contrast: f32,
    highlights: f32,
    shadows: f32,
    whites: f32,
    blacks: f32,
    clip_highlights: bool,
    plain_regions: bool,
    light: Light,
    temperature: f32,
    tint: f32,
    vibrance: f32,
    saturation: f32,
    clarity: f32,
    texture: f32,
    dehaze: f32,
    sharpness: f32,
    sharpening: Sharpening,
    noise: f32,
    color_noise: f32,
    ai_denoise: f32,
    plain_sharpness: bool,
    plain_color: bool,
    fixed_basics: bool,
    style: Style,
    curves: Curves,
    mixer: Mixer,
    black_white: bool,
    gray_mixer: [f32; 8],
    grading: Grading,
    point_colors: Vec<PointColor>,
    calibration: Calibration,
    grain: Grain,
    vignette: Vignette,
    defringe: Defringe,
    lens: Lens,
    masks: Masks,
    spots: Spots,
    crop: Crop,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// Somewhere to go back or forward to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// What was done, for the user.
    pub what: String,
    settings: Settings,
    /// The same for photos that were changed together, and 0 if it was only this one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub group: u64,
    /// It wasn't read from a file, so it makes sense.
    #[serde(skip)]
    is_sound: bool,
}

impl Step {
    /// To go back from `after` to `before`. Without a `what` it's called after what is different.
    pub fn back(before: &Edits, after: &Edits, what: Option<String>, group: u64) -> Self {
        Self {
            what: what.unwrap_or_else(|| describe(before, after)),
            settings: Settings::between(after, before),
            group,
            is_sound: true,
        }
    }

    pub fn put(&self, into: &mut Edits) {
        self.settings.put(into);
        if !self.is_sound {
            *into = std::mem::take(into).sanitized();
        }
    }

    /// Goes this step, and makes the one for the way back.
    pub fn go(self, edits: &mut Edits) -> Self {
        let from = edits.clone();
        self.put(edits);
        Self { settings: Settings::between(edits, &from), is_sound: true, ..self }
    }
}

/// The steps of a photo. The next one is always the last of its list.
#[derive(Default, Serialize, Deserialize)]
pub struct History {
    #[serde(default)]
    pub undo: Vec<Step>,
    #[serde(default)]
    pub redo: Vec<Step>,
}

impl History {
    /// Whatever can't be read is left out: it isn't worth losing the edits.
    pub fn parse(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or_default()
    }

    /// There is something to undo or redo.
    pub fn can_go(&self) -> bool {
        !(self.undo.is_empty() && self.redo.is_empty())
    }

    /// The latest steps, and whether the next one in each direction is among them. Empty if there is
    /// nowhere to go.
    pub fn text(&self) -> (String, bool) {
        if !self.can_go() {
            return (String::new(), true);
        }
        let latest = |steps: &[Step]| {
            let mut bytes = 0;
            let fits = |step: &&Step| {
                bytes += serde_json::to_string(step).map_or(MOST_BYTES, |text| text.len());
                bytes < MOST_BYTES
            };
            let count = steps.iter().rev().take(MOST).take_while(fits).count();
            steps[steps.len() - count..].to_vec()
        };
        let kept = Self { undo: latest(&self.undo), redo: latest(&self.redo) };
        let has_next = |kept: &[Step], all: &[Step]| !kept.is_empty() || all.is_empty();
        let is_enough = has_next(&kept.undo, &self.undo) && has_next(&kept.redo, &self.redo);
        if !kept.can_go() {
            return (String::new(), is_enough);
        }
        (serde_json::to_string(&kept).unwrap_or_default(), is_enough)
    }
}

/// What the user sees of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    /// What was done, from the first step to the last. The state before them isn't in here.
    pub steps: Vec<String>,
    /// How many of them are done now. The others were taken back.
    pub done: usize,
}

/// Like "Exposure +0.50".
fn describe(before: &Edits, after: &Edits) -> String {
    let mut all: Vec<(Part, String)> = Vec::new();
    let mut number = |part, name: &str, field: fn(&Edits) -> f32, digits: usize| {
        let (old, new) = (field(before), field(after));
        if old != new {
            let sign = if new > 0.0 { "+" } else { "" };
            all.push((part, format!("{name} {sign}{:.digits$}", new + 0.0)));
        }
    };
    number(Part::Light, "Exposure", |e| e.exposure, 2);
    number(Part::Light, "Contrast", |e| e.contrast, 0);
    number(Part::Light, "Highlights", |e| e.highlights, 0);
    number(Part::Light, "Shadows", |e| e.shadows, 0);
    number(Part::Light, "Whites", |e| e.whites, 0);
    number(Part::Light, "Blacks", |e| e.blacks, 0);
    number(Part::White, "Temperature", |e| e.temperature, 0);
    number(Part::White, "Tint", |e| e.tint, 0);
    number(Part::Color, "Vibrance", |e| e.vibrance, 0);
    number(Part::Color, "Saturation", |e| e.saturation, 0);
    number(Part::Effects, "Texture", |e| e.texture, 0);
    number(Part::Effects, "Clarity", |e| e.clarity, 0);
    number(Part::Effects, "Dehaze", |e| e.dehaze, 0);
    number(Part::Sharpness, "Sharpness", |e| e.sharpness, 0);
    number(Part::Noise, "Noise", |e| e.noise, 0);
    number(Part::Noise, "Color noise", |e| e.color_noise, 0);
    number(Part::Noise, "AI denoise", |e| e.ai_denoise, 0);
    // The light replaces the two sliders.
    let has_light = before.light != after.light;
    if has_light {
        all.retain(|(part, _)| *part != Part::White);
    }
    let light = match after.light {
        light if !light.is_known() => "White balance as shot".into(),
        light if before.light.is_known() && before.light.kelvin == light.kelvin => format!("Tint {:+.0}", light.tint + 0.0),
        light if before.light.is_known() && before.light.tint == light.tint => format!("Temperature {:.0} K", light.kelvin),
        light => format!("White balance {:.0} K", light.kelvin),
    };
    let masks = match after.masks.len().cmp(&before.masks.len()) {
        std::cmp::Ordering::Greater => "New mask",
        std::cmp::Ordering::Less => "Mask removed",
        std::cmp::Ordering::Equal => "Mask",
    };
    let only_turned = Crop { turns: after.crop.turns, ..before.crop } == after.crop;
    let recovery = if after.clip_highlights { "Highlight recovery off" } else { "Highlight recovery" };
    let regions = if after.plain_regions { "Keep local contrast off" } else { "Keep local contrast" };
    let sharpened = if after.plain_sharpness { "Basic sharpening off" } else { "Basic sharpening" };
    let cleaned = if after.plain_color { "Basic color noise reduction off" } else { "Basic color noise reduction" };
    let adapted = if after.fixed_basics { "Adapt to the noise off" } else { "Adapt to the noise" };
    let gray = if after.black_white { "Black and white" } else { "Black and white off" };
    for (part, name, is_changed) in [
        (Part::Look, "Profile", before.style.profile != after.style.profile),
        (Part::Look, "Profile amount", before.style.amount != after.style.amount),
        (Part::Look, "Film exposure", before.style.film.exposure != after.style.film.exposure),
        (Part::Look, "Film grain", before.style.film.grain != after.style.film.grain),
        (Part::Look, "Film glow", before.style.film.glow != after.style.film.glow),
        (Part::Look, "Film softness", before.style.film.softness != after.style.film.softness),
        (Part::Look, "LUT", before.style.lut != after.style.lut),
        (Part::Look, "LUT amount", before.style.lut_amount != after.style.lut_amount),
        (Part::Light, recovery, before.clip_highlights != after.clip_highlights),
        (Part::Light, regions, before.plain_regions != after.plain_regions),
        (Part::Sharpness, sharpened, before.plain_sharpness != after.plain_sharpness),
        (Part::Noise, cleaned, before.plain_color != after.plain_color),
        (Part::Noise, adapted, before.fixed_basics != after.fixed_basics),
        (Part::White, &light, has_light),
        (Part::Color, gray, before.black_white != after.black_white),
        (Part::Color, "Color mixer", before.mixer != after.mixer || before.gray_mixer != after.gray_mixer),
        (Part::Color, "Point color", before.point_colors != after.point_colors),
        (Part::Color, "Color grading", before.grading != after.grading),
        (Part::Color, "Calibration", before.calibration != after.calibration),
        (Part::Curve, "Tone curve", before.curves != after.curves),
        (Part::Sharpness, "Sharpening", before.sharpening != after.sharpening),
        (Part::Effects, "Vignette", before.vignette != after.vignette),
        (Part::Effects, "Grain", before.grain != after.grain),
        (Part::Lens, "Lens correction", before.lens != after.lens),
        (Part::Lens, "Colored edges", before.defringe != after.defringe),
        (Part::Crop, if only_turned { "Turned" } else { "Crop" }, before.crop != after.crop),
        (Part::Healing, "Healing", before.spots != after.spots),
        (Part::Masks, masks, before.masks != after.masks),
    ] {
        if is_changed {
            all.push((part, name.into()));
        }
    }
    if let [(_, only)] = &*all {
        return only.clone();
    }
    let parts: Vec<Part> = Part::ALL.into_iter().filter(|part| all.iter().any(|(one, _)| one == part)).collect();
    match *parts {
        [part] => part.name().into(),
        [_, _] => {
            let text = listed(parts.into_iter());
            text[..1].to_uppercase() + &text[1..]
        }
        _ => format!("{} settings", all.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parts::tests::everything;

    #[test]
    fn a_step_leads_there_and_back() {
        let (before, after) = (everything(1), everything(2));
        for step in [
            Step::back(&before, &after, None, 7),
            // As it is read from a file.
            serde_json::from_str(&serde_json::to_string(&Step::back(&before, &after, None, 7)).unwrap()).unwrap(),
        ] {
            let mut edits = after.clone();
            let forward = step.go(&mut edits);
            assert_eq!(edits, before.clone().sanitized());
            forward.go(&mut edits);
            assert_eq!(edits, after);
        }
        let small = Step::back(&before, &Edits { exposure: 3.0, ..before.clone() }, None, 0);
        assert!(serde_json::to_string(&small).unwrap().len() < 70, "only what is different");
    }

    #[test]
    fn steps_have_names() {
        let usual = Edits::default();
        let name = |after: Edits| describe(&usual, &after);
        assert_eq!(name(Edits { exposure: 0.5, ..usual.clone() }), "Exposure +0.50");
        assert_eq!(name(Edits { contrast: -12.0, ..usual.clone() }), "Contrast -12");
        assert_eq!(describe(&Edits { contrast: 5.0, ..usual.clone() }, &usual), "Contrast 0");
        assert_eq!(name(Edits { contrast: 5.0, exposure: 1.0, ..usual.clone() }), "Light");
        assert_eq!(name(Edits { temperature: 5.0, exposure: 1.0, ..usual.clone() }), "Light and white balance");
        assert_eq!(name(Edits { crop: usual.crop.turned(true), ..usual.clone() }), "Turned");
        assert_eq!(name(Edits { masks: everything(1).masks, ..usual.clone() }), "New mask");
        assert!(name(everything(1)).ends_with(" settings"));
    }

    #[test]
    fn a_file_keeps_only_the_latest_steps() {
        let step = |i: usize| {
            let after = Edits { exposure: i as f32, ..Default::default() };
            Step::back(&Edits { exposure: i as f32 - 1.0, ..Default::default() }, &after, None, 0)
        };
        let history = History { undo: (1..=500).map(step).collect(), redo: vec![step(900)] };
        let (text, _) = history.text();
        assert!(text.len() < 2 * MOST_BYTES);
        let read = History::parse(&text);
        assert_eq!((read.undo.len(), read.redo.len()), (MOST, 1));
        assert_eq!(read.undo.last().unwrap().what, "Exposure +500.00");
        let (text_of_redo, _) = History { undo: vec![], ..read }.text();
        assert_eq!(History::parse(&text_of_redo).redo.len(), 1);
        assert_eq!(History::default().text(), (String::new(), true));
        assert!(History::parse(&text[..text.len() / 2]).undo.is_empty() && History::parse("").undo.is_empty());
        // One that is too large for a file.
        let large = Step { what: "x".repeat(MOST_BYTES), ..step(1) };
        let (text, has_next) = History { undo: vec![step(1), large.clone(), step(2)], redo: vec![] }.text();
        assert_eq!((History::parse(&text).undo.len(), has_next), (1, true));
        assert_eq!(History { undo: vec![step(1), large], redo: vec![] }.text(), (String::new(), false));
    }
}
