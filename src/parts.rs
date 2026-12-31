//! The kinds of settings that can be pasted apart from each other, and the dialog to choose them.

use eframe::egui::{
    self, Align, Align2, Color32, Frame, Layout, Modal, Sense, Ui, pos2, vec2,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::{
    controls::{cross, hint, primary},
    edits::Edits,
    system,
    theme::{self, MUTED},
};

/// In the order of the side panel, with the tools at the end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Look,
    Light,
    White,
    Color,
    Curve,
    Sharpness,
    Noise,
    Effects,
    Lens,
    Crop,
    Healing,
    Masks,
}

impl Part {
    pub const ALL: [Self; 12] = [
        Self::Look,
        Self::Light,
        Self::White,
        Self::Color,
        Self::Curve,
        Self::Sharpness,
        Self::Noise,
        Self::Effects,
        Self::Lens,
        Self::Crop,
        Self::Healing,
        Self::Masks,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Look => "Profile and LUT",
            Self::Light => "Light",
            Self::White => "White balance",
            Self::Color => "Color",
            Self::Curve => "Tone curve",
            Self::Sharpness => "Sharpness",
            Self::Noise => "Noise reduction",
            Self::Effects => "Effects",
            Self::Lens => "Lens and colored edges",
            Self::Crop => "Crop and perspective",
            Self::Healing => "Healing",
            Self::Masks => "Masks",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Self::Look => "The profile, the LUT and how strong they are",
            Self::Light => "Exposure, contrast, highlights, shadows, whites and blacks",
            Self::White => "Temperature and tint",
            Self::Color => {
                "Vibrance, saturation, black and white, color mixer, point color, color grading and calibration"
            }
            Self::Curve => "All four curves",
            Self::Sharpness => "Sharpness, radius and masking",
            Self::Noise => "Noise, color noise and AI denoise",
            Self::Effects => "Texture, clarity, dehaze, vignette and grain",
            Self::Lens => "Lens correction, and purple and green edges",
            Self::Crop => "Also the angle and quarter turns. Best for photos held the same way",
            Self::Healing => "At the same places, like for dust on the sensor. Best for photos held the same way",
            Self::Masks => "At the same places, whatever is there in the other photos",
        }
    }

    /// The name it is saved under. Don't change these.
    fn key(self) -> &'static str {
        match self {
            Self::Look => "look",
            Self::Light => "light",
            Self::White => "white_balance",
            Self::Color => "color",
            Self::Curve => "tone_curve",
            Self::Sharpness => "sharpness",
            Self::Noise => "noise",
            Self::Effects => "effects",
            Self::Lens => "lens",
            Self::Crop => "crop",
            Self::Healing => "healing",
            Self::Masks => "masks",
        }
    }

    /// These belong to places in one photo.
    fn is_local(self) -> bool {
        matches!(self, Self::Crop | Self::Healing | Self::Masks)
    }

    /// Whether this part of `edits` is different from how photos are at first.
    fn is_changed(self, edits: &Edits) -> bool {
        let usual = Edits::default();
        let mut only = usual.clone();
        Parts::only(&[self]).put(edits, &mut only);
        only != usual
    }
}

/// Some of all [`Part`]s. The default is everything that doesn't belong to places in one photo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parts([bool; Part::ALL.len()]);

impl Default for Parts {
    fn default() -> Self {
        Self(Part::ALL.map(|part| !part.is_local()))
    }
}

impl Parts {
    pub const ALL: Self = Self([true; Part::ALL.len()]);
    pub const NONE: Self = Self([false; Part::ALL.len()]);

    pub fn only(parts: &[Part]) -> Self {
        Self(Part::ALL.map(|part| parts.contains(&part)))
    }

    /// What was changed in `edits` and doesn't belong to places in one photo.
    pub fn changed(edits: &Edits) -> Self {
        Self(Part::ALL.map(|part| !part.is_local() && part.is_changed(edits)))
    }

    pub fn has(self, part: Part) -> bool {
        self.0[part as usize]
    }

