//! What the panels are made of. Every screen uses the same sliders, headers and buttons.

use std::{collections::BTreeMap, ops::RangeInclusive, time::Duration};

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, Layout, Rect, Response, Sense, Stroke, Ui, UiBuilder,
    emath::smart_aim, epaint::StrokeKind, pos2, vec2,
};

use crate::{
    icons::{self, Icon},
    look::KELVIN,
    system,
    theme::{self, ACCENT, BRIGHT, BUTTON, CHOSEN, FAINT, HOVER, LINE, MUTED, ON_ACCENT, SUNKEN, TEXT},
};

/// Of the side panel.
pub const WIDTH: f32 = 304.0;
/// Between its edges and what is in it.
pub const PADDING: f32 = 14.0;
const LABEL_WIDTH: f32 = 92.0;
const VALUE_WIDTH: f32 = 46.0;
const ROW: f32 = 24.0;
const KNOB: f32 = 6.0;

pub const TEMPERATURE: [Color32; 3] =
    [Color32::from_rgb(72, 122, 214), Color32::from_gray(150), Color32::from_rgb(232, 186, 62)];
pub const TINT: [Color32; 3] =
    [Color32::from_rgb(84, 176, 92), Color32::from_gray(150), Color32::from_rgb(206, 88, 190)];
/// From gray to all colors.
pub const COLORFUL: [Color32; 7] = [
    Color32::from_gray(110),
    Color32::from_gray(118),
    Color32::from_rgb(112, 128, 158),
    Color32::from_rgb(88, 158, 164),
    Color32::from_rgb(116, 184, 92),
    Color32::from_rgb(226, 178, 58),
    Color32::from_rgb(224, 78, 66),
];

/// All hues, from one end of the circle to the other.
pub const HUES: [Color32; 7] = [
    Color32::from_rgb(84, 176, 184),
    Color32::from_rgb(92, 124, 214),
    Color32::from_rgb(190, 96, 196),
    Color32::from_rgb(214, 88, 78),
    Color32::from_rgb(214, 176, 66),
    Color32::from_rgb(96, 180, 88),
    Color32::from_rgb(84, 176, 184),
];

/// The name of a setting, always in a column of the same width.
pub fn label(ui: &mut Ui, text: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(LABEL_WIDTH, ROW), Sense::click());
    let color = if ui.is_enabled() && response.hovered() { BRIGHT } else { TEXT };
    let left = pos2(rect.left(), rect.center().y);
    ui.painter().text(left, Align2::LEFT_CENTER, text, theme::font(13.0), color);
    response
}

/// From `-limit` to `limit`, with 0 as usual.
pub fn slider(ui: &mut Ui, text: &str, value: &mut f32, limit: f32, decimals: usize) {
    slider_to(ui, text, value, -limit..=limit, decimals, 0.0);
}

/// `usual` is where a double-click takes it.
pub fn slider_to(
    ui: &mut Ui,
    text: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    decimals: usize,
    usual: f32,
) {
    slider_of(ui, text, value, range, decimals, usual, &[]);
}

/// The groove shows these colors, for sliders that go from one to another.
pub fn slider_of(
    ui: &mut Ui,
    text: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    decimals: usize,
    usual: f32,
    colors: &[Color32],
) {
    slider_on(ui, text, value, range, decimals, usual, colors, |v| v, |at| at);
}

/// For the temperature of light: the same distance is the same change everywhere.
pub fn kelvin(ui: &mut Ui, text: &str, value: &mut f32, usual: f32) {
    slider_on(ui, text, value, KELVIN, 0, usual, &TEMPERATURE, |v| -1e4 / v, |at| -1e4 / at);
}

/// The place of a slider that has nothing to show yet.
pub fn waiting(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        label(ui, text);
        ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    });
}

