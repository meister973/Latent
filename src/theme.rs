//! How everything looks: colors, type and sizes. Nothing else in the interface picks its own.
//!
//! All grays are neutral, because a tint around a photo changes how its colors look. The only color
//! is the amber of a darkroom's safelight, for what was changed and for the one thing to do next.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Margin, Shadow,
    Stroke, TextStyle, style::ScrollStyle, vec2,
};

/// Around the photo.
pub const CANVAS: Color32 = Color32::from_gray(32);
/// The panels and bars.
pub const PANEL: Color32 = Color32::from_gray(43);
/// Menus and dialogs, on top of the rest.
pub const RAISED: Color32 = Color32::from_gray(52);
/// Fields, grooves and the histogram: cut into a panel.
pub const SUNKEN: Color32 = Color32::from_gray(26);
pub const LINE: Color32 = Color32::from_gray(60);
pub const BUTTON: Color32 = Color32::from_gray(64);
pub const HOVER: Color32 = Color32::from_gray(78);
/// Empty grooves of sliders.
pub const GROOVE: Color32 = Color32::from_gray(72);
/// Around menus, dialogs and notices, and lines in them.
pub const EDGE: Color32 = Color32::from_gray(76);
/// Behind thumbnails, also with the mouse over them and when they are selected.
pub const CELL: Color32 = Color32::from_gray(54);
pub const CELL_HOVER: Color32 = Color32::from_gray(70);
pub const CELL_SELECTED: Color32 = Color32::from_gray(112);
/// The chosen one of several, and what is left of a progress bar.
pub const CHOSEN: Color32 = Color32::from_gray(92);
pub const TEXT: Color32 = Color32::from_gray(222);
pub const BRIGHT: Color32 = Color32::from_gray(250);
/// Labels and hints. Still readable on every background here.
pub const MUTED: Color32 = Color32::from_gray(165);
/// Symbols that don't say anything right now, like stars that aren't given.
pub const FAINT: Color32 = Color32::from_gray(108);
pub const ACCENT: Color32 = Color32::from_rgb(242, 166, 60);
pub const ON_ACCENT: Color32 = Color32::from_rgb(34, 21, 0);
pub const RED: Color32 = Color32::from_rgb(255, 122, 102);

/// Of buttons and the like. Things inside of others have less.
pub const RADIUS: u8 = 5;

const NORMAL: &str = "normal";
const STRONG: &str = "strong";
const KEYS: &str = "keys";
const LETTERS: &str = "letters";
const STRONG_LETTERS: &str = "strong letters";
const HACK: &str = "hack";
const ICONS: &str = "icons";

/// The text of the interface.
pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

/// The same, for titles.
pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(STRONG.into()))
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_fonts(fonts());
    ctx.all_styles_mut(style);
    // These keys are for the photo.
    ctx.options_mut(|options| options.zoom_with_keyboard = false);
}

/// One file has all weights. Its digits are equally wide, so numbers stand still while they change.
///
/// The list is Latent's own and not egui's, because that one puts Ubuntu-Light into the program, whose
/// license may not fit the GPL.
fn fonts() -> FontDefinitions {
    static FILE: &[u8] = include_bytes!("../data/fonts/HankenGrotesk.ttf");
    // Greek, Cyrillic and rare letters, made by tools/make-letters.py. Its small letters are higher than those
    // of Hanken Grotesk and its capitals hardly are, so this size is in between. The weights make lines that are as thick.
    static MORE: &[u8] = include_bytes!("../data/fonts/NotoSans.ttf");
    let mut fonts = FontDefinitions::empty();
    for (name, file, weight, scale) in [
        (NORMAL, FILE, 430.0, 1.0),
        (STRONG, FILE, 620.0, 1.0),
        (LETTERS, MORE, 430.0, 0.95),
        (STRONG_LETTERS, MORE, 565.0, 0.95),
    ] {
        let mut tweak = FontTweak { scale, ..Default::default() };
        tweak.coords.push("wght", weight);
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(file).tweak(tweak)));
    }
    // The signs of a Mac's keys (`system::keys`), which none of the others has.
    let keys = FontData::from_static(include_bytes!("../data/fonts/keys.ttf"));
    let hack = FontData::from_static(epaint_default_fonts::HACK_REGULAR);
    // As large as egui makes them.
    let icons = FontTweak { scale: 0.9, ..Default::default() };
    let icons = FontData::from_static(epaint_default_fonts::EGUI_ICONS).tweak(icons);
    for (name, font) in [(KEYS, keys), (HACK, hack), (ICONS, icons)] {
        fonts.font_data.insert(name.into(), Arc::new(font));
    }
    // What the first doesn't have comes from the next that has it.
    for (family, names) in [
        (FontFamily::Proportional, [NORMAL, KEYS, LETTERS, HACK, ICONS]),
        (FontFamily::Name(STRONG.into()), [STRONG, KEYS, STRONG_LETTERS, HACK, ICONS]),
        (FontFamily::Monospace, [HACK, KEYS, NORMAL, LETTERS, ICONS]),
    ] {
        fonts.families.insert(family, names.map(String::from).into());
    }
    fonts
}

