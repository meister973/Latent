//! The symbols of the interface, drawn with lines: the fonts have none of these, and lines are sharp
//! at every size.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2, epaint::StrokeKind, vec2};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Icon {
    Edit,
    Crop,
    Heal,
    Masks,
    Presets,
    Undo,
    Redo,
    /// The photo without adjustments.
    Before,
    /// Both next to each other.
    Split,
    /// Points down when something is open and right when it isn't.
    Open,
    Closed,
    Check,
    Reset,
    Pick,
    Folder,
    /// All photos.
    Grid,
    Plus,
    /// In which order things are.
    Sort,
    /// Of a camera.
    Card,
    /// A menu for this one thing.
    More,
}

/// Draws it around the middle of `area`, 18 points large.
pub fn paint(painter: &Painter, area: Rect, icon: Icon, color: Color32) {
    let middle = area.center();
    let at = |x: f32, y: f32| middle + vec2(x, y);
    let pen = Stroke::new(1.5, color);
    let line = |points: &[Pos2]| _ = painter.line(points.to_vec(), pen);
    let arc = |middle: Pos2, radius: f32, from: f32, to: f32| {
        let point = |i| middle + Vec2::angled(from + (to - from) * i as f32 / 20.0) * radius;
        (0..=20).map(point).collect::<Vec<_>>()
    };
    let solid = |points: Vec<Pos2>| _ = painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
    match icon {
        Icon::Edit => {
            for (y, knob) in [(-5.0, 3.0), (0.0, -3.0), (5.0, 1.5)] {
                line(&[at(-7.5, y), at(knob - 2.2, y)]);
                line(&[at(knob + 2.2, y), at(7.5, y)]);
                painter.circle_stroke(at(knob, y), 2.0, pen);
            }
        }
        Icon::Crop => {
            line(&[at(-4.5, -8.0), at(-4.5, 4.5), at(8.0, 4.5)]);
            line(&[at(-8.0, -4.5), at(4.5, -4.5), at(4.5, 8.0)]);
        }
        Icon::Heal => {
            // A plaster.
            let (along, across) = (Vec2::angled(-PI / 4.0), Vec2::angled(PI / 4.0));
            let mut points = arc(middle + along * 4.5, 3.7, -PI / 4.0 - FRAC_PI_2, PI / 4.0);
            points.extend(arc(middle - along * 4.5, 3.7, PI / 4.0, PI / 4.0 + PI));
            painter.add(Shape::closed_line(points, pen));
            for side in [-2.3, 2.3] {
                line(&[middle + along * side - across * 3.7, middle + along * side + across * 3.7]);
            }
        }
        Icon::Masks => {
            painter.circle_stroke(middle, 7.0, pen);
            solid(arc(middle, 7.0, -FRAC_PI_2, FRAC_PI_2));
        }
        Icon::Presets => {
            for turn in 0..3 {
                let away = Vec2::angled(turn as f32 / 3.0 * TAU - FRAC_PI_2) * 3.4;
                painter.circle_stroke(middle + vec2(0.0, 0.8) + away, 4.4, pen);
            }
        }
        Icon::Undo | Icon::Redo => {
            let way = if icon == Icon::Undo { 1.0 } else { -1.0 };
            let turn = |points: Vec<Pos2>| {
                let mirrored = points.into_iter().map(|p| at((p.x - middle.x) * way, p.y - middle.y));
                line(&mirrored.collect::<Vec<_>>());
            };
            let mut hook = vec![at(-6.0, -2.5)];
            hook.extend(arc(at(2.0, 1.5), 4.0, -FRAC_PI_2, FRAC_PI_2));
            hook.push(at(-3.0, 5.5));
            turn(hook);
            turn(vec![at(-2.5, -6.0), at(-6.0, -2.5), at(-2.5, 1.0)]);
        }
        Icon::Before => {
            let mut lid = arc(at(0.0, 5.0), 9.4, -PI * 0.82, -PI * 0.18);
            lid.extend(arc(at(0.0, -5.0), 9.4, PI * 0.18, PI * 0.82));
            painter.add(Shape::closed_line(lid, pen));
            painter.circle_filled(middle, 2.4, color);
        }
        Icon::Split => {
            let frame = Rect::from_center_size(middle, vec2(15.0, 12.0));
            painter.rect_stroke(frame, 1.5, pen, StrokeKind::Middle);
            painter.rect_filled(frame.with_max_x(middle.x), 1.5, color);
        }
        Icon::Open => line(&[at(-3.5, -1.8), at(0.0, 1.8), at(3.5, -1.8)]),
        Icon::Closed => line(&[at(-1.8, -3.5), at(1.8, 0.0), at(-1.8, 3.5)]),
        Icon::Check => line(&[at(-4.0, 0.2), at(-1.2, 3.0), at(4.0, -3.0)]),
        Icon::Reset => {
            let circle = arc(middle, 4.8, -PI * 0.75, PI * 0.95);
            line(&circle);
            let end = circle[0];
            line(&[end + vec2(-0.6, -3.6), end, end + vec2(3.6, 0.2)]);
        }
        Icon::Pick => {
            // A pipette.
            line(&[at(-6.5, 6.5), at(-5.5, 3.0), at(1.0, -3.5), at(3.5, -1.0), at(-3.0, 5.5), at(-6.5, 6.5)]);
            line(&[at(-0.5, -5.0), at(5.0, 0.5)]);
            line(&[at(3.0, -2.5), at(5.8, -5.3)]);
        }
        Icon::Grid => {
            for (x, y) in [(-4.0, -3.6), (4.0, -3.6), (-4.0, 3.6), (4.0, 3.6)] {
                let part = Rect::from_center_size(at(x, y), vec2(6.0, 5.2));
                painter.rect_stroke(part, 1.0, pen, StrokeKind::Middle);
            }
        }
        Icon::Plus => {
            line(&[at(-4.5, 0.0), at(4.5, 0.0)]);
            line(&[at(0.0, -4.5), at(0.0, 4.5)]);
        }
        Icon::Sort => {
            for (y, width) in [(-4.0, 6.5), (0.0, 4.5), (4.0, 2.5)] {
                line(&[at(-6.5, y), at(-6.5 + 2.0 * width, y)]);
            }
        }
        Icon::Card => {
            let edge = [(-5.5, 7.5), (-5.5, -7.5), (2.0, -7.5), (5.5, -4.0), (5.5, 7.5)];
            painter.add(Shape::closed_line(edge.map(|(x, y)| at(x, y)).to_vec(), pen));
            for x in [-2.5, 0.5] {
                line(&[at(x, -5.0), at(x, -2.0)]);
            }
        }
        Icon::More => {
            for x in [-5.0, 0.0, 5.0] {
                painter.circle_filled(at(x, 0.0), 1.4, color);
            }
        }
        Icon::Folder => {
            let edge = [(-7.0, 5.5), (-7.0, -5.0), (-2.0, -5.0), (0.0, -2.8), (7.0, -2.8), (7.0, 5.5)];
            painter.add(Shape::closed_line(edge.map(|(x, y)| at(x, y)).to_vec(), pen));
        }
    }
}

