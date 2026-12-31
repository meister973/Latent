//! The side panel: histogram, sliders and buttons. It changes [`Edits`] directly and reports
//! everything else as an [`Action`].

use std::sync::Arc;

use eframe::egui::{self, Align2, Color32, Sense, Stroke, pos2, vec2};

use crate::{
    auto::{BINS, Histogram},
    controls::{
        COLORFUL, Header, TEMPERATURE, TINT, cross, header, hint, icon_button, kelvin, label, list, ring, row, slider, slider_of,
        slider_to, tabs, waiting,
    },
    denoise::Model,
    display,
    film,
    edits::{
        COLORS, Calibration, Curves, Defringe, Edits, Grading, Lens, Light, MAX_EXPOSURE, MAX_POINT_COLORS,
        MAX_POINTS, Mixer, Name, Points,
    },
    icons::Icon,
    lens::{CAMERA, Lenses},
    lensfun::{self, Choice},
    look::{LIGHT_TINT, White},
    history::Shown,
    library::Snapshot,
    shelf::{self, Kind},
    system,
    table::{Curve, from_hsv, to_hsv},
    theme::{self, ACCENT, BRIGHT, FAINT, MUTED, RED, SUNKEN, TEXT},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    AutoTone,
    AutoWhite,
    PickWhite,
    /// Add the next color that is clicked in the photo to the point colors.
    PickColor,
    /// The pointer is on the range of this one.
    PeekColor(usize),
    Browse(Option<Kind>),
    Crop,
    Masks,
    Heal,
    /// Show what is blown out or black, or stop that.
    Clipping,
    Undo,
    Redo,
    Copy,
    Paste,
    ResetAll,
    GetAi(Model),
    /// Not anymore.
    StopGettingAi,
    /// Take over what was done to the photos of this folder in Lightroom.
    Lightroom,
    /// Show the photo in the right colors on this monitor, or stop that.
    MatchMonitor,
    /// The pointer is on the name of this one.
    PeekSnapshot(usize),
    /// How it would be without what is in this section, only while the button for it is held.
    PeekWithout(Section),
    /// How it was after so many steps of its history, only while the pointer is there.
    PeekStep(usize),
    GoToStep(usize),
    UseSnapshot(usize),
    /// Under this name.
    SaveSnapshot(String),
    RemoveSnapshot(String),
}

/// The parts of the panel that can be reset by themselves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Section {
    Light,
    Color,
    Curve,
    Mixer,
    PointColor,
    Grading,
    Detail,
    Effects,
    Lens,
    Calibration,
}

impl Section {
    /// Its settings as they were at first. What only says how they work stays: photos that were edited with an
    /// older version have it, and nobody changed anything there.
    pub fn reset(self, e: &mut Edits) {
        let usual = Edits::default();
        match self {
            Self::Light => {
                (e.exposure, e.contrast, e.highlights) = (0.0, 0.0, 0.0);
                (e.shadows, e.whites, e.blacks) = (0.0, 0.0, 0.0);
            }
            Self::Color => {
                (e.temperature, e.tint, e.vibrance, e.saturation) = (0.0, 0.0, 0.0, 0.0);
                (e.black_white, e.light) = (false, Light::default());
            }
            Self::Curve => e.curves = Curves::default(),
            Self::Mixer => (e.mixer, e.gray_mixer) = (Mixer::default(), usual.gray_mixer),
            Self::PointColor => e.point_colors.clear(),
            Self::Grading => e.grading = Grading::default(),
            Self::Detail => {
                (e.sharpness, e.noise, e.color_noise, e.ai_denoise) = (0.0, 0.0, 0.0, 0.0);
                (e.sharpening, e.defringe) = (usual.sharpening, Defringe::default());
            }
            Self::Effects => {
                (e.clarity, e.texture, e.dehaze) = (0.0, 0.0, 0.0);
                (e.grain, e.vignette) = (usual.grain, usual.vignette);
            }
            Self::Lens => e.lens = Lens::default(),
            Self::Calibration => e.calibration = Calibration::default(),
        }
    }

    /// Do what was clicked in its header.
    fn follow(self, head: &Header, edits: &mut Edits, peek: &mut Option<Action>) {
        if head.reset {
            self.reset(edits);
        }
        if head.peek {
            *peek = Some(Action::PeekWithout(self));
        }
    }
}

/// What the AI noise reduction is up to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ai {
    /// The open photo isn't a raw, or has unusual colors.
    Unsuitable,
    /// The network for this photo isn't downloaded yet.
    NoModel(Model),
    /// The share that is done.
    Downloading(f32),
    Working(f32),
    Ready,
}

/// What the panel needs to know to draw itself.
pub struct Info<'a> {
    pub histogram: Option<&'a Histogram>,
    /// The photo is fully loaded, so changes show up exactly.
    pub ready: bool,
    pub picking_white: bool,
    pub picking_color: bool,
    pub clipping: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub can_paste: bool,
    /// How many photos Paste applies to.
    pub targets: usize,
    pub ai: Ai,
    /// The name of the profile, and what is wrong with it.
    pub profile: &'a (String, Option<String>),
    pub lens: Option<&'a LensInfo>,
    pub snapshots: &'a [Snapshot],
    /// Only while that section is open: it can be long.
    pub history: Option<&'a Shown>,
    pub balance: Balance,
    /// From a sensor, so there may be more in the highlights.
    pub is_raw: bool,
}

/// What the sliders for white balance show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Balance {
    /// More or less than it was, for finished pictures.
    Relative,
    /// Not known before the raw is there.
    Loading,
    Light(White),
}