/// `scale` says how far along the groove a value is, and `unscale` is the other way around.
#[allow(clippy::too_many_arguments)]
fn slider_on(
    ui: &mut Ui,
    text: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    decimals: usize,
    usual: f32,
    colors: &[Color32],
    scale: fn(f32) -> f32,
    unscale: fn(f32) -> f32,
) {
    let round = 10f32.powi(decimals as i32);
    let is_changed = |value: f32| (value * round).round() != (usual * round).round();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if label(ui, text).on_hover_text("Double-click to reset").double_clicked() {
            *value = usual;
        }
        let size = vec2(ui.available_width() - VALUE_WIDTH, ROW);
        let (row, groove) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let ends = row.left() + KNOB..=row.right() - KNOB;
        let (low, high) = (*range.start(), *range.end());
        let knob = egui::remap_clamp(scale(*value), scale(low)..=scale(high), ends.clone());
        if let Some((x, reach)) = held_at(ui, &groove, knob) {
            // The roundest number that is within reach of this pixel.
            let at = |x: f32| f64::from(unscale(egui::remap_clamp(x, ends.clone(), scale(low)..=scale(high))));
            let (from, to) = (at(x - reach), at(x + reach));
            let found = smart_aim::best_in_range_f64(from, to) as f32;
            *value = (found * round).round() / round;
        }
        if groove.double_clicked() {
            *value = usual;
        } else if groove.clicked() {
            // It may become a double-click, and both together are one step.
            keep_open(ui.ctx(), ui.ctx().options(|options| options.input_options.max_double_click_delay));
        }
        if groove.hovered() || groove.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        paint_groove(ui, row, &groove, [low, high, usual, *value].map(scale), is_changed(*value), colors);

        let area = Rect::from_min_size(row.right_top(), vec2(VALUE_WIDTH, ROW));
        let layout = Layout::right_to_left(Align::Center);
        ui.scope_builder(UiBuilder::new().max_rect(area).layout(layout), |ui| {
            let is_typing = ui.memory(|m| m.has_focus(ui.next_auto_id()));
            let color = if is_changed(*value) { BRIGHT } else { MUTED };
            let widgets = &mut ui.visuals_mut().widgets;
            widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            widgets.inactive.fg_stroke.color = color;
            ui.spacing_mut().button_padding = vec2(4.0, 1.0);
            let both_ways = low < 0.0;
            // As fast as the slider is where it is now.
            let speed = (unscale(scale(*value) + (scale(high) - scale(low)) / 300.0) - *value).abs();
            let number = egui::DragValue::new(value)
                .range(range)
                .speed(speed)
                .fixed_decimals(decimals)
                // Or each digit would be a step of the history.
                .update_while_editing(false)
                .min_size(vec2(if is_typing { VALUE_WIDTH } else { 0.0 }, 20.0))
                .custom_formatter(move |v, _| {
                    let text = format!("{:.decimals$}", v.abs());
                    match text.bytes().all(|b| matches!(b, b'0' | b'.')) {
                        true => text,
                        _ if v < 0.0 => format!("−{text}"),
                        _ if both_ways => format!("+{text}"),
                        _ => text,
                    }
                });
            ui.add(number);
        });
        ui.advance_cursor_after_rect(area);

        let whole = Rect::from_min_max(pos2(ui.min_rect().left(), row.top()), area.right_bottom());
        let steps = nudged(ui, whole);
        if steps != 0 {
            let step = match decimals {
                0 if low >= 1000.0 => 50.0, // kelvins
                0 => 1.0,
                1 => 0.1,
                _ => 0.05,
            };
            *value = ((*value + steps as f32 * step).clamp(low, high) * round).round() / round;
            keep_open(ui.ctx(), 0.6);
        }
    });
}

/// How often the keys up and down were pressed while the mouse is over a slider.
fn nudged(ui: &Ui, row: Rect) -> i32 {
    if !ui.is_enabled() || !ui.rect_contains_pointer(row) || ui.ctx().text_edit_focused() || egui::Popup::is_any_open(ui.ctx()) {
        return 0;
    }
    ui.input(|i| {
        let count = |key| i.num_presses(key) as i32;
        if i.modifiers.any() || i.pointer.any_down() { 0 } else { count(egui::Key::ArrowUp) - count(egui::Key::ArrowDown) }
    })
}

/// Without a name and a number, for the bar at the bottom.
pub fn small_slider(ui: &mut Ui, area: Rect, value: &mut f32, range: RangeInclusive<f32>, usual: f32, hint: &str) {
    let groove = ui.interact(area, ui.scope_id().with(hint), Sense::click_and_drag());
    let ends = area.left() + KNOB..=area.right() - KNOB;
    let knob = egui::remap_clamp(*value, range.clone(), ends.clone());
    if let Some((x, _)) = held_at(ui, &groove, knob) {
        *value = egui::remap_clamp(x, ends, range.clone()).round();
    }
    if groove.double_clicked() {
        *value = usual;
    }
    if groove.hovered() || groove.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    paint_groove(ui, area, &groove, [*range.start(), *range.end(), usual, *value], false, &[]);
    groove.on_hover_text(format!("{hint}: {value:.0}"));
}