    /// Takes these parts of `from` over. Everything else in `into` stays exactly as it was.
    pub fn put(self, from: &Edits, into: &mut Edits) {
        // Without `..`, so that nobody can forget to give a new setting its part.
        let Edits {
            exposure,
            contrast,
            highlights,
            shadows,
            whites,
            blacks,
            clip_highlights,
            plain_regions,
            light,
            temperature,
            tint,
            vibrance,
            saturation,
            clarity,
            texture,
            dehaze,
            sharpness,
            sharpening,
            noise,
            color_noise,
            ai_denoise,
            plain_sharpness,
            plain_color,
            fixed_basics,
            style,
            curves,
            mixer,
            black_white,
            gray_mixer,
            grading,
            point_colors,
            calibration,
            grain,
            vignette,
            defringe,
            lens,
            masks,
            spots,
            crop,
        } = from.clone();
        if self.has(Part::Look) {
            into.style = style;
        }
        if self.has(Part::Light) {
            (into.exposure, into.contrast) = (exposure, contrast);
            (into.highlights, into.shadows) = (highlights, shadows);
            (into.whites, into.blacks) = (whites, blacks);
            (into.clip_highlights, into.plain_regions) = (clip_highlights, plain_regions);
        }
        if self.has(Part::White) {
            // `light` is what the photo was lit with, and the other two are on top of it.
            (into.light, into.temperature, into.tint) = (light, temperature, tint);
        }
        if self.has(Part::Color) {
            (into.vibrance, into.saturation) = (vibrance, saturation);
            (into.black_white, into.gray_mixer) = (black_white, gray_mixer);
            (into.mixer, into.point_colors) = (mixer, point_colors);
            (into.grading, into.calibration) = (grading, calibration);
        }
        if self.has(Part::Curve) {
            into.curves = curves;
        }
        if self.has(Part::Sharpness) {
            (into.sharpness, into.sharpening) = (sharpness, sharpening);
            into.plain_sharpness = plain_sharpness;
        }
        if self.has(Part::Noise) {
            (into.noise, into.color_noise, into.ai_denoise) = (noise, color_noise, ai_denoise);
            (into.plain_color, into.fixed_basics) = (plain_color, fixed_basics);
        }
        if self.has(Part::Effects) {
            (into.clarity, into.texture, into.dehaze) = (clarity, texture, dehaze);
            (into.vignette, into.grain) = (vignette, grain);
        }
        if self.has(Part::Lens) {
            (into.lens, into.defringe) = (lens, defringe);
        }
        if self.has(Part::Crop) {
            into.crop = crop;
        }
        if self.has(Part::Healing) {
            into.spots = spots;
        }
        if self.has(Part::Masks) {
            into.masks = masks;
            // At the same place in another photo is something else.
            if into.masks.iter().any(|mask| mask.found.is_some()) {
                into.masks.edit().iter_mut().for_each(|mask| mask.found = None);
            }
        }
    }

    /// What to say after pasting these. `None` if there is nothing to notice: the usual parts, and
    /// only to the photo that is open.
    pub fn notice(self, photos: usize) -> Option<String> {
        let to = if photos == 1 { String::new() } else { format!(" to {photos} photos") };
        let usual = Self::default();
        if self == usual {
            return (photos != 1).then(|| format!("Pasted{to}"));
        }
        let names = |wanted: &dyn Fn(Part) -> bool| listed(Part::ALL.into_iter().filter(|part| wanted(*part)));
        // Whatever takes fewer words.
        let count = self.0.iter().filter(|on| **on).count();
        if count <= Part::ALL.iter().filter(|part| self.has(**part) != usual.has(**part)).count() {
            return Some(format!("Pasted {}{to}", names(&|part| self.has(part))));
        }
        let without = names(&|part| usual.has(part) && !self.has(part));
        let with = names(&|part| self.has(part) && !usual.has(part));
        Some(match (&*without, &*with) {
            (_, "") => format!("Pasted settings{to}, but not {without}"),
            ("", _) => format!("Pasted settings{to}, also {with}"),
            _ => format!("Pasted settings{to}, but not {without}, and also {with}"),
        })
    }
}

/// What was done to the settings of one photo, to do the same to others. It takes over single settings and
/// not whole parts, so that others keep what is different about them. Places in one photo aren't part of it.
pub struct Difference {
    before: Value,
    after: Value,
}

impl Difference {
    /// `None` if there is nothing in it for other photos.
    pub fn between(before: &Edits, after: &Edits) -> Option<Self> {
        let general = |edits: &Edits| {
            let mut only = Edits::default();
            Parts::default().put(edits, &mut only);
            serde_json::to_value(only).ok()
        };
        let (before, after) = (general(before)?, general(after)?);
        (before != after).then_some(Self { before, after })
    }

    pub fn apply(&self, edits: &mut Edits) {
        let mut general = Edits::default();
        Parts::default().put(edits, &mut general);
        let Ok(mut value) = serde_json::to_value(general) else { return };
        merge(&self.before, &self.after, &mut value);
        if self.before["light"] != self.after["light"] {
            // They are on top of the light.
            for name in ["temperature", "tint"] {
                value[name] = self.after[name].clone();
            }
        }
        if let Ok(new) = serde_json::from_value::<Edits>(value) {
            Parts::default().put(&new.sanitized(), edits);
        }
    }
}