/// The usual kinds of light, with Adobe's numbers.
const LIGHTS: [(&str, Light); 6] = [
    ("Daylight", Light { kelvin: 5500.0, tint: 10.0 }),
    ("Cloudy", Light { kelvin: 6500.0, tint: 10.0 }),
    ("Shade", Light { kelvin: 7500.0, tint: 10.0 }),
    ("Tungsten", Light { kelvin: 2850.0, tint: 0.0 }),
    ("Fluorescent", Light { kelvin: 3800.0, tint: 21.0 }),
    ("Flash", Light { kelvin: 5500.0, tint: 0.0 }),
];

/// What is known about the lens of a photo.
pub struct LensInfo {
    /// Its name, if the file has one.
    name: Option<String>,
    /// How the photo was taken.
    settings: String,
    /// What corrects it. `None` if there is nothing for this lens.
    source: Option<String>,
    from_camera: bool,
    /// The photo shows how far the lens spreads its colors.
    has_fringes: bool,
    /// File and name of the profile that fits.
    matching: Option<(Name, String)>,
}

impl LensInfo {
    pub fn new(lenses: &Lenses, wanted: Name) -> Self {
        Self {
            name: lenses.shot.lens.first().cloned(),
            settings: lenses.shot.settings(),
            source: lenses.describe(wanted),
            from_camera: lenses.has_camera(),
            has_fringes: lenses.has_fringes(),
            matching: lenses.matching().map(|found| (Name::new(found.file()), found.name().to_owned())),
        }
    }
}

/// The histogram and how the photo was taken. They stay where they are, whatever is below them.
pub fn head(ui: &mut egui::Ui, info: &Info) -> Option<Action> {
    let clicked = paint_histogram(ui, info.histogram, info.clipping).clicked();
    let shot = info.lens.map_or("", |lens| &lens.settings);
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    let text = if shot.is_empty() { "No camera settings in this file" } else { shot };
    let color = if shot.is_empty() { FAINT } else { MUTED };
    ui.painter().text(row.center(), Align2::CENTER_CENTER, text, theme::font(12.0), color);
    if let Some(lens) = info.lens.and_then(|lens| lens.name.as_ref()) {
        response.on_hover_text(lens);
    }
    clicked.then_some(Action::Clipping)
}

/// What can be done with all settings together.
pub fn footer(ui: &mut egui::Ui, edits: &Edits, info: &Info) -> Option<Action> {
    let mut action = None;
    let width = (ui.available_width() - 2.0 * ui.spacing().item_spacing.x) / 3.0;
    let button = |ui: &mut egui::Ui, enabled, text: &str, hint: &str| {
        let hint = system::keys(hint);
        let button = egui::Button::new(text).min_size(vec2(width, 28.0));
        ui.add_enabled(enabled, button).on_hover_text(&hint).on_disabled_hover_text(hint).clicked()
    };
    let hint = "Copy these settings for other photos (Ctrl+C)";
    if button(ui, info.ready, "Copy", hint) {
        action = Some(Action::Copy);
    }
    let paste = match info.targets {
        1 => "Paste".to_owned(),
        n => format!("Paste to {n}"),
    };
    let hint = "Use the copied settings on the selected photos (Ctrl+V). Ctrl+Shift+V asks which of them";
    if button(ui, info.can_paste, &paste, hint) {
        action = Some(Action::Paste);
    }
    let changed = info.ready && *edits != Edits::default();
    if button(ui, changed, "Reset", "Back to how the photo was at first (Ctrl+Shift+R)") {
        action = Some(Action::ResetAll);
    }
    action
}