/// How the knob of a slider is being held.
#[derive(Clone, Copy)]
struct Grip {
    /// The pointer was here when the knob was at `knob`.
    pointer: f32,
    knob: f32,
    /// Shift is held: the knob moves less than the mouse.
    fine: bool,
    /// Whether it follows. After a press on the knob itself it waits until the mouse has really moved, so that
    /// a click changes nothing.
    moves: bool,
}

/// Where the mouse has taken the knob, and how far around that a value may be.
fn held_at(ui: &Ui, groove: &Response, knob: f32) -> Option<(f32, f32)> {
    /// A hand is never completely still.
    const STILL: f32 = 3.0;
    const FINE: f32 = 0.2;
    let speed = |fine: bool| if fine { FINE } else { 1.0 };
    let fine = ui.input(|i| i.modifiers.shift);
    let id = groove.id.with("grip");
    let pointer = groove.interact_pointer_pos().filter(|_| groove.dragged() || groove.is_pointer_button_down_on());
    let Some(pointer) = pointer.map(|at| at.x) else {
        ui.data_mut(|data| data.remove::<Grip>(id));
        return None;
    };
    let grip = ui.data(|data| data.get_temp::<Grip>(id));
    let mut grip = grip.unwrap_or_else(|| {
        let from = ui.input(|i| i.pointer.press_origin()).map_or(pointer, |at| at.x);
        // With Shift it starts from the value it has, wherever the mouse is.
        let stays = fine || (from - knob).abs() <= KNOB;
        Grip { pointer: from, knob: if stays { knob } else { from }, fine, moves: !stays }
    });
    let at = |grip: Grip| grip.knob + (pointer - grip.pointer) * speed(grip.fine);
    if grip.fine != fine {
        let knob = if grip.moves { at(grip) } else { grip.knob };
        grip = Grip { pointer, knob, fine, ..grip };
    }
    if !grip.moves && (pointer - grip.pointer).abs() >= STILL {
        (grip.pointer, grip.moves) = (pointer, true);
    }
    ui.data_mut(|data| data.insert_temp(id, grip));
    grip.moves.then(|| (at(grip), 0.5 * speed(fine)))
}

/// What was changed with a slider becomes a step of the history only after this many seconds, because more of
/// the same may follow.
fn keep_open(ctx: &egui::Context, seconds: f64) {
    let until = ctx.input(|i| i.time) + seconds;
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique("open until"), until));
}

/// How long that still is.
pub fn is_open_for(ctx: &egui::Context) -> Option<Duration> {
    let until: f64 = ctx.data(|data| data.get_temp(egui::Id::unique("open until")))?;
    Duration::try_from_secs_f64(until - ctx.input(|i| i.time)).ok().filter(|left| !left.is_zero())
}

/// `numbers`: both ends, the usual value and the one it has.
fn paint_groove(
    ui: &Ui,
    row: Rect,
    response: &Response,
    [low, high, usual, value]: [f32; 4],
    changed: bool,
    colors: &[Color32],
) {
    let painter = ui.painter();
    let ends = row.left() + KNOB..=row.right() - KNOB;
    let at = |v: f32| egui::remap_clamp(v, low..=high, ends.clone());
    let y = row.center().y;
    let groove = Rect::from_x_y_ranges(row.left() + 1.0..=row.right() - 1.0, y - 1.5..=y + 1.5);
    let knob = at(value);
    if let [_, _, ..] = colors {
        let step = groove.width() / (colors.len() - 1) as f32;
        let mut mesh = egui::Mesh::default();
        for (i, color) in colors.iter().enumerate() {
            let x = groove.left() + step * i as f32;
            mesh.colored_vertex(pos2(x, groove.top()), *color);
            mesh.colored_vertex(pos2(x, groove.bottom()), *color);
            if let Some(i) = (i as u32 * 2).checked_sub(2) {
                mesh.add_triangle(i, i + 1, i + 2);
                mesh.add_triangle(i + 1, i + 2, i + 3);
            }
        }
        painter.add(mesh);
    } else {
        painter.rect_filled(groove, 1.5, theme::GROOVE);
        // Where it usually is, if that isn't an end.
        if low < usual && usual < high {
            painter.vline(at(usual), y - 3.5..=y + 3.5, Stroke::new(1.0, CHOSEN));
        }
        if changed {
            let done = Rect::from_x_y_ranges(egui::Rangef::new(at(usual), knob).as_positive(), groove.y_range());
            painter.rect_filled(done, 1.5, ACCENT);
        }
    }
    let is_held = response.dragged() || response.is_pointer_button_down_on();
    let color = match (is_held || response.hovered(), changed) {
        (true, _) => BRIGHT,
        (_, true) => TEXT,
        _ => MUTED,
    };
    painter.circle(pos2(knob, y), KNOB, color, Stroke::new(2.0, theme::PANEL));
}

