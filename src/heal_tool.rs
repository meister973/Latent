//! The healing screen: click or paint over what should go away.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CursorIcon, Key, PointerButton, Pos2, Rect, Sense, Stroke as Line, Vec2, vec2,
};

use crate::{
    controls::{hint, section, segments, slider_to},
    heal::{MAX_SPOTS, NEWEST, Repair, Spot, Spots},
    healing::Healed,
    mask_tool::{HAND_HINT, HANDLE, Placement, SPACING, handle},
    system,
    theme::ACCENT,
};

const MIN_RADIUS: f32 = 0.001;
const MAX_RADIUS: f32 = 0.2;

const REPAIRS: [(Repair, &str, &str); 3] = [
    (Repair::Remove, "Remove", "Puts something together from the surroundings"),
    (Repair::Heal, "Heal", "Copies another place, in the light and color of this one"),
    (Repair::Clone, "Clone", "Copies another place exactly as it is"),
];

pub struct HealTool {
    /// What the next spot will be like. Its dabs are what is being painted right now.
    next: Spot,
    /// The spot that is being changed. It may be gone after undo.
    selected: Option<usize>,
    /// Mark all spots on the photo.
    marks: bool,
}

impl HealTool {
    pub fn new() -> Self {
        let next = Spot { radius: 0.012, ..Default::default() };
        Self { next, selected: None, marks: true }
    }

    /// For another photo, with the same brush.
    pub fn for_next(self) -> Self {
        Self { next: Spot { dabs: Arc::default(), ..self.next }, selected: None, marks: self.marks }
    }

    /// Stop what is going on. Returns false if there is nothing to stop.
    pub fn cancel(&mut self) -> bool {
        self.selected.take().is_some()
    }

    pub fn shows_marks(&self) -> bool {
        self.marks
    }

    pub fn toggle_marks(&mut self) {
        self.marks = !self.marks;
    }

    pub fn delete(&mut self, spots: &mut Spots) {
        if let Some(i) = self.selected.take().filter(|i| *i < spots.len()) {
            spots.edit().remove(i);
        }
    }

    pub fn resize(&mut self, steps: f32, spots: &mut Spots) {
        self.change(spots, |spot| {
            spot.radius = (spot.radius * 1.2f32.powf(steps)).clamp(MIN_RADIUS, MAX_RADIUS);
        });
    }

    /// Changes the selected spot, and in any case what the next one will be like.
    fn change(&mut self, spots: &mut Spots, change: impl Fn(&mut Spot)) {
        change(&mut self.next);
        if let Some(spot) = self.selected.and_then(|i| spots.get(i)) {
            let mut changed = spot.clone();
            change(&mut changed);
            if changed != *spot {
                spots.edit()[self.selected.unwrap_or_default()] = changed;
            }
        }
    }

    /// The part of the side panel that belongs to healing.
    pub fn panel(&mut self, ui: &mut egui::Ui, spots: &mut Spots, healed: &Healed, busy: bool) {
        self.selected = self.selected.filter(|i| *i < spots.len());
        let shown = self.selected.map_or(&self.next, |i| &spots[i]).clone();
        ui.add_space(8.0);
        let chosen = REPAIRS.iter().position(|(repair, ..)| *repair == shown.repair);
        if let Some(i) = segments(ui, &REPAIRS.map(|(_, name, _)| name), chosen) {
            self.change(spots, |spot| spot.repair = REPAIRS[i].0);
        }
        ui.add_space(4.0);
        hint(ui, chosen.map_or("", |i| REPAIRS[i].2));
        hint(ui, "Click a spot, or paint over something larger.");
        hint(ui, HAND_HINT);

        section(ui, if self.selected.is_some() { "This spot" } else { "Brush" }, |_| {});
        let mut size = shown.radius * 100.0;
        slider_to(ui, "Size", &mut size, MIN_RADIUS * 100.0..=MAX_RADIUS * 100.0, 1, 1.2);
        if size != shown.radius * 100.0 {
            self.change(spots, |spot| spot.radius = size / 100.0);
        }
        if shown.repair != Repair::Remove {
            let mut feather = shown.feather;
            slider_to(ui, "Feather", &mut feather, 0.0..=100.0, 0, 50.0);
            if feather != shown.feather {
                self.change(spots, |spot| spot.feather = feather);
            }
        }
        let mut opacity = shown.opacity;
        slider_to(ui, "Opacity", &mut opacity, 0.0..=100.0, 0, 100.0);
        if opacity != shown.opacity {
            self.change(spots, |spot| spot.opacity = opacity);
        }
        if let Some(i) = self.selected {
            ui.horizontal(|ui| {
                let hint = "Look for something else to put there";
                match shown.repair {
                    Repair::Remove => {
                        if ui.button("Try again").on_hover_text(hint).clicked() {
                            spots.edit()[i].variant = shown.variant.wrapping_add(1);
                        }
                    }
                    _ => {
                        let button = egui::Button::new("Find a place");
                        let hint = "Look for the best place to copy from";
                        if ui.add_enabled(shown.source.is_some(), button).on_hover_text(hint).clicked() {
                            spots.edit()[i].source = None;
                        }
                    }
                }
                if ui.button("Delete").on_hover_text("Delete this spot (Delete)").clicked() {
                    self.delete(spots);
                }
            });
            if shown.repair != Repair::Remove {
                hint(ui, "Drag the second circle to copy from somewhere else");
            }
        }

        section(ui, "Spots", |ui| {
            ui.checkbox(&mut self.marks, "Show").on_hover_text("Mark them on the photo (O)");
        });
        ui.horizontal(|ui| {
            match spots.len() {
                0 => ui.weak("None yet"),
                1 => ui.label("1 spot"),
                n => ui.label(format!("{n} spots")),
            };
            if busy {
                ui.spinner();
            }
        });
        if !busy && healed.failed > 0 {
            hint(ui, "There isn't enough around some of them to copy from. Try a smaller size");
        }
    }