pub fn show(ui: &mut egui::Ui, edits: &mut Edits, info: &Info) -> Option<Action> {
    let mut action = None;
    let mut button = |ui: &mut egui::Ui, text: &str, hint: &str, what| {
        if ui.button(text).on_hover_text(hint).clicked() {
            action = Some(what);
        }
    };
    let mut browse = None;
    let mut snapshot = None;
    let mut step = None;
    let mut color = None;
    let mut peek = None;
    let usual = Edits::default();

    ui.add_enabled_ui(info.ready, |ui| {
        ui.horizontal(|ui| {
            label(ui, "Profile");
            let (name, problem) = info.profile;
            let mut text = egui::RichText::new(name);
            if problem.is_some() {
                text = text.color(RED);
            }
            let hint = "Films, profiles and LUTs, also those from Lightroom";
            let hint = problem.as_deref().unwrap_or(hint);
            let wide = egui::Button::new(text).truncate().min_size(vec2(ui.available_width(), 24.0));
            if ui.add(wide).on_hover_text(hint).clicked() {
                let kind = if film::is_film(edits.style.profile.get()) { Kind::Film } else { Kind::Profile };
                browse = Some(Action::Browse(Some(kind)));
            }
        });
        let style = &mut edits.style;
        if shelf::has_amount(style.profile) {
            slider_to(ui, "Amount", &mut style.amount, 0.0..=200.0, 0, 100.0);
        }
        film_sliders(ui, style);
        if !style.lut.is_empty() {
            slider_to(ui, "LUT amount", &mut style.lut_amount, 0.0..=200.0, 0, 100.0);
        }
        ui.add_space(8.0);

        let e = &mut *edits;
        let light = [e.exposure, e.contrast, e.highlights, e.shadows, e.whites, e.blacks];
        let head = header(ui, "Light", light != [0.0; 6], true, |ui| {
            let hint = "Find exposure, highlights, shadows, whites and blacks";
            button(ui, "Auto", hint, Action::AutoTone);
        });
        Section::Light.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| {
            slider(ui, "Exposure", &mut e.exposure, MAX_EXPOSURE, 2);
            slider(ui, "Contrast", &mut e.contrast, 100.0, 0);
            slider(ui, "Highlights", &mut e.highlights, 100.0, 0);
            slider(ui, "Shadows", &mut e.shadows, 100.0, 0);
            slider(ui, "Whites", &mut e.whites, 100.0, 0);
            slider(ui, "Blacks", &mut e.blacks, 100.0, 0);
            if info.is_raw {
                let mut recover = !e.clip_highlights;
                let hint = "Brings back highlights where only some of the colors are blown out. \
                    Lower Highlights or Exposure to see them";
                ui.checkbox(&mut recover, "Recover highlights").on_hover_text(hint);
                e.clip_highlights = !recover;
            }
            let mut keep = !e.plain_regions;
            let hint = "Highlights and Shadows change large areas, and small things in them keep their contrast. \
                Photos that were edited before version 1.3 start without it";
            ui.checkbox(&mut keep, "Keep local contrast").on_hover_text(hint);
            e.plain_regions = !keep;
        });

        let balance = [e.temperature, e.tint, e.vibrance, e.saturation];
        let changed = balance != [0.0; 4] || e.black_white || e.light != Light::default();
        let head = header(ui, "Color", changed, true, |ui| {
            button(ui, "Auto", "Find the white balance", Action::AutoWhite);
            let hint = "Click something gray or white in the photo (W)";
            if icon_button(ui, Icon::Pick, info.picking_white, hint).clicked() {
                browse = Some(Action::PickWhite);
            }
        });
        Section::Color.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| {
            if info.picking_white {
                hint(ui, "Click something gray or white in the photo");
            }
            white_balance(ui, e, info.balance);
            let limits = -100.0..=100.0;
            slider_of(ui, "Vibrance", &mut e.vibrance, limits.clone(), 0, 0.0, &COLORFUL);
            slider_of(ui, "Saturation", &mut e.saturation, limits, 0, 0.0, &COLORFUL);
            ui.checkbox(&mut e.black_white, "Black and white");
        });

        let changed = e.curves != Curves::default();
        let head = header(ui, "Tone curve", changed, false, |_| {});
        Section::Curve.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| tone_curve(ui, &mut e.curves));

        let changed = e.mixer != Mixer::default() || e.black_white && e.gray_mixer != usual.gray_mixer;
        let head = header(ui, "Color mixer", changed, false, |_| {});
        Section::Mixer.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| color_mixer(ui, e));

        let head = header(ui, "Point color", !e.point_colors.is_empty(), false, |_| {});
        Section::PointColor.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| color = point_color(ui, e, info.picking_color));

        let head = header(ui, "Color grading", e.grading != Grading::default(), false, |_| {});
        Section::Grading.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| color_grading(ui, &mut e.grading));

        let noise = [e.sharpness, e.noise, e.color_noise, e.ai_denoise];
        let changed = noise != [0.0; 4] || e.defringe != Defringe::default();
        let head = header(ui, "Detail", changed, false, |_| {});
        Section::Detail.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| {
            if let Some(wanted) = detail(ui, e, info.ai, info.is_raw) {
                browse = Some(wanted);
            }
        });

        let changed = [e.clarity, e.texture, e.dehaze, e.grain.amount, e.vignette.amount];
        let head = header(ui, "Effects", changed != [0.0; 5], false, |_| {});
        Section::Effects.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| effects(ui, e));

        if let Some(info) = info.lens {
            let head = header(ui, "Lens", e.lens != Lens::default(), false, |_| {});
            Section::Lens.follow(&head, e, &mut peek);
            body(ui, head.open, |ui| lens(ui, &mut e.lens, info));
        }

        let changed = e.calibration != Calibration::default();
        let head = header(ui, "Calibration", changed, false, |_| {});
        Section::Calibration.follow(&head, e, &mut peek);
        body(ui, head.open, |ui| calibration(ui, &mut e.calibration));

        // Not something to reset: they are the user's own, and undo doesn't bring them back.
        let count = |ui: &mut egui::Ui| {
            if !info.snapshots.is_empty() {
                ui.weak(info.snapshots.len().to_string());
            }
        };
        let open = header(ui, "Snapshots", false, false, count).open;
        body(ui, open, |ui| snapshot = snapshots(ui, edits, info.snapshots));

        let open = header(ui, "History", false, false, |_| {}).open;
        body(ui, open, |ui| match info.history {
            Some(shown) => step = history(ui, shown),
            None => ui.ctx().request_repaint(), // it was opened just now
        });
    });
    browse.or(color).or(action).or(snapshot).or(step).or(peek)
}

fn white_balance(ui: &mut egui::Ui, edits: &mut Edits, balance: Balance) {
    let mut white = match balance {
        Balance::Relative => {
            let limits = -100.0..=100.0;
            slider_of(ui, "Temperature", &mut edits.temperature, limits.clone(), 0, 0.0, &TEMPERATURE);
            slider_of(ui, "Tint", &mut edits.tint, limits, 0, 0.0, &TINT);
            return;
        }
        Balance::Loading => {
            for name in ["White balance", "Temperature", "Tint"] {
                waiting(ui, name);
            }
            return;
        }
        Balance::Light(white) => white,
    };
    let before = white;
    const AS_SHOT: &str = "As shot";
    let lights = [(AS_SHOT, white.as_shot)].into_iter().chain(LIGHTS);
    ui.horizontal(|ui| {
        label(ui, "White balance");
        let now = lights.clone().find(|(_, light)| *light == white.now).map_or("Custom", |(name, _)| name);
        list("light").width(ui.available_width()).selected_text(now).show_ui(ui, |ui| {
            for (name, light) in lights {
                if ui.selectable_label(name == now, name).clicked() {
                    white.now = light;
                }
            }
        });
    });
    kelvin(ui, "Temperature", &mut white.now.kelvin, white.as_shot.kelvin);
    let limits = -LIGHT_TINT..=LIGHT_TINT;
    slider_of(ui, "Tint", &mut white.now.tint, limits, 0, white.as_shot.tint, &TINT);
    // Looking at it changes nothing, also not the sliders from before there were kelvins.
    if white != before {
        white.put(edits);
    }
}