/// The sections that the user has opened or closed, by their titles. All others are as they were at first.
pub type Sections = BTreeMap<String, bool>;

pub fn sections(ctx: &egui::Context) -> Sections {
    ctx.data(|data| data.get_temp(egui::Id::unique("sections"))).unwrap_or_default()
}

pub fn set_sections(ctx: &egui::Context, sections: Sections) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique("sections"), sections));
}

pub fn is_open(ctx: &egui::Context, title: &str, at_first: bool) -> bool {
    sections(ctx).get(title).copied().unwrap_or(at_first)
}

/// What happened to the header of a section.
pub struct Header {
    pub open: bool,
    /// Its settings should be as they were at first.
    pub reset: bool,
    /// The photo is wanted without them for now.
    pub peek: bool,
}

/// The title of a section that can be closed. A dot says that something in it is in use.
pub fn header(
    ui: &mut Ui,
    title: &str,
    changed: bool,
    open_at_first: bool,
    buttons: impl FnOnce(&mut Ui),
) -> Header {
    let mut open = is_open(ui.ctx(), title, open_at_first);
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
    let across = row.left() - PADDING..=row.right() + PADDING;
    ui.painter().hline(across, row.top() + 0.5, Stroke::new(1.0, LINE));
    if response.clicked() {
        open = !open;
        let mut all = sections(ui.ctx());
        all.insert(title.to_owned(), open);
        set_sections(ui.ctx(), all);
        if open {
            // At the lower end of the panel it would look as if nothing happened.
            ui.scroll_to_rect(row.with_max_y(row.bottom() + 240.0), None);
        }
    }
    let hovered = response.hovered();
    let color = if hovered { BRIGHT } else { MUTED };
    let arrow = Rect::from_center_size(pos2(row.left() + 5.0, row.center().y), vec2(10.0, 10.0));
    icons::paint(ui.painter(), arrow, if open { Icon::Open } else { Icon::Closed }, color);
    let left = pos2(row.left() + 18.0, row.center().y);
    let color = if hovered { BRIGHT } else { TEXT };
    let text = ui.painter().text(left, Align2::LEFT_CENTER, title, theme::strong(13.5), color);
    if changed {
        ui.painter().circle_filled(pos2(text.right() + 9.0, row.center().y + 0.5), 2.5, ACCENT);
    }
    let (mut reset, mut peek) = (false, false);
    let layout = Layout::right_to_left(Align::Center);
    let area = row.with_min_x(text.right() + 16.0);
    ui.scope_builder(UiBuilder::new().max_rect(area).layout(layout), |ui| {
        ui.spacing_mut().button_padding = vec2(8.0, 1.0);
        buttons(ui);
        if changed {
            let name = title.to_lowercase();
            reset = icon_button(ui, Icon::Reset, false, &format!("Reset {name}")).clicked();
            let hint = format!("Hold to see the photo without {name}");
            peek = icon_button(ui, Icon::Before, false, &hint).is_pointer_button_down_on();
        }
    });
    ui.advance_cursor_after_rect(row);
    Header { open, reset, peek }
}

/// The title of a part that is always open.
pub fn section(ui: &mut Ui, title: &str, buttons: impl FnOnce(&mut Ui)) {
    ui.add_space(10.0);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let left = pos2(row.left(), row.center().y);
    let text = ui.painter().text(left, Align2::LEFT_CENTER, title, theme::strong(13.5), TEXT);
    let layout = Layout::right_to_left(Align::Center);
    let area = row.with_min_x(text.right() + 8.0);
    ui.scope_builder(UiBuilder::new().max_rect(area).layout(layout), |ui| {
        ui.spacing_mut().button_padding = vec2(8.0, 1.0);
        buttons(ui);
    });
    ui.advance_cursor_after_rect(row);
}

/// A few words that explain something, over as many lines as they need.
pub fn hint(ui: &mut Ui, text: &str) {
    let text = egui::RichText::new(text).color(MUTED).size(12.0);
    ui.add(egui::Label::new(text).wrap());
}

