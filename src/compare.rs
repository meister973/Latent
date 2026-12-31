//! Two photos next to each other, to find the better one: the left one stays while the user goes
//! through the others on the right. Both show the same part.

use std::{path::PathBuf, sync::Arc};

use eframe::egui::{self, Align2, Color32, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use crate::{
    filmstrip::{self, MARK_WIDTH},
    gpu::GpuImage,
    library::{Change, Mark},
    theme::{self, ACCENT, BRIGHT},
};

const HEIGHT: f32 = 30.0;
const KEEP_WIDTH: f32 = 104.0;

/// The photo that stays on the left.
pub struct Pinned {
    pub path: PathBuf,
    pub name: String,
    pub image: Arc<GpuImage>,
    /// Like those of the open photo.
    pub zoom: Option<f32>,
    pub center: Vec2,
    /// The number of the open photo that took these over.
    pub led: u64,
}

impl Pinned {
    /// How much larger a pixel of `other` has to be for both photos to be equally large, even if one
    /// of them is only a preview or from another camera.
    pub fn scale(&self, other: &GpuImage) -> f32 {
        let long = |image: &GpuImage| image.size().into_iter().fold(1.0, f32::max);
        long(&self.image) / long(other)
    }
}

/// What was clicked above one of the photos.
#[derive(Debug, PartialEq)]
pub enum Click {
    Mark(Change),
    /// Put the photo on the right in the place of the other one.
    Keep,
}

/// The name and the stars above a photo.
pub fn label(ui: &mut Ui, half: Rect, name: &str, mark: Mark, is_open: bool) -> Option<Click> {
    let inner = half.shrink(12.0);
    // In a small window only the key is left for it.
    let has_keep = is_open && inner.width() > MARK_WIDTH + KEEP_WIDTH + 100.0;
    let room = inner.width() - MARK_WIDTH - 40.0 - if has_keep { KEEP_WIDTH + 8.0 } else { 0.0 };
    let mut text = egui::text::LayoutJob::simple_singleline(name.to_owned(), theme::strong(13.0), BRIGHT);
    text.wrap = egui::text::TextWrapping::truncate_at_width(room.max(20.0));
    let text = ui.painter().layout_job(text);
    let mut width = text.size().x + MARK_WIDTH + 36.0;
    if has_keep {
        width += KEEP_WIDTH + 8.0;
    }
    let plate = Rect::from_min_size(inner.min, vec2(width, HEIGHT));
    // Otherwise a click between the stars would go to the photo below.
    ui.interact(plate, ui.scope_id().with(("plate", is_open)), Sense::click_and_drag());
    let edge = Stroke::new(1.0, if is_open { ACCENT } else { theme::EDGE });
    ui.painter().rect(plate, theme::RADIUS, Color32::from_black_alpha(190), edge, StrokeKind::Inside);
    ui.painter().galley(plate.left_center() + vec2(12.0, -text.size().y / 2.0), text.clone(), BRIGHT);
    let marks = Rect::from_min_size(
        pos2(plate.left() + text.size().x + 24.0, plate.top() + 6.0),
        vec2(MARK_WIDTH, HEIGHT - 12.0),
    );
    let mut clicked = ui
        .push_id(("compared", is_open), |ui| filmstrip::show_mark(ui, marks, mark))
        .inner
        .map(Click::Mark);
    if has_keep {
        let place = Rect::from_min_size(pos2(marks.right() + 8.0, plate.top() + 4.0), vec2(KEEP_WIDTH, HEIGHT - 8.0));
        let keep = ui.put(place, egui::Button::new("Keep this one"));
        if keep.on_hover_text("Put it on the left and go on with the next photo (K)").clicked() {
            clicked = Some(Click::Keep);
        }
    }
    clicked
}

/// Where the photo on the right isn't there yet.
pub fn wait(ui: &Ui, half: Rect) {
    ui.painter().text(half.center(), Align2::CENTER_CENTER, "Opening…", theme::font(13.0), theme::MUTED);
}