/// What is below a header.
fn body(ui: &mut egui::Ui, open: bool, contents: impl FnOnce(&mut egui::Ui)) {
    if open {
        contents(ui);
        ui.add_space(10.0);
    }
}

/// Returns whether the user wants to download a model, or to stop that.
fn detail(ui: &mut egui::Ui, edits: &mut Edits, ai: Ai, is_raw: bool) -> Option<Action> {
    let mut wanted = None;
    let bar = |ui: &mut egui::Ui, what: &str, done: f32| {
        hint(ui, &format!("{what} {:.0}%", done * 100.0));
        ui.add(egui::ProgressBar::new(done).desired_height(4.0).fill(ACCENT));
    };
    match ai {
        Ai::Ready | Ai::Working(_) => {
            let mut on = edits.ai_denoise > 0.0;
            let hint = "Remove noise with a neural network. Takes a few seconds, and runs on \
                        this computer only";
            if ui.checkbox(&mut on, "AI denoise").on_hover_text(hint).changed() {
                edits.ai_denoise = if on { 100.0 } else { 0.0 };
            }
        }
        Ai::NoModel(model) => {
            let text = format!("Get AI denoise ({} MB)", model.download_bytes() / 1_000_000);
            let (name, photos) = match model {
                Model::Bayer => ("Okeinla", "most cameras"),
                Model::Linear => ("RawNIND", "cameras like this one, for example Fujifilm X"),
            };
            let hint = format!(
                "Download the free {name} model once (GPL license). It is for photos from \
                 {photos}. After that it works offline, and photos never leave this computer"
            );
            if ui.button(text).on_hover_text(hint).clicked() {
                wanted = Some(Action::GetAi(model));
            }
        }
        Ai::Downloading(done) => {
            bar(ui, "Downloading AI denoise", done);
            if ui.button("Stop").clicked() {
                wanted = Some(Action::StopGettingAi);
            }
        }
        Ai::Unsuitable => {
            let hint = "AI noise reduction needs a raw photo. The sliders below work with every photo";
            let off = ui.add_enabled(false, egui::Checkbox::new(&mut false, "AI denoise"));
            off.on_disabled_hover_text(hint);
        }
    }
    match ai {
        Ai::Working(done) if edits.ai_denoise > 0.0 => bar(ui, "Removing noise", done),
        Ai::Ready if edits.ai_denoise > 0.0 => {
            slider_to(ui, "AI amount", &mut edits.ai_denoise, 0.0..=100.0, 0, 0.0);
        }
        _ => {}
    }
    let basic = |ui: &mut egui::Ui, plain: &mut bool, name: &str, hint: &str| {
        let mut on = !*plain;
        if is_raw && ui.checkbox(&mut on, name).on_hover_text(hint).changed() {
            *plain = !on;
        }
    };
    let hint = "Every raw starts a little sharper, because sensors see everything a bit soft. The slider adds to it";
    basic(ui, &mut edits.plain_sharpness, "Basic sharpening", hint);
    slider_to(ui, "Sharpness", &mut edits.sharpness, 0.0..=100.0, 0, 0.0);
    if edits.sharpness > 0.0 || (is_raw && !edits.plain_sharpness) {
        slider_to(ui, "   Radius", &mut edits.sharpening.radius, 0.5..=3.0, 1, 1.0);
        slider_to(ui, "   Masking", &mut edits.sharpening.masking, 0.0..=100.0, 0, 0.0);
    }
    slider_to(ui, "Noise", &mut edits.noise, 0.0..=100.0, 0, 0.0);
    let hint = "Every raw starts without the colored spots that noise makes, and with a little less grain if there is \
        much of it. The sliders add to it";
    basic(ui, &mut edits.plain_color, "Basic color noise reduction", hint);
    slider_to(ui, "Color noise", &mut edits.color_noise, 0.0..=100.0, 0, 0.0);
    let hint = "The noisier a photo is, the more noise is taken away by itself, and the less it is sharpened. \
        Photos that were edited before version 1.3 start without it";
    basic(ui, &mut edits.fixed_basics, "Adapt to the noise", hint);
    let Defringe { purple, green } = &mut edits.defringe;
    slider_to(ui, "Purple edges", purple, 0.0..=100.0, 0, 0.0);
    slider_to(ui, "Green edges", green, 0.0..=100.0, 0, 0.0);
    wanted
}