/// One of several, in one groove. All are equally wide. Returns the one that was clicked.
pub fn segments(ui: &mut Ui, names: &[&str], chosen: Option<usize>) -> Option<usize> {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().rect_filled(rect, theme::RADIUS, SUNKEN);
    let id = ui.next_auto_id();
    let inner = rect.shrink(2.0);
    let width = inner.width() / names.len() as f32;
    let mut clicked = None;
    for (i, name) in names.iter().enumerate() {
        let min = inner.min + vec2(width * i as f32, 0.0);
        let part = Rect::from_min_size(min, vec2(width, inner.height()));
        let response = ui.interact(part, id.with(i), Sense::click());
        let is_chosen = chosen == Some(i);
        if is_chosen {
            ui.painter().rect_filled(part, theme::RADIUS - 1, CHOSEN);
        }
        let color = if is_chosen || response.hovered() { BRIGHT } else { MUTED };
        ui.painter().text(part.center(), Align2::CENTER_CENTER, name, theme::font(12.5), color);
        if response.clicked() {
            clicked = Some(i);
        }
    }
    ui.skip_ahead_auto_ids(1);
    clicked
}

/// Some buttons next to each other, from edge to edge. `on` marks one of them. Returns the one that
/// was clicked.
pub fn buttons<'a>(
    ui: &mut Ui,
    all: impl Iterator<Item = (&'a str, &'a str)>,
    on: Option<usize>,
) -> Option<usize> {
    const GAP: f32 = 4.0;
    let color = if ui.is_enabled() { TEXT } else { FAINT };
    let texts: Vec<_> = all
        .map(|(name, hint)| (ui.painter().layout_no_wrap(name.to_owned(), theme::font(12.5), color), hint))
        .collect();
    let taken: f32 = texts.iter().map(|(text, _)| text.size().x + GAP).sum::<f32>() - GAP;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let id = ui.next_auto_id();
    ui.skip_ahead_auto_ids(1);
    // What is left over is shared.
    let around = (row.width() - taken) / texts.len() as f32;
    let (mut left, mut clicked) = (row.left(), None);
    for (i, (text, hint)) in texts.into_iter().enumerate() {
        let width = text.size().x + around;
        let part = Rect::from_min_size(pos2(left, row.top()), vec2(width, row.height()));
        left += width + GAP;
        let response = ui.interact(part, id.with(i), Sense::click()).on_hover_text(system::keys(hint));
        let fill = match (on == Some(i), ui.is_enabled() && response.hovered()) {
            (true, _) => CHOSEN,
            (_, true) => HOVER,
            _ => BUTTON,
        };
        ui.painter().rect_filled(part, theme::RADIUS, fill);
        let at = part.center() - text.size() / 2.0;
        ui.painter().galley(at, text, color);
        if response.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// The sign on lists that open.
pub fn list(id: &str) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id).icon(|ui, area, visuals, _| {
        let place = Rect::from_center_size(area.center(), vec2(10.0, 10.0));
        icons::paint(ui.painter(), place, Icon::Open, visuals.fg_stroke.color);
    })
}

/// Something that is rarely needed, behind its title.
pub fn folded(ui: &mut Ui, title: &str, contents: impl FnOnce(&mut Ui)) {
    folded_as(ui, title, title, contents);
}

/// The same with a title that changes. `id` says that it is still the same thing.
pub fn folded_as(ui: &mut Ui, id: &str, title: &str, contents: impl FnOnce(&mut Ui)) {
    let title = egui::RichText::new(title).color(MUTED);
    let shown = egui::CollapsingHeader::new(title)
        .id_salt(id)
        .icon(|ui, openness, response| {
            let place = Rect::from_center_size(response.rect.center(), vec2(10.0, 10.0));
            let icon = if openness > 0.5 { Icon::Open } else { Icon::Closed };
            icons::paint(ui.painter(), place, icon, MUTED);
        })
        .show_unindented(ui, contents);
    let title = shown.header_response;
    if title.clicked() && shown.openness < 0.5 {
        ui.scroll_to_rect(title.rect.with_max_y(title.rect.bottom() + 240.0), None);
    }
}

/// Which of several things a part of the panel shows. Not worth remembering for longer.
pub fn tabs(ui: &mut Ui, id: &str, names: &[&str]) -> usize {
    let id = ui.make_persistent_id(id);
    let mut chosen: usize = ui.data(|data| data.get_temp(id)).unwrap_or(0);
    ui.add_space(2.0);
    if let Some(clicked) = segments(ui, names, Some(chosen)) {
        chosen = clicked;
        ui.data_mut(|data| data.insert_temp(id, chosen));
    }
    ui.add_space(4.0);
    chosen
}

