//! The start page, and the dialogs on top of the window: export, shortcuts, news and about.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Align2, Color32, Frame, Layout, Modal, Rect, RichText, Ui, UiBuilder, pos2, vec2,
};

use crate::{
    controls::{cross, hint, label, primary, row, segments},
    crash,
    export::{Format, NAME_PARTS, Options, Preset, Sharpening},
    icons::{self, Icon},
    menu::{Command, SHORTCUTS, short_name},
    parts::Parts,
    space::Space,
    system,
    theme::{self, ACCENT, BRIGHT, CANVAS, MUTED, RAISED, TEXT},
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Everything that changed, version by version. The newest comes first.
const NEWS: &str = include_str!("../CHANGELOG.md");
const LICENSE: &str = include_str!("../LICENSE");
/// Where everybody can get the source, which the license asks for.
pub const SOURCE: &str = "https://github.com/meister973/Latent";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Page {
    Export,
    /// What is chosen so far. [`crate::parts::show`] draws this one.
    Paste(Parts),
    /// Look for a mask in other photos. [`crate::follow::ask`] draws this one.
    Follow(crate::follow::Choice),
    /// The albums and keywords of the selected photos. `sidebar.rs` draws this one.
    Labels,
    /// Copy from a camera's card. `card.rs` draws this one.
    Card,
    /// Save, rename or delete a preset. `presets.rs` draws this one.
    Preset,
    /// Whether to delete the open version. `versions.rs` draws this one.
    /// It carries what the file was like, see [`crate::library::Library::stamp`].
    Version(Option<u64>),
    /// Whether these photos should go. `trash.rs` draws this one.
    Trash,
    /// Which shape a panorama gets. `app/making.rs` draws this one.
    Panorama,
    Shortcuts,
    News,
    About,
    /// The text of the license.
    License,
}

/// What the user did in a dialog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Close,
    /// Ask where to, and export.
    Export,
    /// Put [`details`] into the clipboard.
    CopyDetails,
    /// Show the text of the license.
    License,
    /// Open [`SOURCE`] in the browser.
    Source,
}

/// Asks before something that undo doesn't take back. `None` until the user has decided.
pub fn confirm(ctx: &egui::Context, title: &str, question: &str, more: &str, yes: &str) -> Option<bool> {
    let mut answer = None;
    let modal = Modal::new(egui::Id::unique("confirm")).backdrop_color(Color32::from_black_alpha(140));
    let shown = modal.frame(Frame::window(&ctx.global_style())).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.horizontal(|ui| {
            ui.heading(title);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if cross(ui, "Close (Esc)").clicked() {
                    answer = Some(false);
                }
            });
        });
        ui.add_space(8.0);
        ui.add(egui::Label::new(question).wrap());
        ui.add_space(4.0);
        hint(ui, more);
        ui.add_space(16.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add(primary(yes).min_size(vec2(96.0, 30.0))).on_hover_text("Enter").clicked() {
                answer = Some(true);
            }
            if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 30.0))).clicked() {
                answer = Some(false);
            }
        });
    });
    // With the Tab key on something, Enter is for that.
    if ctx.memory(|memory| memory.focused().is_none()) && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
        answer = answer.or(Some(true));
    }
    if shown.should_close() {
        answer = Some(false);
    }
    answer
}