fn snapshots(ui: &mut egui::Ui, edits: &Edits, all: &[Snapshot]) -> Option<Action> {
    let mut action = None;
    let id = ui.scope_id();
    // The one that is about to be removed: undo doesn't bring it back.
    let mut doubtful: Option<String> = ui.data(|data| data.get_temp(id.with("doubtful"))).flatten();
    for (i, snapshot) in all.iter().enumerate() {
        ui.horizontal(|ui| {
            let asked = doubtful.as_ref() == Some(&snapshot.name);
            let room = ui.available_width() - if asked { 72.0 } else { 30.0 };
            let entry = egui::Button::selectable(snapshot.edits == *edits, &snapshot.name);
            let entry = ui.add(entry.truncate().min_size(vec2(room, 0.0)));
            if entry.clicked() {
                action = Some(Action::UseSnapshot(i));
            } else if entry.hovered() && action.is_none() {
                action = Some(Action::PeekSnapshot(i));
            }
            let remove = if asked { ui.small_button("Remove?") } else { cross(ui, "Remove this snapshot") };
            if remove.clicked() {
                if asked {
                    action = Some(Action::RemoveSnapshot(snapshot.name.clone()));
                }
                doubtful = (!asked).then(|| snapshot.name.clone());
            }
        });
    }
    ui.data_mut(|data| data.insert_temp(id.with("doubtful"), doubtful));

    let mut name: String = ui.data(|data| data.get_temp(id.with("name"))).unwrap_or_default();
    ui.horizontal(|ui| {
        let new = |i: &usize| all.iter().all(|one| one.name != format!("Snapshot {i}"));
        let usual = (all.len() + 1..).find(new).map(|i| format!("Snapshot {i}")).unwrap_or_default();
        let field = egui::TextEdit::singleline(&mut name).hint_text(&usual).char_limit(60);
        let field = ui.add(field.desired_width(ui.available_width() - 60.0));
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let hint = "Keep how the photo looks now, to come back to it later";
        if ui.button("Save").on_hover_text(hint).clicked() || enter {
            let typed = std::mem::take(&mut name);
            let typed = typed.trim();
            action = Some(Action::SaveSnapshot(if typed.is_empty() { usual } else { typed.to_owned() }));
        }
    });
    ui.data_mut(|data| data.insert_temp(id.with("name"), name));
    action
}

/// Everything that was done, the last step first.
fn history(ui: &mut egui::Ui, shown: &Shown) -> Option<Action> {
    let mut action = None;
    if shown.steps.is_empty() {
        hint(ui, "Nothing was done to this photo yet.");
        return None;
    }
    let height = 26.0;
    let room = height * 10.5;
    let area = egui::ScrollArea::vertical().id_salt("history").max_height(room).min_scrolled_height(room);
    let area = area.auto_shrink([false, true]);
    ui.spacing_mut().item_spacing.y = 0.0;
    area.show_rows(ui, height, shown.steps.len() + 1, |ui, rows| {
        for done in rows.map(|row| shown.steps.len() - row) {
            let name = done.checked_sub(1).map_or("At first", |i| &shown.steps[i]);
            let (place, line) = row(ui, height, done == shown.done);
            // What was taken back is still there until something else is done.
            let color = match done.cmp(&shown.done) {
                std::cmp::Ordering::Equal => BRIGHT,
                std::cmp::Ordering::Less => TEXT,
                std::cmp::Ordering::Greater => MUTED,
            };
            let left = egui::pos2(place.left() + 8.0, place.center().y);
            let painter = ui.painter().with_clip_rect(place);
            painter.text(left, egui::Align2::LEFT_CENTER, name, theme::font(13.0), color);
            if line.clicked() {
                action = Some(Action::GoToStep(done));
            } else if line.hovered() && done != shown.done && action.is_none() {
                action = Some(Action::PeekStep(done));
            }
        }
    });
    action
}

/// A color as bright as the others around it, by its hue from 0 to 6.
fn pure(hue: f32) -> Color32 {
    let [r, g, b] = from_hsv([hue, 0.62, 0.86]).map(|v| (v * 255.0) as u8);
    Color32::from_rgb(r, g, b)
}

fn color_mixer(ui: &mut egui::Ui, edits: &mut Edits) {
    let chosen = if edits.black_white {
        hint(ui, "How bright each color becomes");
        2
    } else {
        tabs(ui, "mixer", &["Hue", "Saturation", "Luminance"])
    };
    let values = match chosen {
        _ if edits.black_white => &mut edits.gray_mixer,
        0 => &mut edits.mixer.hue,
        1 => &mut edits.mixer.saturation,
        _ => &mut edits.mixer.luminance,
    };
    for ((name, hue), value) in COLORS.iter().zip(values) {
        // What each end of the slider does to this color.
        let own = pure(hue / 60.0);
        let colors = match chosen {
            0 => [-0.5, -0.25, 0.0, 0.25, 0.5].map(|turn| pure(hue / 60.0 + turn)).to_vec(),
            1 => vec![Color32::from_gray(140), own],
            _ => vec![own.lerp_to_gamma(Color32::BLACK, 0.75), own, own.lerp_to_gamma(Color32::WHITE, 0.6)],
        };
        slider_of(ui, name, value, -100.0..=100.0, 0, 0.0, &colors);
    }
}