/// Latent's own sign: four discs with a corner missing. The eye sees a frame between them that nobody drew, an
/// image that is there before it is visible. It is drawn into the largest square in the middle of `area`.
pub fn mark(painter: &Painter, area: Rect) {
    let side = area.width().min(area.height());
    // As in `tools/make-icon.py`: the discs reach the edges of the square.
    let (apart, radius) = (side * 0.2766, side * 0.2234);
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let center = area.center() + vec2(x, y) * apart;
        let arc = |from: f32, to: f32, toward: Vec2| {
            (0..=24).map(move |i| {
                let (sin, cos) = (from + (to - from) * i as f32 / 24.0).to_radians().sin_cos();
                center + vec2(toward.x * cos, toward.y * sin) * radius
            })
        };
        // A disc without a quarter isn't convex, so it is two pieces: the outer half, and the quarter above or below
        // the missing one. That one reaches a little into the half, or a thin line would show between them.
        let half: Vec<Pos2> = arc(-90.0, 90.0, vec2(x, 1.0)).collect();
        let quarter: Vec<Pos2> = std::iter::once(center).chain(arc(0.0, 100.0, vec2(-x, y))).collect();
        for piece in [half, quarter] {
            painter.add(Shape::convex_polygon(piece, crate::theme::ACCENT, Stroke::NONE));
        }
    }
}