/// Changes in `into` what is different between the other two.
fn merge(before: &Value, after: &Value, into: &mut Value) {
    match (before, after, into) {
        (Value::Object(before), Value::Object(after), Value::Object(into)) => {
            for (name, after) in after {
                let before = before.get(name);
                match (before, into.get_mut(name)) {
                    // Half of a white balance makes no sense.
                    (Some(before), Some(into)) if name != "light" => merge(before, after, into),
                    _ if before != Some(after) => _ = into.insert(name.clone(), after.clone()),
                    _ => {}
                }
            }
            for name in before.keys().filter(|name| !after.contains_key(*name)) {
                into.remove(name);
            }
        }
        // One slider for each color.
        (Value::Array(before), Value::Array(after), Value::Array(into))
            if after.iter().all(Value::is_number) && before.len() == after.len() && into.len() == after.len() =>
        {
            for ((before, after), into) in before.iter().zip(after).zip(into) {
                merge(before, after, into);
            }
        }
        (before, after, into) if before != after => *into = after.clone(),
        _ => {}
    }
}

/// Like "color, light and effects".
pub fn listed(parts: impl Iterator<Item = Part>) -> String {
    let names: Vec<String> = parts.map(|part| part.name().to_lowercase().replace("lut", "LUT")).collect();
    // Some names have an "and" of their own.
    let last = if names.iter().any(|name| name.contains(" and ")) { ", " } else { " and " };
    match names.split_last() {
        Some((end, rest @ [_, ..])) => format!("{}{last}{end}", rest.join(", ")),
        Some((only, _)) => only.clone(),
        None => String::new(),
    }
}

/// Saved as `{"light": true, …}`: versions that know other parts take what they know, and the usual
/// for the rest.
impl Serialize for Parts {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_map(Part::ALL.map(|part| (part.key(), self.has(part))))
    }
}

impl<'de> Deserialize<'de> for Parts {
    /// What makes no sense is as good as missing, so that the other preferences aren't lost with it.
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let saved = serde_json::Value::deserialize(from)?;
        let usual = Self::default();
        let is_on = |part: Part| saved.get(part.key()).and_then(|on| on.as_bool());
        Ok(Self(Part::ALL.map(|part| is_on(part).unwrap_or(usual.has(part)))))
    }
}

/// What the user did in the dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Cancel,
    Paste,
}

/// Lets the user choose which `parts` of `copied` to paste to so many photos.
pub fn show(ctx: &egui::Context, parts: &mut Parts, copied: &Edits, targets: usize) -> Option<Answer> {
    let mut answer = None;
    let modal = Modal::new(egui::Id::unique("paste")).backdrop_color(Color32::from_black_alpha(140));
    let shown = modal.frame(Frame::window(&ctx.global_style())).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.horizontal(|ui| {
            ui.heading(match targets {
                1 => "Paste to this photo".to_owned(),
                n => format!("Paste to {n} photos"),
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if cross(ui, "Close (Esc)").clicked() {
                    answer = Some(Answer::Cancel);
                }
            });
        });
        ui.add_space(4.0);
        hint(ui, &system::keys("Everything else stays as it is. Ctrl+V pastes the same kinds again."));
        ui.add_space(8.0);
        let room = (ctx.content_rect().height() - 210.0).max(100.0);
        let list = egui::ScrollArea::vertical().id_salt("parts").max_height(room);
        list.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for part in Part::ALL {
                if part == Part::Crop {
                    let (gap, _) = ui.allocate_exact_size(vec2(ui.available_width(), 11.0), Sense::hover());
                    ui.painter().hline(gap.x_range(), gap.center().y, (1.0, theme::EDGE));
                }
                choice(ui, part, parts, copied, "Not changed in the copied photo, so pasting resets it");
            }
        });
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            for (name, all) in [("All", Parts::ALL), ("None", Parts::NONE)] {
                if ui.add(egui::Button::new(name).min_size(vec2(52.0, 30.0))).clicked() {
                    *parts = all;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let paste = primary("Paste").min_size(vec2(96.0, 30.0));
                let paste = ui.add_enabled(*parts != Parts::NONE, paste);
                if paste.on_hover_text("Enter").on_disabled_hover_text("Nothing is chosen").clicked() {
                    answer = Some(Answer::Paste);
                }
                if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 30.0))).clicked() {
                    answer = Some(Answer::Cancel);
                }
            });
        });
    });
    // With the Tab key on something, Enter is for that.
    let enter = ctx.memory(|memory| memory.focused().is_none()) && ctx.input(|i| i.key_pressed(egui::Key::Enter));
    if enter && *parts != Parts::NONE {
        answer = answer.or(Some(Answer::Paste));
    }
    if shown.should_close() {
        answer = Some(Answer::Cancel);
    }
    answer
}

