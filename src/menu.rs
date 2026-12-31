//! The bar along the top: menus, and buttons for what is needed all the time. It changes nothing by
//! itself and reports what was chosen as a [`Command`].

use std::path::PathBuf;

use eframe::egui::{
    self, Align, Align2, Color32, Layout, Rect, Response, Sense, Ui, UiBuilder, pos2, vec2,
};

use crate::{
    controls::{Tool, icon_button, primary},
    crop_tool::Ask,
    filmstrip,
    icons::{self, Icon},
    library::{Change, Flag, Mark},
    mask::How,
    mask_tool::MaskAction,
    pages::Page,
    panel::Action,
    system,
    theme::{self, ACCENT, BRIGHT, HOVER, LINE, MUTED, PANEL, TEXT},
};

pub const HEIGHT: f32 = 40.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    OpenPhoto,
    OpenFolder,
    /// The library, all of it at first.
    Library,
    /// Search in it.
    Search,
    /// One that was open before.
    Open(PathBuf),
    ForgetFolders,
    /// Presets, profiles or LUTs.
    AddLooks,
    Quit,
    SelectAll,
    SelectNone,
    /// Ask which kinds of settings to paste.
    PasteSome,
    NewVersion,
    /// One photo with the light of all that are selected.
    MergeHdr,
    /// The selected photos, or all that are rejected. Asks first.
    Trash { rejected: bool },
    /// Where the file is.
    ShowFile,
    ResetAll,
    Level(Ask),
    Turn { clockwise: bool },
    /// So many photos on, or back.
    Step(isize),
    /// The same, and select everything from where that started.
    Extend(isize),
    Mark(Change),
    /// The same, and on to the next photo.
    MarkAndGo(Change),
    Fit,
    FullSize,
    /// One step.
    Zoom { closer: bool },
    Split,
    /// The open photo and the next ones, side by side.
    Compare,
    /// The one on the right is better.
    Keep,
    /// All photos, or only the open one.
    Grid,
    FullScreen,
    /// Show or hide what is around the photo.
    Panels,
    Show(Page),
    Do(Action),
    /// Open this one, or go back to all settings if it is open already.
    Tool(Tool),
    /// Show or hide the mask or the spots.
    Marks,
    Brush { larger: bool },
    /// The mask or the spot that is being changed.
    DeleteShape,
    /// About the mask that is being changed.
    Mask(MaskAction),
}

/// What the menu of a photo needs to know.
#[derive(Clone, Copy, Default)]
pub struct About {
    /// How many photos commands apply to, if this is one of them.
    pub selected: usize,
    pub can_paste: bool,
    pub exporting: bool,
}

/// What the menus need to know.
pub struct State<'a> {
    pub has_photo: bool,
    /// The open one is a version of another.
    pub is_version: bool,
    /// The photo is fully loaded.
    pub ready: bool,
    pub tool: Tool,
    pub mark: Mark,
    /// How many photos commands apply to.
    pub targets: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub can_paste: bool,
    pub changed: bool,
    pub exporting: bool,
    pub importing: bool,
    pub split: bool,
    pub comparing: bool,
    pub grid: bool,
    pub panels: bool,
    pub clipping: bool,
    /// The mask or the healing spots are shown on the photo.
    pub marks: bool,
    /// The mask screen is open and has a mask.
    pub has_mask: bool,
    /// One was copied.
    pub can_paste_mask: bool,
    /// `None` if this monitor doesn't need it.
    pub matches_monitor: Option<bool>,
    pub folders: &'a [PathBuf],
}

