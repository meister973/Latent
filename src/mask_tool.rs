//! The mask screen: a list of masks with their sliders, and shapes to draw on the photo.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CursorIcon, Key, Modifiers, PointerButton, Pos2, Rect, Sense, Stroke as Line, Vec2, vec2,
};

use crate::{
    controls::{
        self, COLORFUL, HUES, TEMPERATURE, TINT, buttons, cross, folded, folded_as, hint, icon_button, section, segments, slider, slider_of,
        slider_to,
    },
    crop::Projection,
    edits::{Curves, MAX_EXPOSURE},
    gpu::View,
    icons::Icon,
    lens::Upright,
    mask::{
        Adjust, Brightness, ColorRange, How, MAX_HUE, MAX_MASKS, MAX_SAMPLES, Mask, Masks, Part, Radial,
        Shape, Stroke,
    },
    mask::Picture,
    menu,
    panel::tone_curve,
    select_tool::{self, Place, Request, SelectTool, Status, Wish},
    sidebar::clean,
    system, theme,
};

/// Size of what can be dragged, in points.
pub const HANDLE: f32 = 18.0;
/// The distance between dabs, in units of their radius.
pub const SPACING: f32 = 0.2;
/// Shapes that were clicked instead of dragged get this size, in units of the longer side.
const USUAL_SIZE: f32 = 0.15;
/// How far a click for a color reaches, and one for a brightness, which is in percent.
const USUAL_SAMPLE: f32 = 0.004;
const USUAL_RANGE: f32 = 12.0;
const MIN_BRUSH: f32 = 0.002;
const MAX_BRUSH: f32 = 0.4;

/// The mouse is busy with something else.
pub const HAND_HINT: &str = "Hold Space to move the photo";

pub struct MaskTool {
    /// The mask and the part of it that are being changed. They may be gone after undo.
    mask: usize,
    part: usize,
    /// What the next drag over the photo makes.
    placing: Option<(Kind, Target)>,
    /// What the next part does to the mask.
    how: How,
    /// The press that is making or painting something right now.
    holding: Option<Holding>,
    brush: Brush,
    /// Show where the mask is also while it changes something.
    overlay: bool,
    pub select: SelectTool,
    /// The next click says what else belongs to the object, or doesn't.
    refining: bool,
    /// How many photos have masks to check. From the app.
    pub unsure: usize,
    /// For the app.
    pub follow: Option<Follow>,
    /// For the app: what to do with this mask.
    pub asked: Option<(usize, MaskAction)>,
    /// A mask was copied. From the app.
    pub can_paste: bool,
    /// What is typed as the new name of this mask. True until the field has the keyboard.
    renaming: Option<(usize, String, bool)>,
}

/// Something to do with a whole mask. Each is one step for undo.
#[derive(Clone, Debug, PartialEq)]
pub enum MaskAction {
    Invert,
    Duplicate { inverted: bool },
    /// Change it by what the mask with this number selects.
    Combine { with: usize, how: How },
    Copy,
    /// As one more mask.
    Paste { inverted: bool },
    /// Let the user type a name.
    Rename,
    /// The name that was typed. Empty for the usual one.
    Name(String),
}

/// What to do with the same mask in other photos.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Follow {
    /// Ask where to look for what this mask shows.
    Ask(usize),
    /// This mask is right.
    Right(usize),
    /// Go to the next photo to check.
    Next,
    /// Look once more in the photos to check, now with better examples.
    Again(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Linear,
    Radial,
    Brush,
    Brightness,
    Color,
    /// Found by [`SelectTool`]. It has a button of its own.
    Object,
}