/// `targets`: how many photos would be exported. `details`: what a bug report needs.
pub fn show(
    ctx: &egui::Context,
    page: Page,
    options: &mut Options,
    presets: &mut Vec<Preset>,
    targets: usize,
    details: &str,
) -> Option<Answer> {
    let mut answer = None;
    let (title, width) = match page {
        Page::Paste(_) | Page::Follow(_) | Page::Labels | Page::Card | Page::Preset | Page::Version(_) | Page::Trash | Page::Panorama => return None,
        Page::Export if targets == 1 => ("Export this photo".to_owned(), 380.0),
        Page::Export => (format!("Export {targets} photos"), 380.0),
        // The margins of the window and of the dialog.
        Page::Shortcuts => ("Keyboard shortcuts".to_owned(), (ctx.content_rect().width() - 80.0).clamp(280.0, 680.0)),
        Page::News => ("What’s new".to_owned(), 480.0),
        Page::About => ("About".to_owned(), 420.0),
        Page::License => ("License".to_owned(), (ctx.content_rect().width() - 80.0).clamp(280.0, 540.0)),
    };
    // Enter in the field for the file size ends typing, and must not export as well.
    let typing = ctx.memory(|memory| memory.focused().is_some());
    let modal = Modal::new(egui::Id::unique("page")).backdrop_color(Color32::from_black_alpha(140));
    let shown = modal.frame(Frame::window(&ctx.global_style())).show(ctx, |ui| {
        ui.set_width(width);
        ui.horizontal(|ui| {
            ui.heading(title);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if cross(ui, "Close (Esc)").clicked() {
                    answer = Some(Answer::Close);
                }
            });
        });
        ui.add_space(12.0);
        let room = (ctx.content_rect().height() - 180.0).max(120.0);
        match page {
            Page::Export => {
                let height = room.min(ui.available_height().max(120.0));
                egui::ScrollArea::vertical().max_height(height).show(ui, |ui| {
                    ui.set_width(width);
                    export_presets(ui, options, presets);
                    export_options(ui, options);
                    file_name(ui, options);
                    ui.add_space(6.0);
                    let about = "Where the photo was taken, if the camera wrote it down";
                    ui.checkbox(&mut options.location, "Include location").on_hover_text(about);
                });
                ui.add_space(18.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let next = if targets == 1 { "Save as…" } else { "Choose a folder…" };
                    let button = primary(next).min_size(vec2(96.0, 30.0));
                    if ui.add(button).on_hover_text("Enter").clicked() {
                        answer = Some(Answer::Export);
                    }
                    if ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 30.0))).clicked() {
                        answer = Some(Answer::Close);
                    }
                });
            }
            Page::Paste(_) | Page::Follow(_) | Page::Labels | Page::Card | Page::Preset | Page::Version(_) | Page::Trash | Page::Panorama => {}
            Page::Shortcuts => {
                egui::ScrollArea::vertical().max_height(room).min_scrolled_height(room).show(ui, shortcuts);
            }
            Page::News => {
                let room = room.min(480.0);
                egui::ScrollArea::vertical().max_height(room).min_scrolled_height(room).show(ui, news);
            }
            Page::About => {
                egui::ScrollArea::vertical().max_height(room).min_scrolled_height(room).show(ui, |ui| {
                    answer = answer.or(about(ui, details));
                });
            }
            Page::License => {
                let room = room.min(480.0);
                egui::ScrollArea::vertical().max_height(room).min_scrolled_height(room).show(ui, |ui| {
                    // Git may have given its lines the ends that Windows uses.
                    ui.add(egui::Label::new(LICENSE.replace('\r', "")).wrap());
                });
            }
        }
    });
    let enter = !typing && !shown.any_popup_open && ctx.input(|i| i.key_pressed(egui::Key::Enter));
    if page == Page::Export && enter {
        answer = answer.or(Some(Answer::Export));
    }
    if shown.should_close() {
        answer = Some(Answer::Close);
    }
    answer
}