/// Every shortcut there is, for the page that lists them. Those in the menus come from here too.
pub const SHORTCUTS: [(&str, &[(&str, &str)]); 4] = [
    (
        "Photos",
        &[
            ("Open a photo", "Ctrl+O"),
            ("Open a folder", "Ctrl+Shift+O"),
            ("Library, search in it", "L  Ctrl+F"),
            ("Albums and keywords", "Ctrl+K"),
            ("Next, previous", "→  ←"),
            ("Up, down, first, last of all", "Up  Down  Home  End"),
            ("Show one of all", "Enter  Space"),
            ("Stars", "0 to 5"),
            ("Pick, reject, no flag", "Z  X  U"),
            ("The same, then the next photo", "Shift+0 to 5, Z, X, U"),
            ("Select all, select none", "Ctrl+A  Ctrl+Shift+A"),
            ("Select several", "Ctrl or Shift+click"),
            ("Select more", "Shift+→  Shift+←"),
            (system::MOVE_TO_TRASH, "Delete"),
            ("Export", "Ctrl+E"),
            if system::MAC { ("Quit", "Alt+F4  Ctrl+W") } else { ("Quit", "Alt+F4") },
        ],
    ),
    (
        "View",
        &[
            ("Fit the window", "F  Ctrl+0"),
            ("Fit or 100%", "Space  Double-click"),
            ("Zoom", "Mouse wheel"),
            ("Zoom in, out", "Ctrl+=  Ctrl+-"),
            ("Move the photo in a tool", "Space+drag"),
            ("Before (hold)", "B  \\"),
            ("Before and after", "Y"),
            ("Mark clipped areas", "J"),
            ("All photos, one photo", "G"),
            ("Compare with others", "N"),
            ("Keep the one on the right", "K"),
            ("Hide the panels", "Tab"),
            ("Only the photo", "F11"),
            ("This list", "F1"),
        ],
    ),
    (
        "Edit",
        &[
            ("Undo", "Ctrl+Z"),
            if system::MAC { ("Redo", "Ctrl+Y") } else { ("Redo", "Ctrl+Y  Ctrl+Shift+Z") },
            ("Copy, paste settings", "Ctrl+C  Ctrl+V"),
            ("Choose what to paste", "Ctrl+Shift+V"),
            ("Save as preset", "Ctrl+Shift+N"),
            ("Reset all settings", "Ctrl+Shift+R"),
            ("New version of a photo", "Ctrl+D"),
            ("Pick the white balance", "W"),
            ("Presets", "P"),
            ("Reset one slider", "Double-click it"),
            ("One slider in small steps", "Shift+drag"),
            ("The slider under the mouse", "Up  Down"),
        ],
    ),
    (
        "Tools",
        &[
            ("Crop", "C"),
            ("Level, make upright", "A  Shift+A"),
            ("Turn left, right", "Ctrl+[  Ctrl+]"),
            ("Turn the frame", "X"),
            ("Turn the photo by hand", "Drag beside the frame"),
            ("Keep the shape of the frame", "Shift+drag"),
            ("Heal", "H"),
            ("Masks", "M"),
            ("Show the mask or spots", "O"),
            ("Delete the mask or spot", "Delete"),
            ("Invert, duplicate the mask", "Ctrl+I  Ctrl+J"),
            ("Brush size", "[  ]"),
            ("Erase with a brush", "Alt"),
            ("Done, cancel", "Enter  Esc"),
        ],
    ),
];

/// Collects what is chosen while the menus are drawn.
struct Menu<'a> {
    state: &'a State<'a>,
    chosen: Option<Command>,
    /// The photo without adjustments is wanted for now.
    before: bool,
}

/// An entry of a menu. True once it is chosen. `on`: with room for a tick, for things that are switched on and off.
fn entry(ui: &mut Ui, enabled: bool, on: Option<bool>, text: &str, keys: &str) -> Response {
    ui.add_enabled_ui(enabled, |ui| {
        let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
        let hot = ui.is_enabled() && response.hovered();
        if hot {
            ui.painter().rect_filled(row, theme::RADIUS, HOVER);
        }
        if on == Some(true) {
            let tick = Rect::from_center_size(pos2(row.left() + 13.0, row.center().y), vec2(12.0, 12.0));
            icons::paint(ui.painter(), tick, Icon::Check, ACCENT);
        }
        let color = if hot { BRIGHT } else { TEXT };
        let left = pos2(row.left() + 26.0, row.center().y);
        ui.painter().text(left, Align2::LEFT_CENTER, text, theme::font(13.0), color);
        let right = pos2(row.right() - 10.0, row.center().y);
        ui.painter().text(right, Align2::RIGHT_CENTER, system::keys(keys), theme::font(12.0), MUTED);
        if response.clicked() {
            ui.close();
        }
        response
    })
    .inner
}