const KINDS: [(Kind, &str, &str); 5] = [
    (Kind::Linear, "Linear", "Drag over the photo, from where it is full to where it ends"),
    (Kind::Radial, "Radial", "Drag over the photo, from the middle outwards"),
    (Kind::Brush, "Brush", "Paint over the photo. Hold Alt to erase"),
    (Kind::Brightness, "Brightness", "Everything about as bright as you choose"),
    (Kind::Color, "Color", "Click a color, or drag a box over it"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    NewMask,
    /// A part of the current mask.
    Part(How),
}

enum Holding {
    /// Making a shape that started here, in units of the photo.
    Shape([f32; 2]),
    /// Painting. The last dab was here.
    Paint([f32; 2]),
    /// Choosing a color. The box started here.
    Color([f32; 2]),
    /// Choosing a brightness.
    Brightness,
    /// A box around an object, from here to there.
    Object([[f32; 2]; 2]),
}

struct Brush {
    radius: f32,
    feather: f32,
    flow: f32,
    erase: bool,
}

/// How the photo lies on the screen.
#[derive(Clone)]
pub struct Placement {
    pub canvas: Rect,
    pub view: View,
    /// From units of the cropped photo to those of the whole one.
    pub to_photo: Projection,
    /// If the photo is shown without the faults of its lens.
    pub lens: Option<Upright>,
    /// Of the whole upright photo, in pixels.
    pub size: [f32; 2],
    /// How bright the unedited photo is under the pointer, from 0 to 100.
    pub brightness: Option<f32>,
    /// The mouse moves the photo for now, and tools leave it alone.
    pub hand: bool,
}

impl Placement {
    pub fn photo(&self, at: Pos2) -> [f32; 2] {
        let at = self.to_photo.apply(self.view.at(self.canvas, at));
        self.lens.as_ref().map_or(at, |lens| lens.recorded(at))
    }

    pub fn screen(&self, at: [f32; 2]) -> Pos2 {
        let at = self.lens.as_ref().map_or(at, |lens| lens.corrected(at));
        let shown = self.to_photo.inverse().apply(at);
        let place = |i: usize| (shown[i] - self.view.min[i]) / self.view.size[i];
        self.canvas.min + vec2(place(0), place(1)) * self.canvas.size()
    }

    pub fn pixels(&self, at: [f32; 2]) -> Vec2 {
        vec2(at[0] * self.size[0], at[1] * self.size[1])
    }

    pub fn units(&self, pixels: Vec2) -> [f32; 2] {
        [pixels.x / self.size[0], pixels.y / self.size[1]]
    }

    pub fn long_side(&self) -> f32 {
        self.size[0].max(self.size[1])
    }

    /// Points on the screen for a length in units of the longer side.
    pub fn points(&self, length: f32) -> f32 {
        let from = self.screen([0.0, 0.0]);
        let to = self.screen(self.units(vec2(self.long_side() * length, 0.0)));
        from.distance(to)
    }
}

impl MaskTool {
    pub fn new(masks: &Masks) -> Self {
        Self {
            mask: 0,
            part: 0,
            // There is nothing else to do yet.
            placing: masks.is_empty().then_some((Kind::Linear, Target::NewMask)),
            how: How::Add,
            holding: None,
            brush: Brush {
                radius: 0.05,
                feather: 50.0,
                flow: 100.0,
                erase: false,
            },
            overlay: false,
            select: SelectTool::new(),
            refining: false,
            unsure: 0,
            follow: None,
            asked: None,
            can_paste: false,
            renaming: None,
        }
    }

    /// For another photo, with the same brush.
    pub fn for_next(self, masks: &Masks) -> Self {
        Self { brush: self.brush, overlay: self.overlay, how: self.how, select: self.select.for_next(), ..Self::new(masks) }
    }

    /// To check this mask.
    pub fn checking(masks: &Masks, mask: usize) -> Self {
        Self { mask, overlay: true, ..Self::new(masks) }
    }

    /// Ready to paint a new mask.
    #[cfg(test)]
    pub fn painting() -> Self {
        let mut tool = Self::new(&Masks::default());
        tool.placing = Some((Kind::Brush, Target::NewMask));
        tool
    }

    /// Click one of the buttons that find something for a new mask.
    #[cfg(test)]
    pub fn press(&mut self, wish: Wish) {
        self.wish(wish, Place::NewMask);
    }

    /// The mask to show in red.
    pub fn overlay(&self, masks: &Masks) -> Option<usize> {
        let mask = masks.get(self.mask)?;
        let is_new = mask.adjust == Adjust::default();
        (self.overlay || is_new || self.holding.is_some()).then_some(self.mask)
    }

    /// Stop what is going on. Returns false if there is nothing to stop.
    pub fn cancel(&mut self, masks: &Masks) -> bool {
        // egui takes the keyboard from the field before anybody sees this Esc.
        self.renaming.take().is_some() || !masks.is_empty() && self.placing.take().is_some()
    }

    /// Whether "Show" is on.
    pub fn shows_overlay(&self) -> bool {
        self.overlay
    }

    pub fn toggle_overlay(&mut self) {
        self.overlay = !self.overlay;
    }

    /// Makes the brush larger or smaller by some steps.
    pub fn resize_brush(&mut self, steps: f32) {
        self.brush.radius = (self.brush.radius * 1.2f32.powf(steps)).clamp(MIN_BRUSH, MAX_BRUSH);
    }

    pub fn delete(&mut self, masks: &mut Masks) {
        if self.mask < masks.len() {
            masks.edit().remove(self.mask);
            self.select.forget_object();
            self.select(self.mask.saturating_sub(1));
        }
    }

    fn select(&mut self, mask: usize) {
        (self.mask, self.part, self.placing, self.renaming) = (mask, 0, None, None);
    }

    /// The mask that is being changed.
    pub fn current(&self) -> usize {
        self.mask
    }

    /// Changes a mask, or makes another one. Returns what was done, for the list of steps, or what is in the way.
    /// New ones go to the end, so all others keep their numbers: something may still be looked for in them.
    pub fn act(&mut self, i: usize, action: MaskAction, copied: Option<&Mask>, masks: &mut Masks) -> Result<&'static str, String> {
        let is_paste = matches!(action, MaskAction::Paste { .. });
        if !is_paste && i >= masks.len() {
            return Err("Choose a mask first".into());
        }
        if masks.len() >= MAX_MASKS && (is_paste || matches!(action, MaskAction::Duplicate { .. })) {
            return Err(format!("A photo can have {MAX_MASKS} masks"));
        }
        let (new, what) = match action {
            MaskAction::Invert => {
                masks.edit()[i].invert();
                (None, "Mask inverted")
            }
            MaskAction::Duplicate { inverted: false } => (Some(masks[i].copied()), "Mask duplicated"),
            MaskAction::Duplicate { inverted: true } => {
                let Mask { name, parts, .. } = masks[i].copied();
                let mut new = Mask { name, parts, ..Default::default() };
                new.invert();
                (Some(new), "Mask duplicated inverted")
            }
            MaskAction::Combine { with, how } => {
                let other = masks.get(with).filter(|_| with != i).cloned().ok_or("Choose another mask")?;
                let mut mask = masks[i].clone();
                if !mask.combine(how, &other) {
                    return Err("These masks have too many parts to combine them".into());
                }
                masks.edit()[i] = mask;
                (None, match how {
                    How::Add => "Mask added to another",
                    How::Subtract => "Mask subtracted from another",
                    How::Intersect => "Masks intersected",
                })
            }
            MaskAction::Paste { inverted } => {
                let mut new = copied.ok_or("Copy a mask first")?.copied();
                if inverted {
                    new.invert();
                }
                (Some(new), if inverted { "Mask pasted inverted" } else { "Mask pasted" })
            }
            MaskAction::Name(name) => {
                masks.edit()[i].name = clean(&name).unwrap_or_default();
                (None, "Mask renamed")
            }
            MaskAction::Copy => (None, "Mask copied"), // changes nothing
            MaskAction::Rename => {
                self.select(i);
                self.renaming = Some((i, masks[i].name.clone(), true));
                return Ok("");
            }
        };
        let i = match new {
            Some(new) => {
                masks.edit().push(new);
                masks.len() - 1
            }
            None => i,
        };
        if i != self.mask || self.placing.is_some() {
            self.select(i);
        }
        Ok(what)
    }

    /// Whether the mouse paints or makes a shape now, instead of moving the photo.
    pub fn takes_mouse(&self, masks: &Masks) -> bool {
        let picks = matches!(self.shape(masks), Some(Shape::Brightness(_) | Shape::Color(_)));
        let busy = self.placing.is_some() || self.holding.is_some() || self.refining;
        busy || picks || self.is_painting(masks)
    }

    /// Look for something in the photo, or let the user show it first.
    fn wish(&mut self, wish: Wish, place: Place) {
        if !self.select.is_possible(wish, place) {
            self.placing = None;
            return;
        }
        if wish == Wish::Object {
            let target = match place {
                Place::Part(_, how) => Target::Part(how),
                _ => Target::NewMask,
            };
            self.placing = Some((Kind::Object, target));
        } else {
            self.placing = None;
            self.select.ask(wish, place, Default::default());
        }
    }

    /// A model has arrived.
    pub fn downloaded(&mut self, model: crate::select_ai::Model) {
        if let Some((wish, place)) = self.select.downloaded(model) {
            self.wish(wish, place);
        }
    }

    /// The answer to a request.
    pub fn found(&mut self, request: &Request, picture: Picture, masks: &mut Masks) {
        let shape = Shape::Picture(picture);
        let part = |how, shape| Part { how, inverted: false, shape };
        let count = masks.len();
        let all = masks.edit();
        (self.mask, self.part) = match request.place {
            Place::Instead(mask, i)
                if all.get(mask).is_some_and(|mask| {
                    matches!(mask.parts.get(i), Some(Part { shape: Shape::Picture(_), .. }))
                }) =>
            {
                all[mask].parts[i].shape = shape;
                (mask, i)
            }
            Place::Part(mask, how) if mask < count => {
                let parts = &mut all[mask].parts;
                parts.push(part(how, shape));
                (mask, parts.len() - 1)
            }
            _ if count < MAX_MASKS => {
                all.push(Mask { parts: vec![part(How::Add, shape)], ..Default::default() });
                (count, 0)
            }
            _ => return,
        };
        self.placing = None;
        self.select.found(self.mask, self.part, request);
    }

    /// The one that is being changed.
    fn shape<'a>(&self, masks: &'a Masks) -> Option<&'a Shape> {
        Some(&masks.get(self.mask)?.parts.get(self.part)?.shape)
    }

    fn is_painting(&self, masks: &Masks) -> bool {
        let part = masks.get(self.mask).and_then(|mask| mask.parts.get(self.part));
        part.is_some_and(|part| matches!(part.shape, Shape::Brush(_)))
    }

    /// The part of the side panel that belongs to masks.
    pub fn panel(&mut self, ui: &mut egui::Ui, masks: &mut Masks, status: Status) {
        self.mask = self.mask.min(masks.len().saturating_sub(1));
        let changes = ui.input(|i| i.modifiers.shift || i.modifiers.alt);
        let is_object = self.select.hint(self.mask, self.part).is_some()
            && matches!(self.shape(masks), Some(Shape::Picture(_)));
        self.refining = changes && is_object && self.placing.is_none() && !status.working;
        select_tool::heading(ui, &mut self.select);
        ui.add_enabled_ui(masks.len() < MAX_MASKS, |ui| {
            let object = self.placing == Some((Kind::Object, Target::NewMask));
            if let Some(wish) = SelectTool::buttons(ui, object) {
                self.wish(wish, Place::NewMask);
            }
            if self.select.field(ui, status) {
                self.wish(Wish::Named, Place::NewMask);
            }
            if self.kinds(ui, Target::NewMask) {
                let part = Part { how: How::Add, inverted: false, shape: usual_brightness() };
                let all = masks.edit();
                all.push(Mask { parts: vec![part], ..Default::default() });
                self.select(all.len() - 1);
            }
        });
        if let Some((wish, place)) = self.select.progress(ui, status) {
            self.wish(wish, place);
        }
        if let Some((Kind::Object, _)) = self.placing {
            hint(ui, select_tool::OBJECT_HINT);
        } else if let Some((kind, _)) = self.placing {
            hint(ui, KINDS.iter().find(|(k, ..)| *k == kind).map_or("", |(.., hint)| *hint));
        }
        if self.takes_mouse(masks) {
            hint(ui, HAND_HINT);
        }
        if !masks.is_empty() || self.can_paste {
            section(ui, "Masks", |ui| {
                let button = egui::Button::new("Paste").small();
                if self.can_paste && ui.add(button).on_hover_text("Add the mask you copied").clicked() {
                    self.asked = Some((self.mask, MaskAction::Paste { inverted: false }));
                }
            });
        }

        let mut deleted = None;
        let names: Vec<String> = masks.iter().enumerate().map(|(i, mask)| format!("{}  {}", i + 1, mask.title())).collect();
        for i in 0..masks.len() {
            ui.horizontal(|ui| {
                let mut on = masks[i].on;
                if ui.checkbox(&mut on, "").on_hover_text("Use this mask").changed() {
                    masks.edit()[i].on = on;
                }
                let gap = ui.spacing().item_spacing.x;
                let size = vec2(ui.available_width() - 46.0 - 2.0 * gap, 26.0);
                if self.renaming.as_ref().is_some_and(|(renamed, ..)| *renamed == i) {
                    self.name_field(ui, size.x);
                } else {
                    // The empty text on the right keeps the name on the left.
                    let button = egui::Button::selectable(i == self.mask, &names[i]).truncate();
                    let button = ui.add_sized(size, button.right_text("").min_size(size));
                    if button.clicked() {
                        self.select(i);
                    }
                    button.context_menu(|ui| self.menu(ui, i, &names));
                }
                let more = icon_button(ui, Icon::More, false, "Invert, duplicate, combine and more");
                egui::Popup::menu(&more).show(|ui| self.menu(ui, i, &names));
                if cross(ui, "Delete this mask").clicked() {
                    deleted = Some(i);
                }
            });
        }
        if let Some(i) = deleted {
            masks.edit().remove(i);
            self.select.forget_object();
            self.select(if self.mask > i { self.mask - 1 } else { self.mask });
        }
        self.mask = self.mask.min(masks.len().saturating_sub(1));
        if let Some(mask) = masks.get(self.mask) {
            let mut changed = mask.clone();
            self.mask_panel(ui, &mut changed, status);
            if changed != *mask {
                masks.edit()[self.mask] = changed;
            }
        }
    }

    /// What can be done with mask `i`.
    fn menu(&mut self, ui: &mut egui::Ui, i: usize, names: &[String]) {
        if let Some(action) = menu::for_mask(ui, i, names, self.can_paste) {
            self.asked = Some((i, action));
        }
    }

    /// Where a mask gets its name. Esc leaves the old one.
    fn name_field(&mut self, ui: &mut egui::Ui, width: f32) {
        let Some((mask, name, is_new)) = &mut self.renaming else { return };
        let field = egui::TextEdit::singleline(name).hint_text("Name").char_limit(60);
        let field = ui.add_sized(vec2(width, 26.0), field);
        if std::mem::take(is_new) {
            field.request_focus();
        } else if field.lost_focus() {
            if !ui.input(|i| i.key_pressed(Key::Escape)) {
                self.asked = Some((*mask, MaskAction::Name(std::mem::take(name))));
            }
            self.renaming = None;
        }
    }

    /// Buttons for each kind of shape. True if a brightness should be added, which doesn't have to be
    /// drawn first.
    fn kinds(&mut self, ui: &mut egui::Ui, target: Target) -> bool {
        let on = KINDS.iter().position(|(kind, ..)| self.placing == Some((*kind, target)));
        let names = KINDS.iter().map(|(_, name, hint)| (*name, *hint));
        let Some(clicked) = buttons(ui, names, on) else { return false };
        let kind = KINDS[clicked].0;
        self.brush.erase = false;
        self.placing = Some((kind, target)).filter(|_| on != Some(clicked) && kind != Kind::Brightness);
        kind == Kind::Brightness
    }

    /// Whether a mask that Latent made is right.
    fn check(&mut self, ui: &mut egui::Ui, mask: &Mask) {
        let Some(found) = mask.found else { return };
        if self.unsure == 0 && !mask.is_unsure() {
            return;
        }
        let frame = egui::Frame::new().fill(theme::RAISED).corner_radius(theme::RADIUS).inner_margin(10);
        ui.add_space(6.0);
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            if mask.is_unsure() {
                ui.label("Is this the right part?");
                hint(ui, "Latent isn’t sure. If something is wrong, change the mask with the brush or another shape.");
                ui.add_space(4.0);
                let right = controls::primary("It’s right");
                if ui.add(right).on_hover_text("Go on to the next photo to check").clicked() {
                    self.follow = Some(Follow::Right(self.mask));
                }
                return;
            }
            let photos = if self.unsure == 1 { "photo" } else { "photos" };
            ui.label(format!("{} more {photos} to check", self.unsure));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Next").clicked() {
                    self.follow = Some(Follow::Next);
                }
                let hint = "Latent learns from the masks you changed or approved, and looks at the others once more";
                if found.sure >= 1.0 && ui.button("Try them again").on_hover_text(hint).clicked() {
                    self.follow = Some(Follow::Again(self.mask));
                }
            });
        });
        ui.add_space(4.0);
    }

    fn mask_panel(&mut self, ui: &mut egui::Ui, mask: &mut Mask, status: Status) {
        self.check(ui, mask);
        section(ui, "Shape", |ui| {
            ui.checkbox(&mut self.overlay, "Show").on_hover_text("Show the mask in red (O)");
        });
        let mut deleted = None;
        let several = mask.parts.len() > 1;
        for (i, part) in mask.parts.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                if several {
                    let sign = match part.how {
                        _ if i == 0 => "   ",
                        How::Add => "+",
                        How::Subtract => "−",
                        How::Intersect => "&",
                    };
                    let hint = "Add, subtract or intersect";
                    let sign = egui::Button::new(sign).min_size(vec2(22.0, 0.0));
                    if ui.add_enabled(i > 0, sign).on_hover_text(hint).clicked() {
                        part.how = match part.how {
                            How::Add => How::Subtract,
                            How::Subtract => How::Intersect,
                            How::Intersect => How::Add,
                        };
                    }
                }
                let name = part.shape.name().to_owned();
                if ui.selectable_label(several && i == self.part, name).clicked() {
                    (self.part, self.placing) = (i, None);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if several && cross(ui, "Remove this part").clicked() {
                        deleted = Some(i);
                    }
                    ui.checkbox(&mut part.inverted, "Invert");
                });
            });
        }
        if let Some(i) = deleted {
            self.select.forget_object();
            mask.parts.remove(i);
            self.part = 0;
        }
        self.part = self.part.min(mask.parts.len().saturating_sub(1));
        match mask.parts.get_mut(self.part).map(|part| &mut part.shape) {
            Some(Shape::Radial(radial)) => {
                slider_to(ui, "Feather", &mut radial.feather, 0.0..=100.0, 0, 50.0);
            }
            Some(Shape::Brush(_)) => {
                let brush = &mut self.brush;
                let mut size = brush.radius * 100.0;
                let range = MIN_BRUSH * 100.0..=MAX_BRUSH * 100.0;
                slider_to(ui, "Brush size", &mut size, range, 1, 5.0);
                brush.radius = size / 100.0;
                slider_to(ui, "Feather", &mut brush.feather, 0.0..=100.0, 0, 50.0);
                slider_to(ui, "Flow", &mut brush.flow, 1.0..=100.0, 0, 100.0);
                ui.checkbox(&mut brush.erase, "Erase").on_hover_text(system::keys("Or hold Alt while painting"));
            }
            Some(Shape::Brightness(range)) => {
                hint(ui, "Click the photo to choose a brightness");
                let before = *range;
                slider_to(ui, "From", &mut range.from, 0.0..=100.0, 0, 0.0);
                slider_to(ui, "To", &mut range.to, 0.0..=100.0, 0, 100.0);
                // One end pushes the other along.
                if range.from != before.from {
                    range.to = range.to.max(range.from);
                }
                range.from = range.from.min(range.to);
                slider_to(ui, "Fade below", &mut range.soft_below, 0.0..=100.0, 0, 20.0);
                slider_to(ui, "Fade above", &mut range.soft_above, 0.0..=100.0, 0, 20.0);
            }
            Some(Shape::Color(color)) => {
                hint(ui, &system::keys("Click a color. Shift+click adds more"));
                slider_to(ui, "Range", &mut color.range, 0.0..=100.0, 0, 50.0);
            }
            Some(Shape::Picture(_)) if self.select.hint(self.mask, self.part).is_some() => {
                hint(ui, &system::keys("Shift+click adds to it, Alt+click removes"));
            }
            _ => {}
        }
        let mut brightness = false;
        let mut wish = None;
        folded(ui, "Change the shape", |ui| {
            const HOW: [How; 3] = [How::Add, How::Subtract, How::Intersect];
            let chosen = HOW.iter().position(|how| *how == self.how);
            if let Some(i) = segments(ui, &["Add", "Subtract", "Intersect"], chosen) {
                self.how = HOW[i];
                self.placing = None;
            }
            hint(ui, match self.how {
                How::Add => "Choose what else belongs to the mask",
                How::Subtract => "Choose what to take away from the mask",
                How::Intersect => "Only what is also in this stays in the mask",
            });
            let how = self.how;
            let object = self.placing == Some((Kind::Object, Target::Part(how)));
            if let Some(clicked) = SelectTool::buttons(ui, object) {
                wish = Some((clicked, Place::Part(self.mask, how)));
            }
            // One field is enough: it is above, for new masks. Here a button uses what it says.
            if let Some(typed) = self.select.typed(status)
                && ui.add(egui::Button::new(format!("“{typed}”")).truncate()).clicked()
            {
                wish = Some((Wish::Named, Place::Part(self.mask, how)));
            }
            brightness = self.kinds(ui, Target::Part(how));
        });
        if let Some((wish, place)) = wish {
            self.wish(wish, place);
        }
        if brightness {
            mask.parts.push(Part { how: self.how, inverted: false, shape: usual_brightness() });
            self.part = mask.parts.len() - 1;
        }

        let hint = "Make the same mask, with the same settings, in other photos of what this one shows";
        ui.add_space(4.0);
        let button = egui::Button::new("Find it in other photos…").min_size(vec2(0.0, 28.0));
        let row = egui::Layout::top_down_justified(egui::Align::Center);
        let button = ui.with_layout(row, |ui| ui.add_enabled(!mask.parts.is_empty(), button)).inner;
        if button.on_hover_text(hint).clicked() {
            self.follow = Some(Follow::Ask(self.mask));
        }

        section(ui, "Light", |ui| {
            let changed = mask.adjust != Adjust::default();
            if ui.add_enabled(changed, egui::Button::new("Reset").small()).clicked() {
                mask.adjust = Adjust::default();
            }
        });
        slider_to(ui, "Amount", &mut mask.amount, 0.0..=200.0, 0, 100.0);
        let adjust = &mut mask.adjust;
        slider(ui, "Exposure", &mut adjust.exposure, MAX_EXPOSURE, 2);
        for (name, value) in [
            ("Contrast", &mut adjust.contrast),
            ("Highlights", &mut adjust.highlights),
            ("Shadows", &mut adjust.shadows),
            ("Whites", &mut adjust.whites),
            ("Blacks", &mut adjust.blacks),
        ] {
            slider(ui, name, value, 100.0, 0);
        }
        // The dot says that there is one while it is closed.
        let title = if adjust.curves == Curves::default() { "Curve" } else { "Curve •" };
        folded_as(ui, "Curve", title, |ui| tone_curve(ui, &mut adjust.curves));
        section(ui, "Color", |_| {});
        for (name, value, colors) in [
            ("Temperature", &mut adjust.temperature, &TEMPERATURE[..]),
            ("Tint", &mut adjust.tint, &TINT),
            ("Saturation", &mut adjust.saturation, &COLORFUL),
        ] {
            slider_of(ui, name, value, -100.0..=100.0, 0, 0.0, colors);
        }
        slider_of(ui, "Hue", &mut adjust.hue, -MAX_HUE..=MAX_HUE, 0, 0.0, &HUES);
        section(ui, "Effects", |_| {});
        for (name, value) in [
            ("Texture", &mut adjust.texture),
            ("Clarity", &mut adjust.clarity),
            ("Dehaze", &mut adjust.dehaze),
            ("Sharpness", &mut adjust.sharpness),
            ("Noise", &mut adjust.noise),
            ("Color noise", &mut adjust.color_noise),
        ] {
            slider(ui, name, value, 100.0, 0);
        }
    }

    /// Handle the mouse and draw the shapes. Goes on top of the photo.
    pub fn canvas(&mut self, ui: &egui::Ui, place: Placement, masks: &mut Masks) {
        let painter = ui.painter().with_clip_rect(place.canvas);
        if place.hand {
            let part = masks.get(self.mask).and_then(|mask| mask.parts.get(self.part));
            if let Some(part) = part.filter(|_| self.placing.is_none()) {
                outline(&painter, &place, &part.shape);
            }
            return;
        }
        if self.takes_mouse(masks) {
            self.draw_shape(ui, &place, masks);
        }
        let Some(mask) = masks.get(self.mask) else { return };
        if self.holding.is_some() || self.is_painting(masks) && self.placing.is_none() {
            // Handles would be in the way of painting.
            if let Some(Holding::Shape(_) | Holding::Color(_)) = self.holding {
                outline(&painter, &place, &mask.parts[self.part].shape);
            }
            return;
        }
        let shape = mask.parts.get(self.part).map(|part| &part.shape);
        if let Some(shape) = shape {
            outline(&painter, &place, shape);
        }
        // Another widget is on top while a new shape is waiting to be drawn.
        if self.placing.is_some() {
            return;
        }
        let mut change = None;
        let all = shape.map(|shape| handles(shape, &place)).unwrap_or_default();
        for (i, at) in all.into_iter().enumerate() {
            let at = place.screen(at);
            let id = ui.scope_id().with(("mask handle", self.mask, self.part, i));
            let area = Rect::from_center_size(at, Vec2::splat(HANDLE)).intersect(place.canvas);
            let response = ui.interact(area, id, Sense::drag());
            let hot = response.hovered() || response.dragged();
            if hot {
                ui.ctx().set_cursor_icon(CursorIcon::Grab);
            }
            if let (true, Some(pointer)) = (response.dragged(), response.interact_pointer_pos()) {
                change = Some((i, place.photo(pointer)));
            }
            handle(&painter, at, hot);
        }
        if let Some((i, to)) = change {
            let shape = &mut masks.edit()[self.mask].parts[self.part].shape;
            drag(shape, i, to, &place);
        }
    }

    /// Make a new shape or paint.
    fn draw_shape(&mut self, ui: &egui::Ui, place: &Placement, masks: &mut Masks) {
        let id = ui.scope_id().with("mask canvas");
        let response = ui.interact(place.canvas, id, Sense::click_and_drag());
        let paints = match self.placing {
            Some((kind, _)) => kind == Kind::Brush,
            None => self.is_painting(masks),
        };
        if response.hovered() {
            ui.ctx().set_cursor_icon(if paints { CursorIcon::None } else { CursorIcon::Crosshair });
        }
        if let (true, None) = (self.refining, &self.holding) {
            if let (true, Some(at)) = (response.clicked(), response.interact_pointer_pos()) {
                self.select.add_point(place.photo(at), !ui.input(|i| i.modifiers.alt));
            }
            return;
        }
        if paints && let Some(at) = response.hover_pos() {
            let painter = ui.painter().with_clip_rect(place.canvas);
            let radius = place.points(self.brush.radius).max(1.0);
            painter.circle_stroke(at, radius + 1.0, Line::new(1.0, Color32::from_black_alpha(160)));
            painter.circle_stroke(at, radius, Line::new(1.0, Color32::WHITE));
        }

        let is_down = response.is_pointer_button_down_on()
            && ui.input(|i| i.pointer.button_down(PointerButton::Primary));
        let Some(pointer) = response.interact_pointer_pos().filter(|_| is_down) else {
            match self.holding.take() {
                Some(Holding::Shape(from)) => self.finish_shape(place, masks, from),
                Some(Holding::Object(ends)) => self.finish_object(place, ends),
                _ => {}
            }
            return;
        };
        if self.holding.is_none() {
            let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
            let from = place.photo(from);
            self.start(from, ui.input(|i| i.modifiers), masks);
        }
        match &mut self.holding {
            Some(Holding::Object([from, to])) => {
                *to = place.photo(pointer);
                let area = Rect::from_two_pos(place.screen(*from), place.screen(*to));
                let painter = ui.painter().with_clip_rect(place.canvas);
                for (width, color) in [(3.0, Color32::from_black_alpha(90)), (1.0, Color32::WHITE)] {
                    painter.rect_stroke(area, 0.0, Line::new(width, color), egui::StrokeKind::Middle);
                }
            }
            Some(Holding::Shape(from)) => {
                let (from, to) = (*from, place.photo(pointer));
                let shape = &mut masks.edit()[self.mask].parts[self.part].shape;
                *shape = made(shape, from, to, place);
            }
            Some(Holding::Color(from)) => {
                let sample = sample_box(*from, place.photo(pointer), place);
                if let Shape::Color(color) = &mut masks.edit()[self.mask].parts[self.part].shape
                    && let Some(last) = color.samples.last_mut()
                {
                    *last = sample;
                }
            }
            Some(Holding::Brightness) => {
                if let Some(at) = place.brightness
                    && let Shape::Brightness(range) =
                        &mut masks.edit()[self.mask].parts[self.part].shape
                {
                    let round = |v: f32| v.round().clamp(0.0, 100.0);
                    *range = Brightness {
                        from: round(at - USUAL_RANGE),
                        to: round(at + USUAL_RANGE),
                        soft_below: USUAL_RANGE,
                        soft_above: USUAL_RANGE,
                    };
                }
            }
            Some(Holding::Paint(last)) => {
                // The mouse moves more often than the screen changes.
                let moves = ui.input(|i| {
                    let at = |event: &egui::Event| match event {
                        egui::Event::PointerMoved(at) => Some(*at),
                        _ => None,
                    };
                    i.events.iter().filter_map(at).collect::<Vec<_>>()
                });
                let step = (self.brush.radius * place.long_side() * SPACING).max(0.5);
                let mut dabs = Vec::new();
                for to in moves.into_iter().chain([pointer]).map(|at| place.photo(at)) {
                    let way = place.pixels(to) - place.pixels(*last);
                    let count = (way.length() / step) as usize;
                    for _ in 0..count {
                        let next = place.pixels(*last) + way.normalized() * step;
                        *last = place.units(next);
                        dabs.push(*last);
                    }
                }
                if !dabs.is_empty()
                    && let Shape::Brush(strokes) =
                        &mut masks.edit()[self.mask].parts[self.part].shape
                    && let Some(stroke) = strokes.last_mut()
                {
                    Arc::make_mut(&mut stroke.dabs).extend(dabs);
                }
            }
            None => {}
        }
    }

    /// The mouse was pressed at `from`.
    fn start(&mut self, from: [f32; 2], keys: Modifiers, masks: &mut Masks) {
        if let Some((Kind::Object, _)) = self.placing {
            self.holding = Some(Holding::Object([from; 2]));
            return;
        }
        if let Some((kind, target)) = self.placing.take() {
            let shape = match kind {
                Kind::Linear => Shape::Linear { full: from, none: from },
                Kind::Radial => Shape::Radial(Radial {
                    center: from,
                    radii: [0.0; 2],
                    angle: 0.0,
                    feather: 50.0,
                }),
                Kind::Brush => Shape::Brush(Vec::new()),
                Kind::Color => Shape::Color(ColorRange { samples: Vec::new(), range: 50.0 }),
                Kind::Brightness | Kind::Object => usual_brightness(),
            };
            let all = masks.edit();
            let how = match target {
                Target::Part(how) if self.mask < all.len() => how,
                _ => {
                    all.push(Mask::default());
                    self.mask = all.len() - 1;
                    How::Add
                }
            };
            let parts = &mut all[self.mask].parts;
            parts.push(Part { how, inverted: false, shape });
            self.part = parts.len() - 1;
        }
        let part = masks.get(self.mask).and_then(|mask| mask.parts.get(self.part));
        self.holding = Some(match part.map(|part| &part.shape) {
            Some(Shape::Brush(_)) => {
                if let Shape::Brush(strokes) = &mut masks.edit()[self.mask].parts[self.part].shape {
                    strokes.push(Stroke {
                        radius: self.brush.radius,
                        feather: self.brush.feather,
                        flow: self.brush.flow,
                        erase: self.brush.erase || keys.alt,
                        dabs: Arc::new(vec![from]),
                    });
                }
                Holding::Paint(from)
            }
            Some(Shape::Color(_)) => {
                if let Shape::Color(color) = &mut masks.edit()[self.mask].parts[self.part].shape {
                    // Without Shift it starts over, and there is only room for some.
                    let kept = if keys.shift { MAX_SAMPLES - 1 } else { 0 };
                    color.samples.truncate(kept);
                    color.samples.push([from[0], from[1], from[0], from[1]]);
                }
                Holding::Color(from)
            }
            Some(Shape::Brightness(_)) => Holding::Brightness,
            Some(_) => Holding::Shape(from),
            None => return,
        });
    }

    /// The box around an object is complete.
    fn finish_object(&mut self, place: &Placement, ends: [[f32; 2]; 2]) {
        let Some((_, target)) = self.placing.take() else { return };
        let to = match target {
            Target::NewMask => Place::NewMask,
            Target::Part(how) => Place::Part(self.mask, how),
        };
        let size = place.pixels(ends[0]).distance_to(place.pixels(ends[1]));
        let hint = select_tool::hint_from(ends, size < place.long_side() * 0.01);
        self.select.ask(Wish::Object, to, hint);
    }

    /// A click without a drag still makes something useful.
    fn finish_shape(&self, place: &Placement, masks: &mut Masks, from: [f32; 2]) {
        let shape = &mut masks.edit()[self.mask].parts[self.part].shape;
        let size = match shape {
            Shape::Linear { full, none } => place.pixels(*full).distance_to(place.pixels(*none)),
            Shape::Radial(radial) => place.pixels(radial.radii).max_elem(),
            _ => return,
        };
        if size < place.long_side() * 0.01 {
            let far = place.pixels(from) + Vec2::splat(place.long_side() * USUAL_SIZE);
            *shape = made(shape, from, place.units(far), place);
        }
    }
}