fn point_color(ui: &mut egui::Ui, edits: &mut Edits, picking: bool) -> Option<Action> {
    let mut action = None;
    let id = ui.make_persistent_id("point color");
    let points = &mut edits.point_colors;
    // How many there were is remembered too, because a new one should be chosen right away.
    let (mut chosen, before): (usize, usize) =
        ui.data(|data| data.get_temp(id)).unwrap_or_default();
    if points.len() > before {
        chosen = points.len() - 1;
    }
    ui.horizontal_wrapped(|ui| {
        for (i, point) in points.iter().enumerate() {
            let (rect, swatch) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
            let color = display::color(display::chosen(ui.ctx()).as_deref(), point.color);
            ui.painter().rect_filled(rect.shrink(3.0), 3.0, color);
            if i == chosen {
                ring(ui, rect.shrink(3.0), 3);
            }
            if swatch.clicked() {
                chosen = i;
            }
        }
        let text = if picking { "Click in the photo…" } else { "Pick a color" };
        let button = ui.add_enabled(points.len() < MAX_POINT_COLORS, egui::Button::new(text));
        if button.on_hover_text("Click a color in the photo to change it and all like it").clicked()
        {
            action = Some(Action::PickColor);
        }
        if chosen < points.len() && ui.button("Remove").clicked() {
            points.remove(chosen);
            chosen = chosen.saturating_sub(1);
        }
    });
    if let Some(point) = points.get_mut(chosen) {
        let [r, g, b] = point.color;
        let hue = to_hsv([r, g, b])[0];
        let colors = [-1.0, -0.5, 0.0, 0.5, 1.0].map(|turn| pure(hue + turn));
        slider_of(ui, "Hue", &mut point.hue, -100.0..=100.0, 0, 0.0, &colors);
        slider(ui, "Saturation", &mut point.saturation, 100.0, 0);
        slider(ui, "Luminance", &mut point.luminance, 100.0, 0);
        let row =
            ui.scope(|ui| slider_to(ui, "Range", &mut point.range, 0.0..=100.0, 0, 50.0)).response;
        // It also stays while the slider is dragged past its end.
        let hovers =
            |i: &egui::InputState| i.pointer.hover_pos().is_some_and(|at| row.rect.contains(at));
        let pressed =
            |i: &egui::InputState| i.pointer.press_origin().is_some_and(|at| row.rect.contains(at));
        if ui.input(|i| if i.pointer.any_down() { pressed(i) } else { hovers(i) }) {
            action = action.or(Some(Action::PeekColor(chosen)));
        }
    }
    let count = points.len();
    ui.data_mut(|data| data.insert_temp(id, (chosen, count)));
    action
}

fn color_grading(ui: &mut egui::Ui, grading: &mut Grading) {
    let names = ["Shadows", "Middle", "Highlights", "All"];
    let tone = match tabs(ui, "grading", &names) {
        0 => &mut grading.shadows,
        1 => &mut grading.midtones,
        2 => &mut grading.highlights,
        _ => &mut grading.all,
    };
    let hues: Vec<_> = (0..=12).map(|i| pure(i as f32 / 2.0)).collect();
    slider_of(ui, "Hue", &mut tone.hue, 0.0..=360.0, 0, 0.0, &hues);
    let strength = [Color32::from_gray(120), pure(tone.hue / 60.0)];
    slider_of(ui, "Saturation", &mut tone.saturation, 0.0..=100.0, 0, 0.0, &strength);
    slider(ui, "Luminance", &mut tone.luminance, 100.0, 0);
    slider_to(ui, "Blending", &mut grading.blending, 0.0..=100.0, 0, 50.0);
    slider(ui, "Balance", &mut grading.balance, 100.0, 0);
}

fn calibration(ui: &mut egui::Ui, calibration: &mut Calibration) {
    let values = calibration.hue.iter_mut().zip(&mut calibration.saturation);
    for (name, (hue, saturation)) in ["Red", "Green", "Blue"].into_iter().zip(values) {
        slider(ui, &format!("{name} hue"), hue, 100.0, 0);
        slider(ui, "   Saturation", saturation, 100.0, 0);
    }
}

fn effects(ui: &mut egui::Ui, edits: &mut Edits) {
    slider(ui, "Texture", &mut edits.texture, 100.0, 0);
    slider(ui, "Clarity", &mut edits.clarity, 100.0, 0);
    slider(ui, "Dehaze", &mut edits.dehaze, 100.0, 0);
    let vignette = &mut edits.vignette;
    slider(ui, "Vignette", &mut vignette.amount, 100.0, 0);
    if vignette.amount != 0.0 {
        slider_to(ui, "   Midpoint", &mut vignette.midpoint, 0.0..=100.0, 0, 50.0);
        slider(ui, "   Roundness", &mut vignette.roundness, 100.0, 0);
        slider_to(ui, "   Feather", &mut vignette.feather, 0.0..=100.0, 0, 50.0);
    }
    let grain = &mut edits.grain;
    slider_to(ui, "Grain", &mut grain.amount, 0.0..=100.0, 0, 0.0);
    if grain.amount != 0.0 {
        slider_to(ui, "   Size", &mut grain.size, 0.0..=100.0, 0, 25.0);
        slider_to(ui, "   Roughness", &mut grain.roughness, 0.0..=100.0, 0, 50.0);
    }
}

/// What a film does besides its colors, if one is chosen.
pub fn film_sliders(ui: &mut egui::Ui, style: &mut crate::edits::Style) {
    let Some(stock) = film::stock(style.profile.get()) else { return };
    let film = &mut style.film;
    if stock.is_negative() {
        slider(ui, "Film exposure", &mut film.exposure, 3.0, 1);
    }
    slider_to(ui, "Film grain", &mut film.grain, 0.0..=200.0, 0, 100.0);
    slider_to(ui, "Film glow", &mut film.glow, 0.0..=200.0, 0, 100.0);
    slider_to(ui, "Film softness", &mut film.softness, 0.0..=200.0, 0, 100.0);
}