/// The menu of a thumbnail.
pub fn for_photo(ui: &mut Ui, about: About) -> Option<Command> {
    ui.set_width(236.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    let About { selected, can_paste, exporting } = about;
    let several = |one: &str, many: String| if selected > 1 { many } else { one.to_owned() };
    let mut chosen = None;
    let mut row = |ui: &mut Ui, enabled, text: &str, keys: &str, command| {
        if entry(ui, enabled, None, text, keys).clicked() {
            chosen = Some(command);
        }
    };
    row(ui, true, "Copy settings", "Ctrl+C", Command::Do(Action::Copy));
    let paste = several("Paste settings", format!("Paste settings to {selected} photos"));
    row(ui, can_paste, &paste, "Ctrl+V", Command::Do(Action::Paste));
    line(ui);
    let version = several("New version", format!("New versions of {selected} photos"));
    row(ui, true, &version, "Ctrl+D", Command::NewVersion);
    row(ui, true, "Albums and keywords…", "Ctrl+K", Command::Show(Page::Labels));
    row(ui, true, system::SHOW_FILE, "", Command::ShowFile);
    line(ui);
    let export = several("Export…", format!("Export {selected} photos…"));
    row(ui, !exporting, &export, "Ctrl+E", Command::Show(Page::Export));
    let trash = to_trash(selected);
    row(ui, !exporting, &trash, "Delete", Command::Trash { rejected: false });
    chosen
}

/// The menu of mask `i` in the list. `names` are those of all masks.
pub fn for_mask(ui: &mut Ui, i: usize, names: &[String], can_paste: bool) -> Option<MaskAction> {
    ui.set_width(236.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut chosen = None;
    let mut row = |ui: &mut Ui, enabled, text: &str, keys: &str, action| {
        if entry(ui, enabled, None, text, keys).clicked() {
            chosen = Some(action);
        }
    };
    row(ui, true, "Invert", "Ctrl+I", MaskAction::Invert);
    row(ui, true, "Duplicate", "Ctrl+J", MaskAction::Duplicate { inverted: false });
    row(ui, true, "Duplicate inverted", "", MaskAction::Duplicate { inverted: true });
    line(ui);
    for (how, text) in [(How::Add, "Add another mask"), (How::Subtract, "Subtract another mask"), (How::Intersect, "Keep only what is also in")] {
        ui.add_enabled_ui(names.len() > 1, |ui| {
            more(ui, text, |ui| {
                for (with, name) in names.iter().enumerate().filter(|(with, _)| *with != i) {
                    row(ui, true, &shortened(name), "", MaskAction::Combine { with, how });
                }
            });
        });
    }
    line(ui);
    row(ui, true, "Copy mask", "", MaskAction::Copy);
    row(ui, can_paste, "Paste mask", "", MaskAction::Paste { inverted: false });
    row(ui, can_paste, "Paste mask inverted", "", MaskAction::Paste { inverted: true });
    line(ui);
    row(ui, true, "Rename", "", MaskAction::Rename);
    chosen
}

/// So that it fits into a menu.
fn shortened(name: &str) -> String {
    const MOST: usize = 24;
    if name.chars().count() <= MOST { name.to_owned() } else { name.chars().take(MOST - 1).chain(['…']).collect() }
}

/// A menu in a menu.
fn more(ui: &mut Ui, text: &str, contents: impl FnOnce(&mut Ui)) {
    let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    let hot = ui.is_enabled() && response.hovered();
    if hot {
        ui.painter().rect_filled(row, theme::RADIUS, HOVER);
    }
    let left = pos2(row.left() + 26.0, row.center().y);
    let color = if hot { BRIGHT } else { TEXT };
    ui.painter().text(left, Align2::LEFT_CENTER, text, theme::font(13.0), color);
    let arrow = Rect::from_center_size(pos2(row.right() - 15.0, row.center().y), vec2(10.0, 10.0));
    icons::paint(ui.painter(), arrow, Icon::Closed, MUTED);
    egui::containers::menu::SubMenu::new().show(ui, &response, |ui| {
        ui.set_width(200.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        contents(ui);
    });
}

fn to_trash(photos: usize) -> String {
    match photos {
        0 | 1 => format!("{}…", system::MOVE_TO_TRASH),
        n => system::MOVE_TO_TRASH.replace("Move", &format!("Move {n} photos")) + "…",
    }
}

impl Menu<'_> {
    fn entry(&mut self, ui: &mut Ui, enabled: bool, text: &str, keys: &str, command: Command) {
        self.row(ui, enabled, None, text, keys, command);
    }

    fn row(&mut self, ui: &mut Ui, enabled: bool, on: Option<bool>, text: &str, keys: &str, command: Command) {
        if entry(ui, enabled, on, text, keys).clicked() {
            self.chosen = Some(command);
        }
    }

    fn file(&mut self, ui: &mut Ui) {
        let State { has_photo, exporting, importing, folders, .. } = *self.state;
        self.entry(ui, true, "Library", "L", Command::Library);
        self.entry(ui, true, "Search in the library", "Ctrl+F", Command::Search);
        self.entry(ui, !exporting, "Copy from a camera card…", "", Command::Show(Page::Card));
        line(ui);
        self.entry(ui, true, "Open folder…", "Ctrl+Shift+O", Command::OpenFolder);
        self.entry(ui, true, "Open photo…", "Ctrl+O", Command::OpenPhoto);
        if !folders.is_empty() {
            line(ui);
            title(ui, "Recent folders");
            for folder in folders.iter().take(5) {
                self.entry(ui, true, &short_name(folder), "", Command::Open(folder.clone()));
            }
            self.entry(ui, true, "Forget these", "", Command::ForgetFolders);
        }
        self.entry(ui, has_photo, system::SHOW_FILE, "", Command::ShowFile);
        line(ui);
        let import = "Import edits from Lightroom";
        self.entry(ui, has_photo && !importing, import, "", Command::Do(Action::Lightroom));
        self.entry(ui, true, "Add presets, profiles or LUTs…", "", Command::AddLooks);
        line(ui);
        self.entry(ui, has_photo && !exporting, "Export…", "Ctrl+E", Command::Show(Page::Export));
        line(ui);
        self.entry(ui, true, "Quit", "Alt+F4", Command::Quit);
    }

    fn edit(&mut self, ui: &mut Ui) {
        let state = self.state;
        self.entry(ui, state.can_undo, "Undo", "Ctrl+Z", Command::Do(Action::Undo));
        self.entry(ui, state.can_redo, "Redo", "Ctrl+Y", Command::Do(Action::Redo));
        line(ui);
        self.entry(ui, state.ready, "Copy settings", "Ctrl+C", Command::Do(Action::Copy));
        let paste = match state.targets {
            0 | 1 => "Paste settings".to_owned(),
            n => format!("Paste settings to {n} photos"),
        };
        self.entry(ui, state.can_paste, &paste, "Ctrl+V", Command::Do(Action::Paste));
        self.entry(ui, state.can_paste, "Paste settings…", "Ctrl+Shift+V", Command::PasteSome);
        self.entry(ui, state.ready, "Save as preset…", "Ctrl+Shift+N", Command::Show(Page::Preset));
        self.entry(ui, state.changed, "Reset all settings", "Ctrl+Shift+R", Command::ResetAll);
        line(ui);
        self.entry(ui, state.has_mask, "Copy mask", "", Command::Mask(MaskAction::Copy));
        let can_paste = state.ready && state.can_paste_mask;
        self.entry(ui, can_paste, "Paste mask", "", Command::Mask(MaskAction::Paste { inverted: false }));
        self.entry(ui, can_paste, "Paste mask inverted", "", Command::Mask(MaskAction::Paste { inverted: true }));
        line(ui);
        self.entry(ui, state.has_photo, "Select all photos", "Ctrl+A", Command::SelectAll);
        self.entry(ui, state.targets > 1, "Select only this one", "Ctrl+Shift+A", Command::SelectNone);
    }

    fn photo(&mut self, ui: &mut Ui) {
        let State { has_photo, ready, mark, targets, is_version, exporting, .. } = *self.state;
        self.entry(ui, ready, "Auto light", "", Command::Do(Action::AutoTone));
        self.entry(ui, ready, "Auto white balance", "", Command::Do(Action::AutoWhite));
        self.entry(ui, ready, "Level", "A", Command::Level(Ask::This));
        self.entry(ui, ready, "Make walls upright", "Shift+A", Command::Level(Ask::Upright));
        line(ui);
        self.entry(ui, ready, "Turn left", "Ctrl+[", Command::Turn { clockwise: false });
        self.entry(ui, ready, "Turn right", "Ctrl+]", Command::Turn { clockwise: true });
        line(ui);
        ui.add_enabled_ui(has_photo, |ui| {
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
            let left = pos2(row.left() + 26.0, row.center().y);
            ui.painter().text(left, Align2::LEFT_CENTER, "Stars", theme::font(13.0), TEXT);
            let stars = Rect::from_min_size(pos2(row.right() - 98.0, row.top()), vec2(90.0, row.height()));
            if let Some(stars) = filmstrip::show_stars(ui, stars, mark.rating) {
                self.chosen = Some(Command::Mark(Change::Rating(stars)));
            }
        });
        for (flag, name, key) in
            [(Flag::Pick, "Pick", "Z"), (Flag::Reject, "Reject", "X"), (Flag::None, "No flag", "U")]
        {
            let on = has_photo && mark.flag == flag;
            self.row(ui, has_photo, Some(on), name, key, Command::Mark(Change::Flag(flag)));
        }
        ui.add_enabled_ui(has_photo, |ui| {
            let menu = &mut *self;
            more(ui, "Rate and go to the next", |ui| {
                for stars in (0..=5).rev() {
                    let name = match stars {
                        0 => "No stars".to_owned(),
                        1 => "1 star".to_owned(),
                        n => format!("{n} stars"),
                    };
                    let keys = format!("Shift+{stars}");
                    menu.entry(ui, true, &name, &keys, Command::MarkAndGo(Change::Rating(stars)));
                }
                for (flag, name, keys) in
                    [(Flag::Pick, "Pick", "Shift+Z"), (Flag::Reject, "Reject", "Shift+X"), (Flag::None, "No flag", "Shift+U")]
                {
                    menu.entry(ui, true, name, keys, Command::MarkAndGo(Change::Flag(flag)));
                }
            });
        });
        line(ui);
        self.entry(ui, has_photo, "Albums and keywords…", "Ctrl+K", Command::Show(Page::Labels));
        let what = match targets {
            0 | 1 => "New version".to_owned(),
            n => format!("New versions of {n} photos"),
        };
        self.entry(ui, has_photo, &what, "Ctrl+D", Command::NewVersion);
        let what = match targets {
            0 | 1 => "Merge to HDR".to_owned(),
            n => format!("Merge {n} photos to HDR"),
        };
        self.entry(ui, has_photo && !exporting, &what, "", Command::MergeHdr);
        let what = match targets {
            0 | 1 => "Merge to a panorama…".to_owned(),
            n => format!("Merge {n} photos to a panorama…"),
        };
        self.entry(ui, has_photo && !exporting, &what, "", Command::Show(Page::Panorama));
        self.entry(ui, is_version, "Delete this version…", "", Command::Show(Page::Version(None)));
        self.entry(ui, has_photo && !exporting, &to_trash(targets), "Delete", Command::Trash { rejected: false });
        let what = system::MOVE_TO_TRASH.replace("Move", "Move all rejected") + "…";
        self.entry(ui, has_photo && !exporting, &what, "", Command::Trash { rejected: true });
        line(ui);
        self.entry(ui, has_photo, "Next photo", "→", Command::Step(1));
        self.entry(ui, has_photo, "Previous photo", "←", Command::Step(-1));
    }

    fn view(&mut self, ui: &mut Ui) {
        let State { has_photo, split, clipping, tool, comparing, matches_monitor, grid, .. } = *self.state;
        self.row(ui, has_photo, Some(grid), "All photos", "G", Command::Grid);
        line(ui);
        let large = has_photo && !grid;
        // While cropping, all of the photo is shown.
        let zooms = large && tool != Tool::Crop;
        self.entry(ui, zooms, "Fit the window", "F", Command::Fit);
        self.entry(ui, zooms, "100%", "Space", Command::FullSize);
        self.entry(ui, zooms, "Zoom in", "Ctrl+=", Command::Zoom { closer: true });
        self.entry(ui, zooms, "Zoom out", "Ctrl+-", Command::Zoom { closer: false });
        line(ui);
        let before = entry(ui, large, None, "Before (hold)", "B");
        self.before |= before.is_pointer_button_down_on();
        self.row(ui, large && shows_split(tool), Some(split), "Before and after", "Y", Command::Split);
        let ready = self.state.ready;
        self.row(ui, large && ready, Some(comparing), "Compare with others", "N", Command::Compare);
        self.entry(ui, large && comparing, "Keep the one on the right", "K", Command::Keep);
        let what = "Mark clipped areas";
        self.row(ui, large, Some(clipping), what, "J", Command::Do(Action::Clipping));
        if let Some(on) = matches_monitor {
            let what = if cfg!(target_os = "macos") { "Show more colors than sRGB" } else { "Match this monitor's colors" };
            self.row(ui, has_photo, Some(on), what, "", Command::Do(Action::MatchMonitor));
        }
        line(ui);
        let is_shown = self.state.panels;
        self.row(ui, true, Some(is_shown), "Panels and thumbnails", "Tab", Command::Panels);
        self.entry(ui, has_photo, "Only the photo", "F11", Command::FullScreen);
    }

    fn tools(&mut self, ui: &mut Ui) {
        let State { ready, tool, .. } = *self.state;
        for (one, name, key) in [
            (Tool::Crop, "Crop", "C"),
            (Tool::Heal, "Heal", "H"),
            (Tool::Masks, "Masks", "M"),
            (Tool::Presets, "Presets", "P"),
        ] {
            self.row(ui, ready, Some(tool == one), name, key, Command::Tool(one));
        }
        self.entry(ui, ready && tool != Tool::Crop, "Pick the white balance", "W", Command::Do(Action::PickWhite));
        line(ui);
        let paints = ready && matches!(tool, Tool::Heal | Tool::Masks);
        self.row(ui, paints, Some(self.state.marks), "Show the mask or spots", "O", Command::Marks);
        self.entry(ui, paints, "Smaller brush", "[", Command::Brush { larger: false });
        self.entry(ui, paints, "Larger brush", "]", Command::Brush { larger: true });
        self.entry(ui, paints, "Delete the mask or spot", "Delete", Command::DeleteShape);
        let has_mask = self.state.has_mask;
        self.entry(ui, has_mask, "Invert the mask", "Ctrl+I", Command::Mask(MaskAction::Invert));
        self.entry(ui, has_mask, "Duplicate the mask", "Ctrl+J", Command::Mask(MaskAction::Duplicate { inverted: false }));
        self.entry(ui, has_mask, "Duplicate it inverted", "", Command::Mask(MaskAction::Duplicate { inverted: true }));
    }

    fn help(&mut self, ui: &mut Ui) {
        self.entry(ui, true, "Keyboard shortcuts", "F1", Command::Show(Page::Shortcuts));
        self.entry(ui, true, "What’s new", "", Command::Show(Page::News));
        self.entry(ui, true, "About Latent", "", Command::Show(Page::About));
    }
}

/// The other tools show the photo in their own way.
fn shows_split(tool: Tool) -> bool {
    matches!(tool, Tool::Edit | Tool::Presets)
}

fn line(ui: &mut Ui) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    ui.painter().hline(row.x_range(), row.center().y, (1.0, theme::EDGE));
}

fn title(ui: &mut Ui, text: &str) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let left = pos2(row.left() + 26.0, row.center().y);
    ui.painter().text(left, Align2::LEFT_CENTER, text, theme::font(11.5), MUTED);
}