    /// Handle the mouse and draw the spots. Goes on top of the photo.
    pub fn canvas(&mut self, ui: &egui::Ui, place: Placement, spots: &mut Spots, healed: &Healed) {
        self.selected = self.selected.filter(|i| *i < spots.len());
        let painter = ui.painter().with_clip_rect(place.canvas);
        let id = ui.scope_id().with("heal canvas");
        let sense = if place.hand { Sense::hover() } else { Sense::click_and_drag() };
        let response = ui.interact(place.canvas, id, sense);
        self.paint(ui, &response, &place, spots);
        if !self.next.dabs.is_empty() {
            cover(&painter, &place, &self.next, Color32::from_white_alpha(70));
            return;
        }

        let pointer = response.hover_pos().filter(|_| !place.hand);
        if let Some(at) = pointer {
            let near = if self.marks { mark_at(spots, &place, at) } else { None };
            if near.is_some() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            } else {
                ui.ctx().set_cursor_icon(CursorIcon::None);
                circle(&painter, at, place.points(self.next.radius).max(1.0));
            }
        }
        if self.marks {
            for (i, spot) in spots.iter().enumerate().filter(|(i, _)| Some(*i) != self.selected) {
                let at = place.screen(middle(spot));
                if place.canvas.contains(at) {
                    let hot = pointer.is_some_and(|p| mark_at(spots, &place, p) == Some(i));
                    let color = if hot { Color32::WHITE } else { Color32::from_white_alpha(190) };
                    painter.circle(at, 5.0, color, Line::new(1.5, Color32::from_black_alpha(200)));
                }
            }
        }
        let Some(i) = self.selected else { return };
        let spot = &spots[i];
        outline(&painter, &place, spot, [0.0; 2]);
        if spot.repair == Repair::Remove {
            return;
        }
        // Where it comes from. Found by itself unless the user has chosen it.
        let found = healed.spots.iter().zip(&healed.sources).find(|(done, _)| *done == spot);
        let Some(by) = spot.source.or(found.and_then(|(_, source)| *source)) else { return };
        outline(&painter, &place, spot, by);
        let [here, there] = [[0.0; 2], by].map(|by| place.screen(moved(middle(spot), by)));
        painter.arrow(there, (here - there) * 0.9, Line::new(1.5, ACCENT));
        let area = Rect::from_center_size(there, Vec2::splat(HANDLE.max(place.points(spot.radius) * 1.4)));
        let id = ui.scope_id().with(("heal source", i));
        let sense = if place.hand { Sense::hover() } else { Sense::drag() };
        let handle_response = ui.interact(area.intersect(place.canvas), id, sense);
        let hot = !place.hand && handle_response.hovered() || handle_response.dragged();
        if hot {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        handle(&painter, there, hot);
        if handle_response.dragged() && handle_response.drag_delta() != Vec2::ZERO {
            let to = place.photo(there + handle_response.drag_delta());
            let from = middle(spot);
            let by = [0, 1].map(|c| (to[c] - from[c]).clamp(-1.0, 1.0));
            spots.edit()[i].source = Some(by);
        }
    }