fn lens(ui: &mut egui::Ui, lens: &mut Lens, info: &LensInfo) {
    let Some(source) = &info.source else {
        let text = match &info.name {
            Some(name) => format!("There is no profile for the {name}"),
            None => "The photo doesn't say which lens it was taken with".into(),
        };
        hint(ui, &text);
        if info.has_fringes {
            let mut clean = lens.on && lens.fringes;
            if ui.checkbox(&mut clean, "Remove colored edges").changed() {
                (lens.on, lens.fringes) = (clean, clean);
            }
        }
        choose_lens(ui, lens);
        return;
    };
    let hint = "Straighten what the lens bends and brighten the corners it darkens";
    ui.checkbox(&mut lens.on, "Correct the lens").on_hover_text(hint);
    if !lens.on {
        return;
    }
    let about = |file: Name| match file.get() {
        "" => "What the camera wrote down for this photo",
        file if file.starts_with(lensfun::PREFIX) => "Measured by the lensfun project (CC BY-SA 3.0)",
        _ => "The profile Lightroom uses",
    };
    let mut all = Vec::new();
    if info.from_camera {
        all.push((Name::EMPTY, "From the camera"));
    }
    all.extend(info.matching.as_ref().map(|(file, name)| (*file, &**name)));
    let mut now = if lens.profile.get() == CAMERA { Name::EMPTY } else { lens.profile };
    if now.is_empty()
        && let Some((first, _)) = all.first()
    {
        now = *first;
    }
    if !all.iter().any(|(file, _)| *file == now) {
        all.push((now, source)); // chosen by hand, or by Lightroom
    }
    if let [(file, name)] = all[..] {
        let text = egui::Label::new(egui::RichText::new(name).weak()).truncate();
        ui.add(text).on_hover_text(about(file));
    } else {
        for (i, (file, name)) in all.into_iter().enumerate() {
            if ui.radio(file == now, name).on_hover_text(about(file)).clicked() {
                // The first one is what it takes by itself.
                lens.profile = if i == 0 { Name::EMPTY } else { file };
            }
        }
    }
    choose_lens(ui, lens);
    slider_to(ui, "Distortion", &mut lens.distortion, 0.0..=200.0, 0, 100.0);
    slider_to(ui, "Vignetting", &mut lens.vignetting, 0.0..=200.0, 0, 100.0);
    ui.checkbox(&mut lens.fringes, "Remove colored edges");
}

/// What is typed to find a lens, and all there are. Only while it is open.
type LensSearch = Option<(String, Arc<Vec<Choice>>)>;

fn choose_lens(ui: &mut egui::Ui, lens: &mut Lens) {
    const SHOWN: usize = 8;
    let id = ui.scope_id().with("choose lens");
    let mut search: LensSearch = ui.data(|data| data.get_temp(id)).flatten();
    let was_open = search.is_some();
    let button = ui.add(egui::Button::new("Choose another lens…").selected(was_open));
    if button.on_hover_text("For old or manual lenses, or if this is the wrong one").clicked() {
        search = if was_open { None } else { Some((String::new(), Arc::new(lensfun::choices()))) };
    }
    if let Some((typed, all)) = &mut search {
        let field = egui::TextEdit::singleline(typed).hint_text("Like: sigma 30mm 1.4");
        let field = ui.add(field.desired_width(f32::INFINITY));
        if !was_open {
            field.request_focus();
        }
        let mut chosen = None;
        if !typed.trim().is_empty() {
            let found: Vec<_> = lensfun::search(all, typed).collect();
            for choice in found.iter().take(SHOWN) {
                let entry = egui::Button::selectable(lens.profile.get() == choice.file, &choice.name);
                if ui.add(entry.truncate()).on_hover_text(&choice.name).clicked() {
                    chosen = Some(Name::new(&choice.file));
                }
            }
            if found.is_empty() {
                hint(ui, "There is none like that");
            } else if found.len() > SHOWN {
                hint(ui, &format!("{} more. Type more of the name", found.len() - SHOWN));
            }
        }
        if let Some(profile) = chosen {
            (lens.on, lens.profile) = (true, profile);
            search = None;
        }
    }
    ui.data_mut(|data| data.insert_temp(id, search));
}