/// Named options to choose from, and to add to.
fn export_presets(ui: &mut Ui, options: &mut Options, presets: &mut Vec<Preset>) {
    let id = egui::Id::unique("name of export preset");
    let mut naming: Option<String> = ui.data(|data| data.get_temp(id)).flatten();
    let chosen = presets.iter().position(|preset| preset.options == *options);
    ui.horizontal(|ui| {
        label(ui, "Preset");
        let shown = chosen.map_or("None", |i| &presets[i].name).to_owned();
        crate::controls::list("export preset").width(170.0).selected_text(shown).show_ui(ui, |ui| {
            for (i, preset) in presets.iter().enumerate() {
                if ui.selectable_label(chosen == Some(i), &preset.name).clicked() {
                    *options = preset.options.clone();
                    naming = None;
                }
            }
        });
        match chosen {
            Some(i) => {
                if ui.button("Delete").on_hover_text("Delete this preset. The options stay").clicked() {
                    presets.remove(i);
                }
            }
            None => {
                if ui.button("Save…").on_hover_text("Keep these options under a name").clicked() {
                    naming = Some(String::new());
                }
            }
        }
    });
    if chosen.is_some() {
        naming = None;
    }
    if let Some(name) = &mut naming {
        let is_open = ui.horizontal(|ui| {
            label(ui, "Name");
            let field = egui::TextEdit::singleline(name).id(id.with("field")).char_limit(40).desired_width(170.0);
            let field = ui.add(field);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let clean = name.trim().to_owned();
            let save = ui.add_enabled(!clean.is_empty(), egui::Button::new("Save")).clicked();
            if (save || enter) && !clean.is_empty() {
                let new = Preset { name: clean, options: options.clone() };
                // The same name means the same preset.
                match presets.iter_mut().find(|preset| preset.name.eq_ignore_ascii_case(&new.name)) {
                    Some(old) => *old = new,
                    None => presets.push(new),
                }
                return false;
            }
            if name.is_empty() && !field.has_focus() {
                field.request_focus();
            }
            true
        });
        if !is_open.inner {
            naming = None;
        }
    }
    ui.data_mut(|data| data.insert_temp(id, naming));
    ui.add_space(8.0);
}

/// What the files are called.
fn file_name(ui: &mut Ui, options: &mut Options) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        label(ui, "File name");
        let field = egui::TextEdit::singleline(&mut options.name).char_limit(120).hint_text("Like the photo");
        ui.add(field.desired_width(ui.available_width()));
    });
    ui.horizontal(|ui| {
        label(ui, "");
        for (part, name) in NAME_PARTS {
            if ui.small_button(name).on_hover_text(format!("Adds {part}")).clicked() {
                if !options.name.is_empty() && !options.name.ends_with([' ', '-', '_']) {
                    options.name.push(' ');
                }
                options.name.push_str(part);
            }
        }
    });
    if !options.name.is_empty() {
        let mut example = options.name.clone();
        for (part, value) in NAME_PARTS.map(|(part, _)| part).into_iter().zip(EXAMPLE) {
            example = example.replace(part, value);
        }
        hint(ui, &format!("For example {example}.{}", options.format.extensions()[0]));
    }
}

/// For each of [`NAME_PARTS`].
const EXAMPLE: [&str; 4] = ["DSC1234", "001", "2026-12-29", "Sony ILCE-7M4"];