/// The last two parts of a path, as one is often just a date or a number.
pub fn short_name(folder: &std::path::Path) -> String {
    let names: Vec<_> = folder.iter().map(|part| part.to_string_lossy()).collect();
    let slash = std::path::MAIN_SEPARATOR_STR;
    let short = names[names.len().saturating_sub(2)..].join(slash).replace(&slash.repeat(2), slash);
    match short.chars().count() {
        0..=34 => short,
        n => format!("…{}", short.chars().skip(n - 33).collect::<String>()),
    }
}

/// Returns what was chosen, and whether the photo should be shown without adjustments for now.
pub fn show(ui: &mut Ui, bar: Rect, state: &State) -> (Option<Command>, bool) {
    ui.painter().rect_filled(bar, 0.0, PANEL);
    ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, (1.0, LINE));
    let sign = Rect::from_center_size(pos2(bar.left() + 24.0, bar.center().y), vec2(18.0, 18.0));
    icons::mark(ui.painter(), sign);

    let mut menu = Menu { state, chosen: None, before: false };
    let place = bar.with_min_x(sign.right() + 8.0).shrink2(vec2(0.0, 7.0));
    ui.scope_builder(UiBuilder::new().max_rect(place), |ui| {
        let looks = |style: &mut egui::Style| {
            style.spacing.button_padding = vec2(9.0, 3.0);
            style.spacing.item_spacing.x = 2.0;
            style.spacing.interact_size.y = 26.0;
            style.visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        };
        let config = egui::containers::menu::MenuConfig::new().style(looks);
        egui::MenuBar::new().style(looks).config(config).ui(ui, |ui| {
            type Part<'a> = fn(&mut Menu<'a>, &mut Ui);
            let all: [(&str, Part); 6] = [
                ("File", Menu::file),
                ("Edit", Menu::edit),
                ("Photo", Menu::photo),
                ("Tools", Menu::tools),
                ("View", Menu::view),
                ("Help", Menu::help),
            ];
            for (name, part) in all {
                ui.menu_button(name, |ui| {
                    ui.set_width(268.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    part(&mut menu, ui);
                });
            }
        });
    });

    let mut before = false;
    let layout = Layout::right_to_left(Align::Center);
    let place = bar.shrink2(vec2(12.0, 6.0));
    ui.scope_builder(UiBuilder::new().max_rect(place).layout(layout), |ui| {
        if !state.has_photo {
            return;
        }
        let export = match state.targets {
            0 | 1 => "Export".to_owned(),
            n => format!("Export {n}"),
        };
        let export = ui.add_enabled(!state.exporting, primary(&export).min_size(vec2(72.0, 26.0)));
        if export.on_hover_text(system::keys("Save finished photos as JPEG, PNG or TIFF (Ctrl+E)")).clicked() {
            menu.chosen = Some(Command::Show(Page::Export));
        }
        if !state.grid {
            ui.add_space(8.0);
            let hint = "Before and after, side by side (Y)";
            ui.add_enabled_ui(shows_split(state.tool), |ui| {
                if icon_button(ui, Icon::Split, state.split, hint).clicked() {
                    menu.chosen = Some(Command::Split);
                }
            });
            let hint = "Hold to see the photo without adjustments (B)";
            before = icon_button(ui, Icon::Before, false, hint).is_pointer_button_down_on();
        }
        ui.add_space(8.0);
        for (icon, enabled, hint, what) in [
            (Icon::Redo, state.can_redo, "Redo (Ctrl+Y)", Action::Redo),
            (Icon::Undo, state.can_undo, "Undo (Ctrl+Z)", Action::Undo),
        ] {
            ui.add_enabled_ui(enabled, |ui| {
                if icon_button(ui, icon, false, &system::keys(hint)).clicked() {
                    menu.chosen = Some(Command::Do(what));
                }
            });
        }
    });
    (menu.chosen, before || menu.before)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_called_by_their_last_two_parts() {
        let name = |path: &str| short_name(&path.split('/').collect::<PathBuf>());
        let slash = std::path::MAIN_SEPARATOR;
        assert_eq!(name("a/2024/Rome"), format!("2024{slash}Rome"));
        assert_eq!(name("Rome"), "Rome");
        let long = name(&format!("a/{}/Rome", "x".repeat(60)));
        assert!(long.starts_with('…') && long.ends_with(&format!("x{slash}Rome")) && long.chars().count() == 34);
    }
}