/// A curve to drag, for all of the photo or for a mask.
pub fn tone_curve(ui: &mut egui::Ui, curves: &mut Curves) {
    /// How close to a point a click has to be to take it, in units of the curve.
    const REACH: f32 = 0.06;
    /// Points can't pass each other.
    const GAP: f32 = 0.01;
    let (points, color) = match tabs(ui, "curve", &["All", "Red", "Green", "Blue"]) {
        0 => (&mut curves.all, Color32::from_gray(220)),
        1 => (&mut curves.red, Color32::from_rgb(235, 90, 80)),
        2 => (&mut curves.green, Color32::from_rgb(100, 205, 100)),
        _ => (&mut curves.blue, Color32::from_rgb(100, 140, 250)),
    };
    let size = vec2(ui.available_width(), 210.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let help = "Click to add a point, drag to move it, double-click to remove it";
    let response = response.on_hover_text_at_pointer(help);
    let area = rect.shrink(6.0);
    let to_screen = |[x, y]: [f32; 2]| {
        pos2(area.left() + x * area.width(), area.bottom() - y * area.height())
    };
    let mut all = points.get().to_vec();
    if all.is_empty() {
        all = vec![[0.0, 0.0], [1.0, 1.0]];
    }

    let held_id = response.id.with("held");
    let mut held: Option<usize> = ui.data(|data| data.get_temp(held_id)).flatten();
    let at = response.interact_pointer_pos().map(|p| {
        let x = (p.x - area.left()) / area.width();
        let y = (area.bottom() - p.y) / area.height();
        [x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)]
    });
    let near = |all: &[[f32; 2]], [x, y]: [f32; 2]| {
        let away = |p: &[f32; 2]| (p[0] - x).hypot(p[1] - y);
        let nearest = (0..all.len()).min_by(|a, b| away(&all[*a]).total_cmp(&away(&all[*b])));
        nearest.filter(|i| away(&all[*i]) < REACH)
    };
    if let Some(at) = at {
        if response.double_clicked() {
            if let Some(i) = near(&all, at).filter(|i| (1..all.len() - 1).contains(i)) {
                all.remove(i);
            }
            held = None;
        } else if response.is_pointer_button_down_on() {
            held = held.or_else(|| near(&all, at)).or_else(|| {
                let next = all.iter().position(|p| p[0] > at[0]).unwrap_or(all.len());
                let room = all.iter().all(|p| (p[0] - at[0]).abs() > GAP);
                (room && all.len() < MAX_POINTS).then(|| {
                    all.insert(next, at);
                    next
                })
            });
            if let Some(i) = held.filter(|i| *i < all.len()) {
                let low = i.checked_sub(1).map_or(0.0, |i| all[i][0] + GAP);
                let high = all.get(i + 1).map_or(1.0, |p| p[0] - GAP);
                all[i] = [at[0].clamp(low, high.max(low)), at[1]];
            }
        }
    }
    if !response.is_pointer_button_down_on() {
        held = None;
    }
    ui.data_mut(|data| data.insert_temp(held_id, held));
    *points = Points::new(all.iter().copied());

    let painter = ui.painter();
    painter.rect_filled(rect, theme::RADIUS, SUNKEN);
    let thin = Stroke::new(1.0, Color32::from_gray(48));
    for i in 0..=4 {
        let at = i as f32 / 4.0;
        painter.line_segment([to_screen([at, 0.0]), to_screen([at, 1.0])], thin);
        painter.line_segment([to_screen([0.0, at]), to_screen([1.0, at])], thin);
    }
    let curve = Curve::through(&all);
    let line = (0..=96).map(|i| {
        let x = i as f32 / 96.0;
        to_screen([x, curve.as_ref().map_or(x, |curve| curve.at(x))])
    });
    painter.line(line.collect(), Stroke::new(1.5, color));
    for point in &all {
        painter.circle(to_screen(*point), 3.5, color, Stroke::new(1.0, Color32::BLACK));
    }
    if !points.get().is_empty() && ui.small_button("Straighten").clicked() {
        *points = Points::default();
    }
}

fn paint_histogram(ui: &mut egui::Ui, histogram: Option<&Histogram>, clipping: bool) -> egui::Response {
    let size = vec2(ui.available_width(), 84.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_text(
        "Click to mark what is blown out in red and what is black in blue (J)",
    );
    ui.painter().rect_filled(rect, theme::RADIUS, SUNKEN);
    let Some(histogram) = histogram else {
        return response;
    };
    // The first and last bins hold everything black and blown out; they would dwarf the rest.
    let inner = histogram.iter().flat_map(|bins| &bins[1..BINS - 1]);
    let highest = inner.copied().max().unwrap_or(0).max(1) as f32;
    let bar = rect.width() / BINS as f32;
    let mut mesh = egui::Mesh::default();
    // Alpha 0 adds the colors up: red over green is yellow, all three are gray.
    let colors = [(112, 28, 28), (28, 104, 28), (34, 48, 118)];
    for (bins, (r, g, b)) in histogram.iter().zip(colors) {
        let color = Color32::from_rgba_premultiplied(r, g, b, 0);
        let height = |i: usize| (bins[i] as f32 / highest).sqrt().min(1.0) * (rect.height() - 6.0);
        // From the middle of one bin to the middle of the next, a little smoother than it is.
        let smooth = |i: usize| match i {
            1.. if i < BINS - 1 => (height(i - 1) + 2.0 * height(i) + height(i + 1)) / 4.0,
            _ => height(i),
        };
        let first = mesh.vertices.len() as u32;
        for i in 0..BINS {
            let x = rect.left() + (i as f32 + 0.5) * bar;
            mesh.colored_vertex(pos2(x, rect.bottom() - smooth(i)), color);
            mesh.colored_vertex(pos2(x, rect.bottom()), color);
        }
        for i in (0..2 * (BINS as u32 - 1)).step_by(2).map(|i| first + i) {
            mesh.add_triangle(i, i + 1, i + 2);
            mesh.add_triangle(i + 1, i + 2, i + 3);
        }
    }
    ui.painter().add(mesh);
    // Blown out is one color at the end, black is all of them, as in the shader.
    let all: u32 = histogram[0].iter().sum();
    let black = histogram.iter().map(|bins| bins[0]).min().unwrap_or(0);
    let white = histogram.iter().map(|bins| bins[BINS - 1]).max().unwrap_or(0);
    for (count, x, way, color) in [
        (black, rect.left() + 4.0, 9.0, Color32::from_rgb(90, 130, 255)),
        (white, rect.right() - 4.0, -9.0, Color32::from_rgb(255, 80, 70)),
    ] {
        // Less than this is a lamp or a pupil.
        let color = if count > all / 2000 { color } else { Color32::from_gray(60) };
        let y = rect.top() + 4.0;
        let corners = vec![pos2(x, y), pos2(x + way, y), pos2(x, y + 9.0)];
        ui.painter().add(egui::Shape::convex_polygon(corners, color, Stroke::NONE));
    }
    if clipping {
        let line = Stroke::new(1.0, ACCENT);
        ui.painter().rect_stroke(rect, theme::RADIUS, line, egui::StrokeKind::Inside);
    }
    response
}