fn export_options(ui: &mut Ui, options: &mut Options) {
    let names = Format::ALL.map(|format| format.name());
    let chosen = Format::ALL.iter().position(|format| *format == options.format);
    if let Some(i) = segments(ui, &names, chosen) {
        options.format = Format::ALL[i];
    }
    ui.add_space(4.0);
    hint(ui, match options.format {
        Format::Jpeg => "Small files that open everywhere",
        Format::Png => "8 bits per color, without loss. Large files",
        Format::Tiff => "16 bits per color, for more work in other programs. Very large files",
    });
    ui.add_space(10.0);

    const EDGES: [Option<u32>; 4] = [None, Some(3840), Some(2048), Some(1080)];
    ui.horizontal(|ui| {
        label(ui, "Size");
        let name = |edge: Option<u32>| match edge {
            None => "Full size".to_owned(),
            Some(edge) => format!("{edge} px long side"),
        };
        let custom = !EDGES.contains(&options.long_edge);
        let shown = if custom { "Custom".to_owned() } else { name(options.long_edge) };
        crate::controls::list("size").width(170.0).selected_text(shown).show_ui(ui, |ui| {
            for edge in EDGES {
                ui.selectable_value(&mut options.long_edge, edge, name(edge));
            }
            if ui.selectable_label(custom, "Custom").clicked() && !custom {
                options.long_edge = Some(1600);
            }
        });
    });
    if let Some(edge) = &mut options.long_edge {
        ui.horizontal(|ui| {
            label(ui, "Long side");
            ui.add(egui::DragValue::new(edge).range(16..=30_000).suffix(" px"));
        });
        ui.horizontal(|ui| {
            label(ui, "Sharpen").on_hover_text("For screens. Only if the photo gets smaller");
            let chosen = &mut options.sharpening;
            let list = crate::controls::list("sharpen").width(170.0);
            list.selected_text(chosen.name()).show_ui(ui, |ui| {
                for sharpening in Sharpening::ALL {
                    ui.selectable_value(chosen, sharpening, sharpening.name());
                }
            });
        });
    }
    ui.horizontal(|ui| {
        label(ui, "Colors");
        let list = crate::controls::list("space").width(170.0);
        list.selected_text(options.space.name()).show_ui(ui, |ui| {
            for space in Space::ALL {
                ui.selectable_value(&mut options.space, space, space.name());
            }
        });
    });
    match options.space {
        Space::Srgb => {}
        Space::ProPhoto if options.format == Format::Jpeg => {
            hint(ui, "Has too many colors for a JPEG: skies can get bands. Better as a TIFF");
        }
        Space::ProPhoto => {
            hint(ui, "All colors of the photo, for more editing. Many programs show it too pale");
        }
        _ => {
            hint(ui, "Has stronger colors than sRGB. For print shops and programs that ask for it");
        }
    }
    if options.format != Format::Jpeg {
        return;
    }
    match &mut options.max_kb {
        Some(kb) => {
            ui.horizontal(|ui| {
                label(ui, "At most");
                let speed = (f64::from(*kb) / 100.0).max(5.0);
                let field = egui::DragValue::new(kb).range(10..=100_000).speed(speed);
                let field = field.custom_formatter(|kb, _| file_size(kb)).custom_parser(read_file_size);
                let field = ui.add(field).on_hover_text("Type for example 15 MB or 800 KB");
                if field.dragged() && *kb >= 1000 {
                    *kb = (*kb + 50) / 100 * 100;
                }
            });
        }
        None => {
            let mut quality = f32::from(options.quality);
            let usual = f32::from(Options::default().quality);
            crate::controls::slider_to(ui, "Quality", &mut quality, 50.0..=100.0, 0, usual);
            options.quality = quality as u8;
        }
    }
    let mut limited = options.max_kb.is_some();
    let about = "Uses the best quality that fits";
    if ui.checkbox(&mut limited, "Limit file size").on_hover_text(about).changed() {
        options.max_kb = limited.then_some(1000);
    }
}

/// 1000 KB are 1 MB, like the export counts.
fn file_size(kb: f64) -> String {
    if kb < 1000.0 { format!("{kb:.0} KB") } else { format!("{} MB", kb.round() / 1000.0) }
}

/// What someone typed, in KB. Without a unit, small numbers are MB: nobody wants a photo of 15 KB.
fn read_file_size(text: &str) -> Option<f64> {
    let text = text.trim().to_lowercase();
    let (number, unit) = text.split_at(text.find(char::is_alphabetic).unwrap_or(text.len()));
    let number: String = number.chars().filter(|c| !c.is_whitespace()).collect();
    // Many languages write 1,5 instead of 1.5.
    let value: f64 = number.replace(',', ".").parse().ok().filter(|v| *v >= 0.0)?;
    let factor = match unit {
        // 1,500 KB or 1.500 KB
        "k" | "kb" | "kib" if number.split([',', '.']).nth(1).is_some_and(|end| end.len() == 3) => 1000.0,
        "k" | "kb" | "kib" => 1.0,
        "m" | "mb" | "mib" | "mega" | "megabyte" | "megabytes" => 1000.0,
        "g" | "gb" | "gib" => 1e6,
        "" if value < 100.0 => 1000.0,
        "" => 1.0,
        _ => return None,
    };
    Some(value * factor)
}

