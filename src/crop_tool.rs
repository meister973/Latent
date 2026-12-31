//! The crop screen: the whole photo with a frame to drag.

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};

use crate::{
    crop::{Crop, Edges, MAX_ANGLE, Perspective},
    gpu::View,
    controls::{hint, section, slider, slider_to},
};

/// How close to an edge of the frame the mouse has to be to grab it.
const REACH: f32 = 14.0;
const MARGIN: f32 = 24.0;

const RATIOS: [(&str, f32); 6] = [
    ("1:1", 1.0),
    ("5:4", 5.0 / 4.0),
    ("4:3", 4.0 / 3.0),
    ("3:2", 3.0 / 2.0),
    ("16:9", 16.0 / 9.0),
    ("2:1", 2.0),
];

pub struct CropTool {
    /// To go back to on Esc.
    before: Crop,
    /// The frame the user last made by hand. Straightening shrinks this one to fit, so moving the
    /// slider back also brings the frame back.
    base: [f32; 4],
    /// What this tool set last. Anything else came from undo or reset.
    last: Crop,
    /// Width / height, or none for a free frame.
    ratio: Option<f32>,
    grab: Option<Grab>,
    turning: Option<Turning>,
    /// What the user wants straightened. The app takes it, because that needs the pixels.
    pub ask: Option<Ask>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    This,
    /// This one, and make its upright lines parallel.
    Upright,
    /// All selected photos.
    All,
}

struct Grab {
    edges: Edges,
    from: Pos2,
    start: Crop,
}

/// The photo is being turned with the mouse, beside the frame.
struct Turning {
    /// The middle of the frame on the screen.
    around: Pos2,
    /// Where the mouse was, seen from there, and the angle of the photo then.
    from: f32,
    start: f32,
}

pub enum Done {
    Keep,
    Cancel,
}

impl CropTool {
    pub fn new(crop: Crop) -> Self {
        Self {
            before: crop,
            base: crop.rect,
            last: crop,
            ratio: None,
            grab: None,
            turning: None,
            ask: None,
        }
    }

    /// Turn and tilt the photo, like the sliders do.
    pub fn adjust(&mut self, crop: &mut Crop, angle: f32, perspective: Perspective, size: [f32; 2]) {
        if *crop != self.last {
            self.base = crop.rect;
        }
        let whole = Crop {
            rect: self.base,
            ..*crop
        };
        *crop = whole.adjusted(angle, perspective, size);
        self.last = *crop;
    }

    pub fn before(&self) -> Crop {
        self.before
    }

    /// Lay the frame on its side, or stand it up.
    pub fn turn_frame(&mut self, crop: &mut Crop, size: [f32; 2]) {
        let [w, h] = crop.output_size(size).map(|v| v as f32);
        let frame = crop.frame(size);
        let [l, t, r, b] = crop.rect;
        let (x, y) = ((l + r) / 2.0, (t + b) / 2.0);
        let half = [h / frame[0] / 2.0, w / frame[1] / 2.0];
        let turned = Crop { rect: [x - half[0], y - half[1], x + half[0], y + half[1]], ..*crop };
        *crop = if turned.fits(size) { turned } else { crop.with_ratio(h / w, size) };
        self.ratio = self.ratio.map(|r| 1.0 / r);
        (self.base, self.last) = (crop.rect, *crop);
    }

    /// Turn the photo by a quarter, and the frame with it.
    pub fn turn(&mut self, crop: &mut Crop, clockwise: bool) {
        if *crop != self.last {
            self.base = crop.rect;
        }
        self.base = Crop { rect: self.base, ..*crop }.turned(clockwise).rect;
        *crop = crop.turned(clockwise);
        self.ratio = self.ratio.map(|r| 1.0 / r);
        self.last = *crop;
    }