/// The brighter part of the photo.
fn usual_brightness() -> Shape {
    Shape::Brightness(Brightness { from: 65.0, to: 100.0, soft_below: 20.0, soft_above: 20.0 })
}

/// The box between two places, or a small one around a click.
fn sample_box(from: [f32; 2], to: [f32; 2], place: &Placement) -> [f32; 4] {
    let least = place.units(Vec2::splat(place.long_side() * USUAL_SAMPLE));
    let side = |i: usize| {
        let (low, high) = (from[i].min(to[i]), from[i].max(to[i]));
        if high - low > 2.0 * least[i] { (low, high) } else { (from[i] - least[i], from[i] + least[i]) }
    };
    let ((left, right), (top, bottom)) = (side(0), side(1));
    [left, top, right, bottom]
}

trait Distance {
    fn distance_to(self, other: Self) -> f32;
}

impl Distance for Vec2 {
    fn distance_to(self, other: Self) -> f32 {
        (self - other).length()
    }
}

/// What dragging from one place to another makes.
fn made(shape: &Shape, from: [f32; 2], to: [f32; 2], place: &Placement) -> Shape {
    match shape {
        Shape::Radial(radial) => {
            let away = (place.pixels(to) - place.pixels(from)).abs();
            Shape::Radial(Radial { center: from, radii: place.units(away), ..*radial })
        }
        _ => Shape::Linear { full: from, none: to },
    }
}