fn shortcuts(ui: &mut Ui) {
    ui.spacing_mut().item_spacing.x = 36.0;
    // In a narrow window the names would run into the keys.
    let count = if ui.available_width() < 600.0 { 1 } else { 2 };
    ui.columns(count, |columns| {
        for (i, (title, all)) in SHORTCUTS.iter().enumerate() {
            let ui = &mut columns[i % count];
            ui.label(RichText::new(*title).font(theme::strong(13.5)).color(BRIGHT));
            ui.add_space(2.0);
            for (what, keys) in *all {
                let size = vec2(ui.available_width(), 21.0);
                let (row, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                let y = row.center().y;
                let font = theme::font(13.0);
                ui.painter().text(pos2(row.left(), y), Align2::LEFT_CENTER, what, font.clone(), TEXT);
                ui.painter().text(pos2(row.right(), y), Align2::RIGHT_CENTER, system::keys(keys), font, MUTED);
            }
            ui.add_space(14.0);
        }
    });
}

/// A piece of the changelog, as it is drawn.
#[derive(Debug, PartialEq)]
enum Piece {
    Version(String),
    Kind(String),
    Item(String),
    Text(String),
}

/// The changelog is Markdown, but only headings, lists, bold words and sentences that go on in the next line.
fn pieces(news: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    // A line that is neither a heading nor a new item belongs to what is above it, until an empty line.
    let mut goes_on = false;
    for line in news.lines().skip_while(|line| !line.starts_with("## ")) {
        let text = line.trim();
        let before = goes_on;
        goes_on = false;
        if let Some(version) = text.strip_prefix("## ") {
            pieces.push(Piece::Version(version.to_owned()));
        } else if let Some(kind) = text.strip_prefix("### ") {
            pieces.push(Piece::Kind(kind.to_owned()));
        } else if let Some(item) = line.strip_prefix("- ") {
            pieces.push(Piece::Item(item.trim().to_owned()));
            goes_on = true;
        } else if !text.is_empty() {
            match pieces.last_mut() {
                Some(Piece::Item(above) | Piece::Text(above)) if before => {
                    above.push(' ');
                    above.push_str(text);
                }
                _ => pieces.push(Piece::Text(text.to_owned())),
            }
            goes_on = true;
        }
    }
    pieces
}

/// The words of a line and whether they are bold: `**` switches, and the signs of Markdown go away.
fn words(line: &str) -> Vec<(bool, String)> {
    const STAR: &str = "\u{1}";
    let line = line.replace("\\*", STAR).replace('`', "");
    let parts = line.split("**").enumerate();
    parts.map(|(i, part)| (i % 2 == 1, part.replace(STAR, "*"))).filter(|(_, part)| !part.is_empty()).collect()
}

fn news(ui: &mut Ui) {
    let line = |ui: &mut Ui, text: &str| {
        let mut job = egui::text::LayoutJob::default();
        for (bold, part) in words(text) {
            let (font, color) = if bold { (theme::strong(13.0), BRIGHT) } else { (theme::font(13.0), theme::TEXT) };
            job.append(&part, 0.0, egui::TextFormat::simple(font, color));
        }
        ui.add(egui::Label::new(job).wrap());
    };
    for piece in pieces(NEWS) {
        match piece {
            Piece::Version(version) => {
                ui.add_space(8.0);
                ui.label(RichText::new(version).font(theme::strong(16.0)).color(BRIGHT));
            }
            Piece::Kind(kind) => {
                ui.add_space(8.0);
                ui.label(RichText::new(kind).font(theme::strong(13.0)).color(ACCENT));
            }
            Piece::Item(text) => {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new("•").color(MUTED));
                    line(ui, &text);
                });
            }
            Piece::Text(text) => line(ui, &text),
        }
    }
}