/// `unchanged`: what it means to take over a part that wasn't changed in `edits`.
pub fn choice(ui: &mut Ui, part: Part, parts: &mut Parts, edits: &Edits, unchanged: &str) {
    let changed = part.is_changed(edits);
    let row = ui.horizontal(|ui| {
        ui.set_min_height(25.0);
        let about = match changed {
            true => part.about().to_owned(),
            false => format!("{}. {unchanged}", part.about()),
        };
        ui.checkbox(&mut parts.0[part as usize], part.name()).on_hover_text(about);
        ui.set_min_width(ui.available_width());
    });
    if !changed {
        let area = row.response.rect;
        let right = pos2(area.right() - 10.0, area.center().y);
        ui.painter().text(right, Align2::RIGHT_CENTER, "not changed", theme::font(12.0), MUTED);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::{
        crop::Crop,
        edits::{Calibration, Curves, Defringe, Emulsion, Grading, Grain, Lens, Light, Mixer, Name, PointColor, Points, Sharpening, Style, Tone, Vignette},
        heal::{Spot, Spots},
        mask::{Mask, Masks, Part as Piece, Shape},
    };

    #[test]
    fn others_get_only_the_settings_that_were_changed() {
        let before = everything(1);
        let mut after = before.clone();
        after.exposure = 2.0;
        after.mixer.hue[3] = 40.0;
        after.light = Light { kelvin: 4000.0, tint: before.light.tint };
        after.curves.red = Points::default();
        after.crop = Crop::default();
        after.masks = Masks::default();
        let difference = Difference::between(&before, &after).unwrap();
        let (mut other, mut expected) = (everything(2), everything(2));
        difference.apply(&mut other);
        expected.exposure = 2.0;
        expected.mixer.hue[3] = 40.0;
        (expected.light, expected.temperature, expected.tint) = (after.light, after.temperature, after.tint);
        expected.curves.red = Points::default();
        assert_eq!(other, expected);
        let only_here = Edits { crop: after.crop, masks: after.masks, ..before.clone() };
        assert!(Difference::between(&before, &only_here).is_none());
    }

    /// Every setting is changed, and differently for each `seed` from 0 to 99.
    pub fn everything(seed: usize) -> Edits {
        let v = 1.0 + seed as f32 / 4.0;
        let place = [0.1 + v / 100.0, 0.5];
        Edits {
            exposure: v / 10.0,
            contrast: v + 1.0,
            highlights: v + 2.0,
            shadows: v + 3.0,
            whites: v + 4.0,
            blacks: v + 5.0,
            clip_highlights: true,
            plain_regions: true,
            light: Light { kelvin: 3000.0 + v, tint: v },
            temperature: v + 6.0,
            tint: v + 7.0,
            vibrance: v + 8.0,
            saturation: v + 9.0,
            clarity: v + 10.0,
            texture: v + 11.0,
            dehaze: v + 12.0,
            sharpness: v + 13.0,
            sharpening: Sharpening { radius: 1.0 + v / 20.0, masking: v },
            noise: v + 14.0,
            color_noise: v + 15.0,
            ai_denoise: v + 16.0,
            plain_sharpness: true,
            plain_color: true,
            fixed_basics: true,
            style: Style {
                profile: Name::new(&format!("{seed}.xmp")),
                amount: v,
                lut: Name::new(&format!("{seed}.cube")),
                lut_amount: v + 1.0,
                film: Emulsion { exposure: v / 10.0, grain: v, glow: v + 1.0, softness: v + 2.0 },
            },
            curves: Curves { red: Points::new([[0.0, v / 100.0], [1.0, 1.0]]), ..Default::default() },
            mixer: Mixer { hue: [v; 8], ..Default::default() },
            black_white: true,
            gray_mixer: [v; 8],
            grading: Grading { all: Tone { hue: v, saturation: v, luminance: v }, ..Default::default() },
            point_colors: vec![PointColor { hue: v, ..Default::default() }],
            calibration: Calibration { hue: [v; 3], ..Default::default() },
            grain: Grain { amount: v, ..Default::default() },
            vignette: Vignette { amount: v, ..Default::default() },
            defringe: Defringe { purple: v, green: v },
            lens: Lens { distortion: 50.0 + v, ..Default::default() },
            masks: Masks::new(vec![Mask {
                parts: vec![Piece {
                    how: Default::default(),
                    inverted: false,
                    shape: Shape::Linear { full: place, none: [0.5, 0.5] },
                }],
                ..Default::default()
            }]),
            spots: Spots::new(vec![Spot {
                dabs: std::sync::Arc::new(vec![place]),
                radius: 0.01,
                ..Default::default()
            }]),
            crop: Crop { angle: v / 10.0, rect: [0.2, 0.2, 0.7, 0.8], ..Default::default() },
        }
    }

    /// By their names in the file.
    fn different(a: &Edits, b: &Edits) -> Vec<String> {
        let [a, b] = [a, b].map(|edits| serde_json::to_value(edits).unwrap());
        let (a, b) = (a.as_object().unwrap(), b.as_object().unwrap());
        a.iter().filter(|(name, value)| b[*name] != **value).map(|(name, _)| name.clone()).collect()
    }

    #[test]
    fn every_setting_belongs_to_exactly_one_part() {
        let (from, before) = (everything(1), everything(2));
        // Or this test would miss some.
        let all = serde_json::to_value(&from).unwrap().as_object().unwrap().len();
        assert_eq!(different(&from, &before).len() + 6, all, "six can only be on or off");
        assert_eq!(different(&from, &Edits::default()).len(), all);
        let mut whole = Edits::default();
        let mut moved = Vec::new();
        for part in Part::ALL {
            let mut one = Edits::default();
            Parts::only(&[part]).put(&from, &mut one);
            let changed = different(&one, &Edits::default());
            assert!(!changed.is_empty() && part.is_changed(&from) && !part.is_changed(&Edits::default()));
            moved.extend(changed);
            Parts::only(&[part]).put(&from, &mut whole);
        }
        assert_eq!(moved.len(), all, "{moved:?}");
        assert_eq!(whole, from);
        let mut same = before.clone();
        Parts::NONE.put(&from, &mut same);
        assert_eq!(same, before);
    }

    #[test]
    fn parts_hold_what_belongs_together() {
        let fields = |part: Part| {
            let mut one = Edits::default();
            Parts::only(&[part]).put(&everything(3), &mut one);
            different(&one, &Edits::default())
        };
        assert_eq!(fields(Part::White), ["light", "temperature", "tint"]);
        assert_eq!(fields(Part::Sharpness), ["plain_sharpness", "sharpening", "sharpness"]);
        assert_eq!(fields(Part::Noise), ["ai_denoise", "color_noise", "fixed_basics", "noise", "plain_color"]);
        assert_eq!(fields(Part::Lens), ["defringe", "lens"]);
        let mut usual = Edits::default();
        Parts::default().put(&everything(3), &mut usual);
        let stays = different(&usual, &everything(3));
        assert_eq!(stays, ["crop", "masks", "spots"], "as it always was");
    }

    #[test]
    fn the_choice_is_understood_by_older_and_newer_versions() {
        let read = |text: &str| serde_json::from_str::<Parts>(text).unwrap();
        let some = Parts::only(&[Part::Color, Part::Crop]);
        assert_eq!(read(&serde_json::to_string(&some).unwrap()), some);
        // A part that this version doesn't know, and one that the other didn't.
        let mut expected = Parts::default();
        expected.0[Part::Light as usize] = false;
        assert_eq!(read(r#"{"light": false, "sound": true}"#), expected);
        for nonsense in ["3", "null", "[]", r#"{"light": 1}"#] {
            assert_eq!(read(nonsense), Parts::default());
        }
    }

    #[test]
    fn the_notice_says_what_is_unusual() {
        let without = |parts: &[Part]| {
            let mut some = Parts::default();
            parts.iter().for_each(|part| some.0[*part as usize] = false);
            some
        };
        let say = |parts: Parts, photos| parts.notice(photos).unwrap_or_default();
        assert_eq!(say(Parts::default(), 1), "");
        assert_eq!(say(Parts::default(), 12), "Pasted to 12 photos");
        let two = Parts::only(&[Part::Color, Part::Light]);
        assert_eq!(say(two, 12), "Pasted light and color to 12 photos");
        assert_eq!(say(two, 1), "Pasted light and color");
        assert_eq!(say(Parts::only(&[Part::Look, Part::Light]), 1), "Pasted profile and LUT, light");
        assert_eq!(say(without(&[Part::Light]), 12), "Pasted settings to 12 photos, but not light");
        assert_eq!(say(Parts::ALL, 1), "Pasted settings, also crop and perspective, healing, masks");
    }
}