fn style(style: &mut egui::Style) {
    style.text_styles = [
        (TextStyle::Small, font(11.5)),
        (TextStyle::Body, font(13.0)),
        (TextStyle::Button, font(13.0)),
        (TextStyle::Heading, strong(20.0)),
        (TextStyle::Monospace, FontId::monospace(12.0)),
    ]
    .into();

    let spacing = &mut style.spacing;
    spacing.item_spacing = vec2(6.0, 4.0);
    spacing.button_padding = vec2(9.0, 3.0);
    spacing.interact_size.y = 22.0;
    spacing.icon_width = 15.0;
    spacing.icon_width_inner = 9.0;
    spacing.icon_spacing = 7.0;
    spacing.menu_margin = Margin::same(5);
    spacing.window_margin = Margin::same(20);
    spacing.tooltip_width = 300.0;
    spacing.scroll = ScrollStyle { bar_width: 8.0, floating_width: 4.0, ..ScrollStyle::floating() };

    let visuals = &mut style.visuals;
    visuals.panel_fill = PANEL;
    visuals.window_fill = RAISED;
    visuals.window_stroke = Stroke::new(1.0, EDGE);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.extreme_bg_color = SUNKEN;
    visuals.faint_bg_color = LINE;
    visuals.weak_text_color = Some(MUTED);
    visuals.error_fg_color = RED;
    visuals.warn_fg_color = ACCENT;
    visuals.hyperlink_color = ACCENT;
    let shadow = Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(110) };
    (visuals.popup_shadow, visuals.window_shadow) = (shadow, shadow);
    // Also marks text in fields.
    visuals.selection.bg_fill = CHOSEN;
    visuals.selection.stroke = Stroke::new(1.0, BRIGHT);

    let widgets = &mut visuals.widgets;
    for (widget, fill, text) in [
        (&mut widgets.noninteractive, PANEL, TEXT),
        (&mut widgets.inactive, BUTTON, TEXT),
        (&mut widgets.hovered, HOVER, BRIGHT),
        (&mut widgets.active, CHOSEN, BRIGHT),
        (&mut widgets.open, HOVER, BRIGHT),
    ] {
        (widget.bg_fill, widget.weak_bg_fill) = (fill, fill);
        widget.bg_stroke = Stroke::NONE;
        widget.fg_stroke = Stroke::new(1.5, text);
        widget.corner_radius = CornerRadius::same(RADIUS);
        widget.expansion = 0.0;
    }
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// Everything in the source but comments, which is more than what is shown.
    fn signs_in(folder: &std::path::Path, signs: &mut BTreeSet<char>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                signs_in(&path, signs);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                for line in std::fs::read_to_string(&path).unwrap().lines() {
                    let line = if line.trim_start().starts_with("//") { "" } else { line };
                    let code = line.split(" // ").next().unwrap();
                    signs.extend(code.chars());
                    let codes = code.split("\\u{").skip(1).filter_map(|rest| rest.split_once('}'));
                    signs.extend(codes.filter_map(|(code, _)| char::from_u32(u32::from_str_radix(code, 16).ok()?)));
                }
            }
        }
    }

    #[test]
    fn no_sign_is_an_empty_box() {
        let ctx = egui::Context::default();
        apply(&ctx);
        let _ = ctx.run_ui(Default::default(), |_| {});
        let mut signs: BTreeSet<char> = "⌘⇧⌥⌃→←…’•×".chars().collect();
        signs_in(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut signs);
        // Other texts that the window shows.
        signs.extend(include_str!("../CHANGELOG.md").chars());
        signs.extend(crate::lensfun::choices().iter().flat_map(|choice| choice.name.chars()));
        signs.retain(|sign| !sign.is_control());
        assert!(signs.len() > 100, "{signs:?}");
        for font in [font(13.0), strong(13.0), FontId::monospace(12.0)] {
            let has = |sign: char| ctx.fonts_mut(|fonts| fonts.has_glyph(&font, sign));
            assert!(!has(char::MAX));
            let missing: String = signs.iter().filter(|&&sign| !has(sign)).collect();
            assert!(missing.is_empty(), "{:?} doesn't have {missing}", font.family);
        }
    }

    /// The font that draws each letter, for all that a kind of text has.
    fn drawn_by(ctx: &egui::Context, font: &FontId) -> BTreeMap<char, String> {
        let all = ctx.fonts_mut(|fonts| fonts.characters(&font.family).clone());
        all.into_iter().map(|(letter, names)| (letter, names[0].clone())).collect()
    }

    #[test]
    fn names_can_have_accents_and_be_greek_or_cyrillic() {
        let ctx = egui::Context::default();
        apply(&ctx);
        let _ = ctx.run_ui(Default::default(), |_| {});
        let names = [
            "Übergröße Çeşme Łódź Đà Nẵng",
            "Θεσσαλονίκη Αθήνα",
            "Ἀθῆναι ᾠδή",
            "Київ Щёлково Београд Қазақстан",
            "Ҷ Ɓ ɓ ₂",
        ];
        for font in [font(13.0), strong(13.0), FontId::monospace(12.0)] {
            for name in names {
                assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(&font, name)), "{:?}: {name}", font.family);
            }
        }
        // Hack is for programs: all its letters are equally wide, which looks odd in a name.
        for (font, own) in [(font(13.0), [NORMAL, LETTERS]), (strong(13.0), [STRONG, STRONG_LETTERS])] {
            let drawn_by = drawn_by(&ctx, &font);
            let modern = ('Α'..='Ρ').chain('Σ'..='ώ').chain('Ѐ'..='ԯ');
            for letter in names.iter().flat_map(|name| name.chars()).chain(modern) {
                let by = &drawn_by[&letter];
                assert!(own.contains(&by.as_str()), "{letter} in {:?} is drawn by {by}", font.family);
            }
            // The program's own texts and names in English look as they always did.
            for letter in ' '..='~' {
                assert_eq!(drawn_by[&letter], own[0], "{letter}");
            }
            for letter in "⌘⇧⌥⌃".chars() {
                assert_eq!(drawn_by[&letter], KEYS, "{letter}");
            }
        }
    }

    /// All 461 that only Ubuntu-Light had, without control codes and those that have no meaning of their own.
    #[test]
    fn letters_that_went_with_ubuntu_light_are_back() {
        let ranges = "180-18e 190-191 193-19c 19e-19f 1a2-1a3 1a5-1ae 1b1-1cc 1d5-1e5 1e8-1e9 1ec-1f9 200-217 21c-231 \
                      234-236 238-24f 292 2bc 2c9 311 474-475 48a-48f 49c-4a1 4a6-4a9 4b4-4b9 4bc-4bf 4c5-4c6 4c9-4ca \
                      4cd-4ce 1f00-1f15 1f18-1f1d 1f20-1f45 1f48-1f4d 1f50-1f57 1f59 1f5b 1f5d 1f5f-1f7d 1f80-1fb4 \
                      1fb6-1fc4 1fc6-1fd3 1fd6-1fdb 1fdd-1fef 1ff2-1ff4 1ff6-1ffe 2080-2089 2113 212e fb00 fb03-fb04";
        let code = |text| u32::from_str_radix(text, 16).unwrap();
        let letters: Vec<char> = ranges
            .split(' ')
            .map(|range| range.split_once('-').unwrap_or((range, range)))
            .flat_map(|(first, last)| code(first)..=code(last))
            .filter_map(char::from_u32)
            .collect();
        assert_eq!(letters.len(), 461);
        let ctx = egui::Context::default();
        apply(&ctx);
        let _ = ctx.run_ui(Default::default(), |_| {});
        for (font, by) in [(font(13.0), LETTERS), (strong(13.0), STRONG_LETTERS), (FontId::monospace(12.0), LETTERS)] {
            let drawn_by = drawn_by(&ctx, &font);
            let wrong: String = letters.iter().filter(|letter| drawn_by.get(letter).is_none_or(|name| name != by)).collect();
            assert!(wrong.is_empty(), "{:?} doesn't draw {wrong} with Noto Sans", font.family);
        }
    }
}