/// A symbol to click on. `on` is for those that switch something.
pub fn icon_button(ui: &mut Ui, icon: Icon, on: bool, hint: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(26.0, 24.0), Sense::click());
    let hot = ui.is_enabled() && response.hovered();
    if hot {
        ui.painter().rect_filled(rect, theme::RADIUS, HOVER);
    }
    let color = match (on, hot) {
        (true, _) => ACCENT,
        (_, true) => BRIGHT,
        _ => MUTED,
    };
    icons::paint(ui.painter(), rect, icon, color);
    response.on_hover_text(hint).on_disabled_hover_text(hint)
}

/// The one thing to do next. There is at most one of these on a screen.
pub fn primary(text: &str) -> egui::Button<'_> {
    let text = egui::RichText::new(text).font(theme::strong(13.0)).color(ON_ACCENT);
    egui::Button::new(text).fill(ACCENT)
}

/// The tools in the side panel, always at the same place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tool {
    Edit,
    Crop,
    Heal,
    Masks,
    Presets,
}

/// `counts`: how many spots and masks the photo has. Returns the tool that was clicked.
pub fn tools(ui: &mut Ui, current: Tool, counts: [usize; 2]) -> Option<Tool> {
    const ALL: [(Tool, Icon, &str, &str); 5] = [
        (Tool::Edit, Icon::Edit, "Edit", "Light, color and everything else about the whole photo"),
        (Tool::Crop, Icon::Crop, "Crop", "Crop, straighten and rotate (C)"),
        (Tool::Heal, Icon::Heal, "Heal", "Remove dust, hairs and other things (H)"),
        (Tool::Masks, Icon::Masks, "Masks", "Change only parts of the photo (M)"),
        (Tool::Presets, Icon::Presets, "Presets", "Presets, profiles and LUTs, also those from Lightroom (P)"),
    ];
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    let id = ui.scope_id().with("tools");
    let gap = 4.0;
    let width = (row.width() + gap) / ALL.len() as f32;
    let mut clicked = None;
    for (i, (tool, icon, name, hint)) in ALL.into_iter().enumerate() {
        let min = row.min + vec2(width * i as f32, 0.0);
        let cell = Rect::from_min_size(min, vec2(width - gap, row.height()));
        let response = ui.interact(cell, id.with(i), Sense::click()).on_hover_text(hint);
        let hot = ui.is_enabled() && response.hovered();
        let is_current = tool == current;
        if is_current || hot {
            ui.painter().rect_filled(cell, theme::RADIUS + 1, if is_current { BUTTON } else { LINE });
        }
        let (symbol, text) = match (is_current, hot) {
            (true, _) => (ACCENT, BRIGHT),
            (_, true) => (BRIGHT, BRIGHT),
            _ => (TEXT, MUTED),
        };
        let place = Rect::from_center_size(cell.center() - vec2(0.0, 7.0), vec2(18.0, 18.0));
        icons::paint(ui.painter(), place, icon, symbol);
        let below = pos2(cell.center().x, cell.bottom() - 11.0);
        ui.painter().text(below, Align2::CENTER_CENTER, name, theme::font(11.5), text);
        let count = match tool {
            Tool::Heal => counts[0],
            Tool::Masks => counts[1],
            _ => 0,
        };
        if count > 0 {
            let at = place.right_top() + vec2(5.0, 2.0);
            ui.painter().text(at, Align2::LEFT_CENTER, count, theme::strong(10.5), ACCENT);
        }
        if response.clicked() {
            clicked = Some(tool);
        }
    }
    clicked
}

/// A row in a list of files, folders or other things with a name.
pub fn row(ui: &mut Ui, height: f32, chosen: bool) -> (Rect, Response) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    if chosen || response.hovered() {
        ui.painter().rect_filled(rect, theme::RADIUS, if chosen { BUTTON } else { LINE });
    }
    (rect, response)
}

/// A ring around a small picture or a color that is chosen.
pub fn ring(ui: &Ui, around: Rect, radius: u8) {
    ui.painter().rect_stroke(around, radius, Stroke::new(2.0, ACCENT), StrokeKind::Outside);
}

/// A closing cross. The font has a sign for it that is found by its text.
pub fn cross(ui: &mut Ui, hint: &str) -> Response {
    let text = egui::RichText::new("×").size(17.0).color(MUTED);
    ui.add(egui::Button::new(text).frame(false).min_size(vec2(20.0, 20.0))).on_hover_text(hint)
}