fn about(ui: &mut Ui, details: &str) -> Option<Answer> {
    let mut answer = None;
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), egui::Sense::hover());
    icons::mark(ui.painter(), Rect::from_min_size(area.min + vec2(7.0, 2.0), vec2(40.0, 40.0)));
    let left = area.left() + 70.0;
    let name = theme::strong(18.0);
    ui.painter().text(pos2(left, area.top() + 13.0), Align2::LEFT_CENTER, "Latent", name, BRIGHT);
    let version = format!("Version {VERSION}");
    let small = theme::font(13.0);
    ui.painter().text(pos2(left, area.top() + 34.0), Align2::LEFT_CENTER, version, small, MUTED);
    ui.add_space(10.0);
    ui.label("A light, fast raw photo developer. Your photos stay on this computer and are never changed.");
    ui.add_space(12.0);
    ui.label(RichText::new("When something goes wrong").font(theme::strong(13.5)).color(BRIGHT));
    hint(ui, "Send these lines along with what you did. They don’t say anything about your photos.");
    ui.add_space(4.0);
    Frame::new().fill(theme::SUNKEN).corner_radius(theme::RADIUS).inner_margin(10).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(details).size(12.0)).wrap());
        });
    });
    ui.add_space(6.0);
    if ui.button("Copy details").clicked() {
        answer = Some(Answer::CopyDetails);
    }
    ui.add_space(12.0);
    ui.label(RichText::new("License").font(theme::strong(13.5)).color(BRIGHT));
    hint(
        ui,
        "Copyright (C) 2026 The Latent authors. Free software under the GNU General Public License, version 3. \
         It comes without any warranty.",
    );
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.button("Read the license").clicked() {
            answer = Some(Answer::License);
        }
        if ui.button("Get the source").on_hover_text(SOURCE).clicked() {
            answer = Some(Answer::Source);
        }
    });
    ui.add_space(4.0);
    hint(ui, SOURCE);
    ui.add_space(12.0);
    hint(
        ui,
        "Uses rawler (LGPL 2.1), a decoder from LibRaw for Nikon's High Efficiency raws (LGPL 2.1), parts of \
         x3f_tools for Sigma's raws (BSD, github.com/Kalpanika/x3f), lens data from lensfun (CC BY-SA 3.0, the \
         changed copy 4.0), film data from spektrafilm by Andrea Volpato (CC BY-SA 4.0, \
         github.com/andreavolpato/spektrafilm) and the fonts Hanken Grotesk and Noto Sans (OFL 1.1) \
         and Hack (MIT and Bitstream Vera). THIRD-PARTY.txt next to the program lists everything.",
    );
    answer
}

/// What a bug report needs, without names of files or people.
pub fn details(graphics: &str, camera: Option<&str>) -> String {
    let mut text = format!("Latent {VERSION}\nSystem: {}", std::env::consts::OS);
    if let Some(version) = system::version() {
        text += &format!(" {version}");
    }
    text += &format!("\nGraphics: {graphics}");
    if let Some(camera) = camera {
        text += &format!("\nCamera of the open photo: {camera}");
    }
    if let Some(crash) = crash::last() {
        text += &format!("\nLast crash: {crash}");
    }
    text
}

