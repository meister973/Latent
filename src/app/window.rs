//! What the window was like the last time: where it was, how large, and what it showed.

use super::*;
use crate::preferences::Place;

/// How large the window is at first, in points. Asked before there is one.
pub fn window_size() -> [f32; 2] {
    Kept::load().get().window.size
}

/// Put it where it was, unless that monitor is gone.
pub(super) fn put_back(cc: &eframe::CreationContext<'_>, place: &Place) {
    let Some(window) = cc.winit_window() else { return };
    let monitors: Vec<[i32; 4]> = window
        .available_monitors()
        .map(|monitor| {
            let (at, size) = (monitor.position(), monitor.size());
            [at.x, at.y, at.x + size.width as i32, at.y + size.height as i32]
        })
        .collect();
    let width = window.outer_size().width as i32;
    let at = place.at.filter(|at| can_be_reached(*at, width, &monitors));
    if let (Some(at), Ok(mut to)) = (at, window.outer_position()) {
        [to.x, to.y] = at;
        window.set_outer_position(to);
    }
    if place.maximized {
        cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
    }
}

/// Whether enough of its title is on one of the monitors to take hold of it. All in pixels, the monitors
/// as left, top, right and bottom.
fn can_be_reached([left, top]: [i32; 2], width: i32, monitors: &[[i32; 4]]) -> bool {
    const HOLD: i32 = 120;
    monitors.iter().any(|monitor| {
        let shown = (left + width).min(monitor[2]) - left.max(monitor[0]);
        // Windows has a few pixels that can't be seen around each window.
        shown >= HOLD && (monitor[1] - 10..monitor[3] - 40).contains(&top)
    })
}

impl App {
    /// Everything that is remembered between starts.
    pub(super) fn restore(&mut self, ctx: &egui::Context, kept: Kept) {
        self.kept = kept;
        let kept = self.kept.get().clone();
        (self.options, self.match_monitor, self.parts) = (kept.export, kept.match_monitor, kept.paste);
        (self.exports, self.export_folder) = (kept.exports, kept.export_folder);
        self.together = kept.together;
        (self.collection.order, self.sorting.order) = (kept.order, kept.folder_order);
        self.copying.card.options = kept.card;
        self.folders = kept.folders; // also those on a disk that isn't connected now
        (self.place, self.prefers_grid) = (kept.window, kept.grid);
        self.strip.grid_size = kept.grid_size;
        self.strip.set_filter(kept.filter);
        self.sections = kept.sections.clone();
        controls::set_sections(ctx, kept.sections);
    }

    /// Show what the program was started for, or the library the way it was shown the last time.
    pub(super) fn start(&mut self, ctx: &egui::Context, file: Option<PathBuf>) {
        let prefers_grid = self.prefers_grid;
        match file {
            Some(file) => self.open(ctx, file),
            None if self.collection.is_used() => {
                self.show_library(ctx);
                if prefers_grid == Some(false) {
                    self.grid = false;
                    self.update_library(ctx);
                    // An empty library can only be seen there.
                    self.grid = self.document.is_none();
                }
            }
            None => self.grid = prefers_grid == Some(true),
        }
        // Nobody has chosen anything yet.
        self.prefers_grid = prefers_grid;
    }

    /// Notice where the window is. It keeps the last place that wasn't the whole screen, to go back to.
    pub(super) fn update_place(&mut self, ctx: &egui::Context) {
        let window = ctx.input(|i| i.viewport().clone());
        if self.screenshot.is_some() || self.full_screen || window.fullscreen == Some(true) || window.minimized == Some(true) {
            return;
        }
        // Macs only say so at the start.
        self.place.maximized = window.maximized == Some(true) && !system::MAC;
        if self.place.maximized {
            return;
        }
        if let (Some(outer), Some(inner)) = (window.outer_rect, window.inner_rect) {
            let at = outer.min * ctx.pixels_per_point();
            self.place.at = Some([at.x.round() as i32, at.y.round() as i32]);
            self.place.size = inner.size().round().into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_only_goes_back_to_a_monitor_that_is_there() {
        let (main, left) = ([0, 0, 1920, 1080], [-2560, -300, 0, 1140]);
        let both = [main, left];
        for (at, alone, together) in [
            ([100, 100], true, true),
            ([-7, 0], true, true),
            ([-1500, -200], false, true),
            // Only a narrow strip of it, or without its title.
            ([1850, 100], false, false),
            ([100, 1060], false, false),
            ([100, -200], false, false),
            ([5000, 100], false, false),
        ] {
            assert_eq!(can_be_reached(at, 1000, &[main]), alone, "{at:?}");
            assert_eq!(can_be_reached(at, 1000, &both), together, "{at:?}");
        }
        assert!(!can_be_reached([0, 0], 1000, &[]));
    }
}