    /// Paint a new spot or select one.
    fn paint(&mut self, ui: &egui::Ui, response: &egui::Response, place: &Placement, spots: &mut Spots) {
        let is_down = response.is_pointer_button_down_on()
            && ui.input(|i| i.pointer.button_down(PointerButton::Primary));
        let Some(pointer) = response.interact_pointer_pos().filter(|_| is_down) else {
            if !self.next.dabs.is_empty() {
                let new = Spot { source: None, variant: 0, method: NEWEST, ..self.next.clone() };
                self.next.dabs = Arc::default();
                if spots.len() < MAX_SPOTS {
                    spots.edit().push(new);
                    self.selected = Some(spots.len() - 1);
                }
            }
            return;
        };
        if self.next.dabs.is_empty() {
            let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(pointer);
            if ui.input(|i| i.pointer.primary_pressed()) {
                if let Some(i) = mark_at(spots, place, from).filter(|_| self.marks) {
                    self.select(i, spots);
                    return;
                }
                self.selected = None;
                self.next.dabs = Arc::new(vec![place.photo(from)]);
            } else {
                return; // the press selected something
            }
        }
        // The mouse moves more often than the screen changes.
        let moves: Vec<Pos2> = ui.input(|i| {
            let at = |event: &egui::Event| match event {
                egui::Event::PointerMoved(at) => Some(*at),
                _ => None,
            };
            i.events.iter().filter_map(at).collect()
        });
        let step = (self.next.radius * place.long_side() * SPACING).max(0.5);
        let dabs = Arc::make_mut(&mut self.next.dabs);
        for to in moves.into_iter().chain([pointer]).map(|at| place.pixels(place.photo(at))) {
            let mut last = place.pixels(dabs[dabs.len() - 1]);
            let way = to - last;
            for _ in 0..(way.length() / step) as usize {
                last += way.normalized() * step;
                dabs.push(place.units(last));
            }
        }
    }

    fn select(&mut self, i: usize, spots: &Spots) {
        self.selected = Some(i);
        let Spot { repair, radius, feather, opacity, .. } = spots[i];
        self.next = Spot { repair, radius, feather, opacity, ..Default::default() };
    }
}

fn moved(at: [f32; 2], by: [f32; 2]) -> [f32; 2] {
    [at[0] + by[0], at[1] + by[1]]
}

/// The dab in the middle, so that it is on the spot and not between its ends.
fn middle(spot: &Spot) -> [f32; 2] {
    spot.dabs.get(spot.dabs.len() / 2).copied().unwrap_or([0.5; 2])
}

/// The spot whose mark is at a place on the screen. The latest is on top.
fn mark_at(spots: &Spots, place: &Placement, at: Pos2) -> Option<usize> {
    spots.iter().rposition(|spot| place.screen(middle(spot)).distance(at) < HANDLE / 2.0)
}

fn circle(painter: &egui::Painter, at: Pos2, radius: f32) {
    painter.circle_stroke(at, radius + 1.0, Line::new(1.0, Color32::from_black_alpha(160)));
    painter.circle_stroke(at, radius, Line::new(1.0, Color32::WHITE));
}

/// Fills a spot with a color.
fn cover(painter: &egui::Painter, place: &Placement, spot: &Spot, color: Color32) {
    let radius = place.points(spot.radius).max(1.0);
    let points: Vec<Pos2> = spot.dabs.iter().map(|at| place.screen(*at)).collect();
    if let [at] = *points {
        painter.circle(at, radius, color, Line::new(1.0, Color32::WHITE));
        return;
    }
    painter.add(egui::Shape::line(points.clone(), Line::new(radius * 2.0, color)));
    for end in [points.first(), points.last()].into_iter().flatten() {
        circle(painter, *end, radius);
    }
}

/// The edge of a spot, or of the place it is copied from.
fn outline(painter: &egui::Painter, place: &Placement, spot: &Spot, by: [f32; 2]) {
    let radius = place.points(spot.radius).max(1.0);
    let points: Vec<Pos2> = spot.dabs.iter().map(|at| place.screen(moved(*at, by))).collect();
    if let [at] = *points {
        return circle(painter, at, radius);
    }
    // One line on each side, as far as it isn't inside of another part of the spot.
    let inside = |at: Pos2| points.iter().any(|dab| dab.distance(at) < radius * 0.97);
    for i in 0..points.len() {
        let (a, b) = (points[i.saturating_sub(1)], points[(i + 1).min(points.len() - 1)]);
        let way = (b - a).normalized();
        let angles: &[f32] = match i {
            0 => &[90.0, 120.0, 150.0, 180.0, 210.0, 240.0, 270.0],
            _ if i + 1 == points.len() => &[-90.0, -60.0, -30.0, 0.0, 30.0, 60.0, 90.0],
            _ => &[-90.0, 90.0],
        };
        for angle in angles {
            let (sin, cos) = angle.to_radians().sin_cos();
            let out = vec2(way.x * cos - way.y * sin, way.x * sin + way.y * cos);
            let at = points[i] + out * radius;
            if !inside(at) {
                painter.circle_filled(at, 1.8, Color32::from_black_alpha(120));
                painter.circle_filled(at, 1.0, Color32::WHITE);
            }
        }
    }
}

/// The keys of the healing screen.
pub fn keys(tool: &mut HealTool, ctx: &egui::Context, spots: &mut Spots) {
    let pressed = |key| ctx.input(|i| i.key_pressed(key));
    let ctrl = system::is_ctrl(ctx.input(|i| i.modifiers));
    if pressed(Key::O) && !ctrl {
        tool.toggle_marks();
    }
    for (key, steps) in [(Key::OpenBracket, -1.0), (Key::CloseBracket, 1.0)] {
        if pressed(key) && !ctrl {
            tool.resize(steps, spots);
        }
    }
    if system::delete_pressed(ctx) {
        tool.delete(spots);
    }
}