/// What the window shows before anything is open.
pub fn welcome(ui: &mut Ui, area: Rect, folders: &[PathBuf]) -> Option<Command> {
    let mut chosen = None;
    ui.painter().rect_filled(area, 0.0, CANVAS);
    let known: Vec<&PathBuf> = folders.iter().take(6).collect();
    let height = 330.0 + if known.is_empty() { 0.0 } else { 34.0 + 42.0 * known.len() as f32 };
    let size = vec2(400.0, height).min(area.size() - vec2(40.0, 20.0));
    let place = Rect::from_center_size(area.center() - vec2(0.0, 10.0), size);
    ui.scope_builder(UiBuilder::new().max_rect(place), |ui| {
        let (sign, _) = ui.allocate_exact_size(vec2(56.0, 56.0), egui::Sense::hover());
        icons::mark(ui.painter(), sign);
        ui.add_space(18.0);
        ui.label(RichText::new("Open a folder of photos").font(theme::strong(26.0)).color(BRIGHT));
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Raw files of nearly every camera, JPEG and PNG. Your files are never changed: \
                     edits are kept next to them.",
                )
                .color(MUTED)
                .size(14.0),
            )
            .wrap(),
        );
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            let size = vec2(118.0, 34.0);
            if ui.add(primary("Open folder…").min_size(size)).on_hover_text(system::keys("Ctrl+Shift+O")).clicked() {
                chosen = Some(Command::OpenFolder);
            }
            let photo = egui::Button::new("Open photo…").min_size(size).fill(RAISED);
            if ui.add(photo).on_hover_text(system::keys("Ctrl+O")).clicked() {
                chosen = Some(Command::OpenPhoto);
            }
            ui.add_space(6.0);
            ui.label(RichText::new("or drop one here").color(MUTED));
        });
        ui.add_space(18.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let library = "All your photos in one place, with search, albums and keywords";
        for (icon, name, what, command) in [
            (Icon::Grid, "Library", library, Command::Library),
            (Icon::Card, "Copy from a camera card", "Every file is checked, and the card stays as it is", Command::Show(Page::Card)),
        ] {
            if entry(ui, icon, name, what).clicked() {
                chosen = Some(command);
            }
        }
        if known.is_empty() {
            return;
        }
        ui.add_space(22.0);
        ui.label(RichText::new("Recent folders").font(theme::strong(13.5)).color(TEXT));
        ui.add_space(4.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        for folder in known {
            let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy();
            let parent = folder.parent().map(short_name).unwrap_or_default();
            let response = entry(ui, Icon::Folder, &name, &parent);
            if response.on_hover_text(folder.display().to_string()).clicked() {
                chosen = Some(Command::Open(folder.clone()));
            }
        }
    });
    let corner = area.left_bottom() + vec2(16.0, -16.0);
    ui.painter().text(corner, Align2::LEFT_CENTER, format!("Latent {VERSION}"), theme::font(12.0), MUTED);
    chosen
}

/// One of the places to go to from the start page.
fn entry(ui: &mut Ui, icon: Icon, name: &str, what: &str) -> egui::Response {
    let (rect, response) = row(ui, 40.0, false);
    let symbol = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(18.0, 18.0));
    icons::paint(ui.painter(), symbol, icon, MUTED);
    let painter = ui.painter().with_clip_rect(rect.shrink(4.0));
    let left = rect.left() + 38.0;
    let color = if response.hovered() { BRIGHT } else { TEXT };
    painter.text(pos2(left, rect.top() + 13.0), Align2::LEFT_CENTER, name, theme::font(13.5), color);
    painter.text(pos2(left, rect.top() + 28.0), Align2::LEFT_CENTER, what, theme::font(11.5), MUTED);
    response
}