    /// The part of the side panel that belongs to cropping. `size` is that of the upright photo and
    /// `selected` how many photos are selected.
    pub fn panel(
        &mut self,
        ui: &mut egui::Ui,
        crop: &mut Crop,
        size: [f32; 2],
        selected: usize,
    ) {
        if *crop != self.last {
            self.base = crop.rect;
        }
        let [w, h] = crop.frame(size);
        let mut chosen = None;
        section(ui, "Shape", |_| {});
        // Four in a row, all equally wide.
        let gap = ui.spacing().item_spacing.x;
        let width = (ui.available_width() - 3.0 * gap) / 4.0;
        let all: Vec<_> = [("Free", None), ("Original", Some(w / h))]
            .into_iter()
            .chain(RATIOS.map(|(name, ratio)| (name, Some(ratio))))
            .collect();
        for line in all.chunks(4) {
            ui.horizontal(|ui| {
                for (name, ratio) in line {
                    // Stands for both ways round: 3:2 is also 2:3.
                    let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
                    let on = match (self.ratio, *ratio) {
                        (Some(now), Some(ratio)) => near(now, ratio) || near(now, 1.0 / ratio),
                        (None, None) => true,
                        _ => false,
                    };
                    let button = egui::Button::new(*name).selected(on).min_size(vec2(width, 26.0));
                    if !ui.add(button).clicked() {
                        continue;
                    }
                    let Some(ratio) = *ratio else {
                        self.ratio = None;
                        continue;
                    };
                    // Clicking the current one again turns the frame on its side.
                    let standing = if on { self.ratio.is_some_and(|r| r >= 1.0) } else { w < h };
                    let long = ratio.max(1.0 / ratio);
                    chosen = Some(if standing { 1.0 / long } else { long });
                }
            });
        }
        if let Some(ratio) = chosen {
            self.ratio = Some(ratio);
            *crop = crop.with_ratio(ratio, size);
            self.base = crop.rect;
        }

        section(ui, "Straighten", |ui| {
            if ui.button("Auto").on_hover_text("Level the photo by its lines (A)").clicked() {
                self.ask = Some(Ask::This);
            }
        });
        let mut angle = crop.angle;
        slider_to(ui, "Angle", &mut angle, -MAX_ANGLE..=MAX_ANGLE, 1, 0.0);
        if angle != crop.angle {
            self.adjust(crop, angle, crop.perspective, size);
        }
        hint(ui, "Or drag beside the frame");
        if selected > 1 {
            let button = ui.button(format!("Auto for {selected} photos"));
            let hint = "Level all selected photos. Those without clear lines stay as they are";
            if button.on_hover_text(hint).clicked() {
                self.ask = Some(Ask::All);
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let half = (ui.available_width() - gap) / 2.0;
            for (name, clockwise) in [("Turn left", false), ("Turn right", true)] {
                if ui.add(egui::Button::new(name).min_size(vec2(half, 26.0))).clicked() {
                    self.turn(crop, clockwise);
                }
            }
        });

        section(ui, "Perspective", |ui| {
            let hint = "Make walls upright and level the photo, by its lines (Shift+A)";
            if ui.button("Auto").on_hover_text(hint).clicked() {
                self.ask = Some(Ask::Upright);
            }
        });
        let mut perspective = crop.perspective;
        slider(ui, "Vertical", &mut perspective.vertical, 100.0, 0);
        slider(ui, "Horizontal", &mut perspective.horizontal, 100.0, 0);
        slider(ui, "Aspect", &mut perspective.aspect, 100.0, 0);
        if perspective != crop.perspective {
            self.adjust(crop, crop.angle, perspective, size);
        }
        self.last = *crop;
    }

    /// Back to the whole photo.
    pub fn reset(&mut self, crop: &mut Crop) {
        *crop = Crop::default();
        (self.base, self.ratio, self.last) = (crop.rect, None, *crop);
    }