/// Everything that can be dragged on a shape, in units of the photo.
fn handles(shape: &Shape, place: &Placement) -> Vec<[f32; 2]> {
    match shape {
        Shape::Linear { full, none } => {
            let middle = [(full[0] + none[0]) / 2.0, (full[1] + none[1]) / 2.0];
            vec![middle, *full, *none]
        }
        Shape::Radial(radial) => {
            // The last one turns it.
            [(0.0, 0.0), (1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (1.0, 1.0)]
                .map(|(x, y)| on_ellipse(radial, place, vec2(x, y)))
                .into()
        }
        _ => Vec::new(),
    }
}

/// A point on or around an ellipse, in units of its radii and turned with it.
fn on_ellipse(radial: &Radial, place: &Placement, at: Vec2) -> [f32; 2] {
    let (sin, cos) = radial.angle.to_radians().sin_cos();
    let at = at * place.pixels(radial.radii);
    let turned = vec2(at.x * cos - at.y * sin, at.x * sin + at.y * cos);
    place.units(place.pixels(radial.center) + turned)
}

/// Handle number `i` of [`handles`] was dragged to a place.
fn drag(shape: &mut Shape, i: usize, to: [f32; 2], place: &Placement) {
    match shape {
        Shape::Linear { full, none } => match i {
            0 => {
                let by = [0, 1].map(|c| to[c] - (full[c] + none[c]) / 2.0);
                for c in 0..2 {
                    full[c] += by[c];
                    none[c] += by[c];
                }
            }
            1 => *full = to,
            _ => *none = to,
        },
        Shape::Radial(radial) => {
            let way = place.pixels(to) - place.pixels(radial.center);
            let (sin, cos) = radial.angle.to_radians().sin_cos();
            let least = place.long_side() * 0.005;
            match i {
                0 => radial.center = to,
                1 | 2 => {
                    let along = (way.x * cos + way.y * sin).abs().max(least);
                    radial.radii[0] = along / place.size[0];
                }
                3 | 4 => {
                    let along = (way.y * cos - way.x * sin).abs().max(least);
                    radial.radii[1] = along / place.size[1];
                }
                _ => {
                    let corner = place.pixels(radial.radii);
                    let angle = (way.angle() - corner.angle()).to_degrees();
                    radial.angle = (angle + 540.0).rem_euclid(360.0) - 180.0;
                }
            }
        }
        _ => {}
    }
}

fn outline(painter: &egui::Painter, place: &Placement, shape: &Shape) {
    let line = |points: Vec<Pos2>| {
        painter.line(points.clone(), Line::new(3.0, Color32::from_black_alpha(90)));
        painter.line(points, Line::new(1.0, Color32::from_white_alpha(210)));
    };
    match shape {
        Shape::Linear { full, none } => {
            let (from, to) = (place.screen(*full), place.screen(*none));
            let across = (to - from).normalized().rot90() * 4000.0;
            for at in [from, from + (to - from) / 2.0, to] {
                line(vec![at - across, at + across]);
            }
        }
        Shape::Radial(radial) => {
            let point = |i: i32| {
                let (sin, cos) = (i as f32 / 72.0 * std::f32::consts::TAU).sin_cos();
                place.screen(on_ellipse(radial, place, vec2(cos, sin)))
            };
            line((0..=72).map(point).collect());
        }
        Shape::Color(color) => {
            for [l, t, r, b] in &color.samples {
                let corners = [[*l, *t], [*r, *t], [*r, *b], [*l, *b]].map(|at| place.screen(at));
                let area = Rect::from_points(&corners);
                // Those of clicks are too small to see.
                if area.width().max(area.height()) < 14.0 {
                    let thin = Line::new(1.5, Color32::WHITE);
                    painter.circle_stroke(area.center(), 7.0, Line::new(3.5, Color32::from_black_alpha(120)));
                    painter.circle_stroke(area.center(), 7.0, thin);
                } else {
                    line(corners.into_iter().chain([corners[0]]).collect());
                }
            }
        }
        _ => {}
    }
}

pub fn handle(painter: &egui::Painter, at: Pos2, hot: bool) {
    let radius = if hot { 6.5 } else { 5.0 };
    painter.circle(at, radius, Color32::WHITE, Line::new(1.5, Color32::from_black_alpha(200)));
}

/// The keys of the mask screen.
pub fn keys(tool: &mut MaskTool, ctx: &egui::Context, masks: &mut Masks) {
    let pressed = |key| ctx.input(|i| i.key_pressed(key));
    let ctrl = system::is_ctrl(ctx.input(|i| i.modifiers));
    if pressed(Key::O) && !ctrl {
        tool.toggle_overlay();
    }
    for (key, steps) in [(Key::OpenBracket, -1.0), (Key::CloseBracket, 1.0)] {
        if pressed(key) && !ctrl {
            tool.resize_brush(steps);
        }
    }
    if system::delete_pressed(ctx) {
        tool.delete(masks);
    }
}