/// Puts a folder first in the list of those that were open lately.
pub fn remember(folders: &mut Vec<PathBuf>, folder: &Path) {
    const KEPT: usize = 8;
    folders.retain(|known| known != folder);
    folders.insert(0, folder.to_owned());
    folders.truncate(KEPT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_sizes_are_understood_in_kb_and_mb() {
        for (text, kb) in [
            ("15MB", 15_000.0),
            ("15 mb", 15_000.0),
            (" 1,5 MB ", 1500.0),
            ("0.5m", 500.0),
            ("800 KB", 800.0),
            ("50kb", 50.0),
            ("1,500 KB", 1500.0),
            ("1.500 kb", 1500.0),
            ("15", 15_000.0),
            ("2.5", 2500.0),
            ("800", 800.0),
            ("1000", 1000.0),
        ] {
            assert_eq!(read_file_size(text), Some(kb), "{text}");
        }
        for text in ["", "MB", "a lot", "15 pixels", "15 minutes", "-3 MB", "1.2.3 MB"] {
            assert_eq!(read_file_size(text), None, "{text}");
        }
        // What the field shows means the same when it is typed.
        for kb in [10.0, 999.0, 1000.0, 1234.0, 2500.0, 15_000.0, 100_000.0] {
            assert_eq!(read_file_size(&file_size(kb)), Some(kb));
        }
        assert_eq!([file_size(800.0), file_size(1000.0), file_size(2500.0)], ["800 KB", "1 MB", "2.5 MB"]);
    }

    #[test]
    fn the_newest_entry_of_the_changelog_is_this_version() {
        let first = NEWS.lines().find_map(|line| line.strip_prefix("## ")).unwrap();
        assert_eq!(first.split_whitespace().next(), Some(VERSION), "add {VERSION} to CHANGELOG.md");
    }

    #[test]
    fn the_changelog_is_read_as_sentences_not_as_lines() {
        let news = "# Title\n\nNot shown.\n\n## 1.2.0 (today)\n\nA round\nfor quality.\n\nAnother.\n\n### New\n\n\
                    - **Bold.** A sentence that\n  goes on, with HE\\* and `DCIM`.\n- Short.\n\n### Fixed\n- One.\n";
        let item = |text: &str| Piece::Item(text.to_owned());
        assert_eq!(pieces(news), [
            Piece::Version("1.2.0 (today)".to_owned()),
            Piece::Text("A round for quality.".to_owned()),
            Piece::Text("Another.".to_owned()),
            Piece::Kind("New".to_owned()),
            item("**Bold.** A sentence that goes on, with HE\\* and `DCIM`."),
            item("Short."),
            Piece::Kind("Fixed".to_owned()),
            item("One."),
        ]);
        let bold = |text: &str| (true, text.to_owned());
        let plain = |text: &str| (false, text.to_owned());
        assert_eq!(words("**Bold.** A sentence, with HE\\* and `DCIM`."), [bold("Bold."), plain(" A sentence, with HE* and DCIM.")]);
        assert_eq!(words("**Opens (HE and HE\\*) as raws**, with all."), [bold("Opens (HE and HE*) as raws"), plain(", with all.")]);
        assert_eq!(words("Plain."), [plain("Plain.")]);
        // Nothing of Markdown is left in what the program shows.
        for piece in pieces(NEWS) {
            let (Piece::Version(text) | Piece::Kind(text) | Piece::Item(text) | Piece::Text(text)) = piece;
            let shown: String = words(&text).into_iter().map(|(_, part)| part).collect();
            assert!(!shown.contains("**") && !shown.contains('`') && !shown.contains('\\'), "{shown}");
            assert!(!shown.starts_with(['-', '#', ' ']), "{shown}");
        }
    }

    #[test]
    fn everything_that_ships_says_where_the_source_is() {
        for text in [
            include_str!("../README.md"),
            include_str!("../data/tester-guide.txt"),
            include_str!("../data/tester-guide-mac.txt"),
            include_str!("../tools/third-party.py"),
        ] {
            assert!(text.contains(SOURCE), "{}", text.lines().next().unwrap());
        }
    }

    #[test]
    fn the_folder_that_was_open_last_comes_first() {
        let mut folders = Vec::new();
        for i in 0..12 {
            remember(&mut folders, Path::new(&format!("{}", i % 10)));
        }
        let names: Vec<_> = folders.iter().map(|folder| folder.to_str().unwrap()).collect();
        assert_eq!(names, ["1", "0", "9", "8", "7", "6", "5", "4"]);
    }
}