    /// Handle the mouse. Returns what part of [`Crop::overview`] `canvas` shows and where the
    /// frame is on screen.
    pub fn canvas(
        &mut self,
        ui: &egui::Ui,
        canvas: Rect,
        crop: &mut Crop,
        size: [f32; 2],
    ) -> (View, Rect) {
        let response = ui.interact(canvas, ui.scope_id().with("crop"), Sense::drag());
        // Before anything else, because the frame may get smaller.
        if let (Some(Turning { around, from, start }), Some(now)) = (&self.turning, response.interact_pointer_pos()) {
            let by = ((now - *around).angle() - from).to_degrees();
            // The short way around.
            let angle = start + (by + 540.0).rem_euclid(360.0) - 180.0;
            let angle = (angle.clamp(-MAX_ANGLE, MAX_ANGLE) * 10.0).round() / 10.0;
            if angle != crop.angle {
                self.adjust(crop, angle, crop.perspective, size);
            }
        }
        let points = |[w, h]: [u32; 2]| vec2(w as f32, h as f32);
        let overview = crop.overview(size);
        let whole = points(overview.output_size(size));
        let room = (canvas.size() - Vec2::splat(2.0 * MARGIN)).max(Vec2::splat(1.0));
        let scale = (room.x / whole.x).min(room.y / whole.y);
        let [l, t, r, b] = overview.rect;
        let middle = vec2(l + r, t + b) / 2.0;
        let photo = Vec2::from(crop.frame(size)) * scale;
        let on_screen = |crop: &Crop| {
            let [l, t, r, b] = crop.rect;
            let at = |x: f32, y: f32| canvas.center() + (vec2(x, y) - middle) * photo;
            Rect::from_min_max(at(l, t), at(r, b))
        };

        let pressed = ui.input(|i| i.pointer.press_origin());
        if response.drag_started()
            && let Some(from) = pressed
        {
            self.grab = edges_at(on_screen(crop), from).map(|edges| Grab {
                edges,
                from,
                start: *crop,
            });
            if self.grab.is_none() {
                let around = on_screen(crop).center();
                self.turning = Some(Turning { around, from: (from - around).angle(), start: crop.angle });
            }
        }
        if let (Some(grab), Some(now)) = (&self.grab, response.interact_pointer_pos()) {
            let by = (now - grab.from) / photo;
            // With Shift the frame keeps the shape it has.
            let [w, h] = grab.start.output_size(size).map(|v| v as f32);
            let shape = ui.input(|i| i.modifiers.shift).then_some(w / h);
            *crop = grab.start.dragged(grab.edges, by.into(), self.ratio.or(shape), size);
            self.base = crop.rect;
            self.last = *crop;
        }
        if response.drag_stopped() {
            (self.grab, self.turning) = (None, None);
        }
        let frame = on_screen(crop);
        let under = self
            .grab
            .as_ref()
            .map(|g| g.edges)
            .or_else(|| edges_at(frame, response.hover_pos()?));
        if let Some(edges) = under {
            ui.ctx().set_cursor_icon(match edges {
                [0, 0] => CursorIcon::Move,
                [_, 0] => CursorIcon::ResizeHorizontal,
                [0, _] => CursorIcon::ResizeVertical,
                [x, y] if x == y => CursorIcon::ResizeNwSe,
                _ => CursorIcon::ResizeNeSw,
            });
        } else if self.turning.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }

        let shown = canvas.size() / (whole * scale);
        let view = View {
            min: (Vec2::splat(0.5) - shown / 2.0).into(),
            size: shown.into(),
        };
        (view, frame)
    }
}

fn edges_at(frame: Rect, at: Pos2) -> Option<Edges> {
    if !frame.expand(REACH).contains(at) {
        return None;
    }
    // On a tiny frame the middle still has to be reachable.
    let reach = REACH.min(frame.width() / 4.0).min(frame.height() / 4.0);
    let side = |low: f32, high: f32, v: f32| {
        if v < low + reach {
            -1
        } else if v > high - reach {
            1
        } else {
            0
        }
    };
    Some([
        side(frame.left(), frame.right(), at.x),
        side(frame.top(), frame.bottom(), at.y),
    ])
}

/// Darken what is cut off and draw the frame with thirds.
pub fn paint(painter: &egui::Painter, canvas: Rect, frame: Rect) {
    let shade = Color32::from_black_alpha(160);
    let (above, rest) = canvas.split_top_bottom_at_y(frame.top());
    let (rest, below) = rest.split_top_bottom_at_y(frame.bottom());
    let (left, rest) = rest.split_left_right_at_x(frame.left());
    let (_, right) = rest.split_left_right_at_x(frame.right());
    for part in [above, below, left, right] {
        painter.rect_filled(part, 0.0, shade);
    }
    let thin = Stroke::new(1.0, Color32::from_white_alpha(70));
    for third in [1.0 / 3.0, 2.0 / 3.0] {
        let x = egui::lerp(frame.x_range(), third);
        let y = egui::lerp(frame.y_range(), third);
        painter.vline(x, frame.y_range(), thin);
        painter.hline(frame.x_range(), y, thin);
    }
    let line = Stroke::new(1.0, Color32::from_white_alpha(220));
    painter.rect_stroke(frame, 0.0, line, egui::StrokeKind::Outside);
    let thick = Stroke::new(3.0, Color32::WHITE);
    let arm = 18.0f32.min(frame.width() / 3.0).min(frame.height() / 3.0);
    for (x, dx) in [(frame.left(), arm), (frame.right(), -arm)] {
        for (y, dy) in [(frame.top(), arm), (frame.bottom(), -arm)] {
            painter.line_segment([pos2(x, y), pos2(x + dx, y)], thick);
            painter.line_segment([pos2(x, y), pos2(x, y + dy)], thick);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    const SIZE: [f32; 2] = [600.0, 400.0];

    /// Drag the mouse over a 1000 x 800 canvas.
    fn drag(tool: &mut CropTool, crop: &mut Crop, from: impl Fn(Rect) -> Pos2, by: Vec2) -> Rect {
        let ctx = egui::Context::default();
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let mut time = 0.0;
        let mut frame = Rect::NOTHING;
        let mut run = |events: Vec<Event>| {
            time += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(canvas),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| frame = tool.canvas(ui, canvas, crop, SIZE).1);
            frame
        };
        let start = from(run(vec![]));
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        run(vec![Event::PointerMoved(start)]);
        run(vec![button(start, true)]);
        for step in 1..=5 {
            run(vec![Event::PointerMoved(start + by * step as f32 / 5.0)]);
        }
        run(vec![button(start + by, false)]);
        run(vec![])
    }

    #[test]
    fn a_corner_follows_the_mouse() {
        let mut crop = Crop::default();
        let mut tool = CropTool::new(crop);
        let corner = |frame: Rect| frame.right_bottom();
        let frame = drag(&mut tool, &mut crop, corner, vec2(-238.0, -100.0));
        // The photo is shown 952 points wide.
        assert!((crop.rect[2] - 0.75).abs() < 0.005, "{crop:?}");
        assert!(crop.rect[3] < 0.9 && crop.rect[0] == 0.0);
        assert!((frame.width() - 714.0).abs() < 3.0, "{frame:?}");
    }

    #[test]
    fn straightening_twice_starts_from_the_same_frame() {
        let mut crop = Crop::default().with_ratio(1.0, SIZE);
        let square = crop;
        let mut tool = CropTool::new(crop);
        tool.adjust(&mut crop, 7.0, Default::default(), SIZE);
        assert!(crop.fits(SIZE) && crop.rect != square.rect);
        let [w, h] = crop.output_size(SIZE);
        assert!(w.abs_diff(h) <= 1, "{w} {h}");
        tool.adjust(&mut crop, 0.0, Default::default(), SIZE);
        assert_eq!(crop, square);
    }

    /// Click the button with this text in the side panel. False if there is none.
    fn press(tool: &mut CropTool, selected: usize, text: &str) -> bool {
        let ctx = egui::Context::default();
        let mut crop = Crop::default();
        let mut run = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(270.0, 600.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                tool.panel(ui, &mut crop, SIZE, selected);
            })
        };
        run(vec![]);
        let place = run(vec![]).shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect()),
            _ => None,
        });
        let Some(pos) = place.map(|r| r.center()) else {
            return false;
        };
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        run(vec![Event::PointerMoved(pos)]);
        run(vec![button(true)]);
        run(vec![button(false)]);
        true
    }

    #[test]
    fn the_auto_buttons_ask_for_one_or_all_photos() {
        let mut tool = CropTool::new(Crop::default());
        assert!(press(&mut tool, 1, "Auto"));
        assert_eq!(tool.ask.take(), Some(Ask::This));
        assert!(!press(&mut tool, 1, "Auto for 1 photos"));
        assert!(press(&mut tool, 4, "Auto for 4 photos"));
        assert_eq!(tool.ask, Some(Ask::All));
    }

    #[test]
    fn dragging_inside_moves_the_frame_without_resizing_it() {
        let mut crop = Crop {
            rect: [0.0, 0.0, 0.5, 0.5],
            ..Default::default()
        };
        let mut tool = CropTool::new(crop);
        drag(
            &mut tool,
            &mut crop,
            |frame| frame.center(),
            vec2(2000.0, 0.0),
        );
        let expected = [0.5, 0.0, 1.0, 0.5];
        let close = crop
            .rect
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(close, "{crop:?}");
    }
}
