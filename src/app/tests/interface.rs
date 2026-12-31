//! What the mouse and the keys do to the window: shortcuts, sliders, menus, selections and what is remembered.

use super::*;

/// What Windows says while AltGr is held.
const ALT_GR: Modifiers = Modifiers { alt: true, ctrl: true, shift: false, mac_cmd: false, command: true };

impl Window {
    /// With one photo of this color and size.
    fn with_photo(name: &str, color: [u8; 3], [width, height]: [u32; 2]) -> Option<Self> {
        let mut window = Self::new(name, 0)?;
        image::RgbImage::from_pixel(width, height, image::Rgb(color)).save(window.folder.join("0.png")).unwrap();
        window.open_folder();
        window.settle();
        Some(window)
    }

    fn path(&self) -> PathBuf {
        self.app.document.as_ref().unwrap().path.clone()
    }

    fn photo(&self, i: usize) -> PathBuf {
        self.folder.join(format!("{i}.png"))
    }

    fn selected(&self) -> Vec<usize> {
        let number = |path: &PathBuf| path.file_stem().unwrap().to_str().unwrap().parse().unwrap();
        let mut all: Vec<usize> = self.app.selected.iter().map(number).collect();
        all.sort_unstable();
        all
    }

    fn zoom(&self) -> Option<f32> {
        self.app.document.as_ref().unwrap().zoom
    }

    /// As if Latent was started again, with what is in this file.
    fn restart(&mut self, settings: &Path, file: Option<PathBuf>) {
        self.app.keep_preferences();
        self.app = App::with(&self.ctx, self.app.gpu.clone(), rfd::FileDialog::new());
        self.app.restore(&self.ctx.clone(), Kept::load_from(Some(settings.to_owned())));
        self.app.start(&self.ctx.clone(), file);
        self.frame(vec![]);
    }

    /// The names of what was done to the open photo.
    fn steps(&mut self) -> Vec<String> {
        let path = self.path();
        self.app.library.photo(&path).history().steps
    }

    /// A place on the groove of the slider with this name, as a share of its length.
    fn groove(&self, name: &str, share: f32) -> Pos2 {
        let side = self.areas().side;
        pos2(egui::lerp(side.left() + 112.0..=side.right() - 66.0, share), self.find(name).y)
    }

    fn double_click(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at)]);
        self.frame(vec![]);
        for pressed in [true, false, true, false] {
            self.button(at, pressed);
        }
    }

    fn choose(&mut self, menu: &str, entry: &str) {
        self.click(self.find(menu));
        self.settle();
        self.click(self.find(entry));
        self.settle();
    }
}

#[test]
fn tab_does_not_take_the_shortcuts_away() {
    let Some(mut window) = Window::new("tab", 3) else { return };
    window.settle();
    window.key(Key::Tab);
    window.key(Key::Tab);
    window.settle();
    assert_eq!(window.ctx.memory(|memory| memory.focused()), None);
    window.key(Key::ArrowRight);
    window.key(Key::Num3);
    assert_eq!(window.open(), 1);
    assert_eq!(window.app.library.summary(&window.photo(1)).mark.rating, 3);
}

#[test]
fn a_typed_number_is_one_step() {
    let Some(mut window) = Window::new("typed", 2) else { return };
    window.settle();
    window.click(window.find("0.00"));
    window.settle();
    for letter in ["1", ".", "5"] {
        window.frame(vec![Event::Text(letter.into())]);
        window.settle();
        assert_eq!(window.edits().exposure, 0.0);
    }
    window.key(Key::Enter);
    window.settle();
    assert_eq!((window.edits().exposure, window.steps().len()), (1.5, 1));
    // A click on another photo ends typing, too, and that one stays as it was.
    window.click(window.find("+1.50"));
    window.settle();
    window.frame(vec![Event::Text("2".into())]);
    window.app.click(&window.ctx.clone(), Click::Open(window.photo(1)));
    window.wait_until_ready();
    window.settle();
    assert_eq!((window.open(), window.edits()), (1, Edits::default()));
}

#[test]
fn picking_a_color_does_not_go_through_a_menu() {
    let Some(mut window) = Window::with_photo("pick-menu", [140, 120, 100], [900, 600]) else { return };
    window.key(Key::W);
    assert!(window.app.picking_white);
    window.choose("Edit", "Select all photos");
    assert!(window.app.picking_white);
    assert_eq!(window.edits(), Edits::default());
    window.click(window.canvas().center());
    assert!(!window.app.picking_white);
    assert_ne!(window.edits(), Edits::default());
}

#[test]
fn the_frame_and_the_photo_are_turned_with_keys_while_cropping() {
    let Some(mut window) = Window::with_photo("crop-keys", [90; 3], [600, 400]) else { return };
    let path = window.path();
    window.key(Key::C);
    window.key(Key::X);
    let [w, h] = window.edits().crop.output_size([600.0, 400.0]);
    assert!(w < h, "{w} x {h}");
    assert_eq!(window.app.library.summary(&path).mark, Default::default());
    window.key(Key::X);
    let [w, h] = window.edits().crop.output_size([600.0, 400.0]);
    assert!(w > h, "{w} x {h}");
    window.key_with(Key::CloseBracket, Modifiers::COMMAND);
    assert!(window.app.crop_tool.is_some());
    assert_eq!(window.edits().crop.turns, 1);
    window.key_with(Key::OpenBracket, Modifiers::COMMAND);
    assert_eq!(window.edits().crop.turns, 0);
    window.key(Key::Escape);
    assert_eq!(window.edits().crop, Crop::default());
}

#[test]
fn a_double_click_on_a_slider_is_one_step_and_a_click_on_the_knob_is_none() {
    let Some(mut window) = Window::new("double", 1) else { return };
    let path = window.path();
    window.app.library.photo(&path).edits.exposure = 1.37;
    window.settle();
    assert_eq!(window.steps().len(), 1);
    let knob = window.groove("Exposure", (1.37 + 5.0) / 10.0);
    window.click(knob + vec2(3.0, 0.0));
    window.settle();
    assert_eq!((window.edits().exposure, window.steps().len()), (1.37, 1));

    window.double_click(window.groove("Exposure", 0.2));
    window.settle();
    assert_eq!((window.edits().exposure, window.steps().len()), (0.0, 2));
    window.key_with(Key::Z, Modifiers::COMMAND);
    assert_eq!(window.edits().exposure, 1.37);

    // One click beside it still goes there, after a moment as a step.
    window.click(window.groove("Exposure", 0.2));
    window.settle();
    assert!((window.edits().exposure + 3.0).abs() < 0.06, "{}", window.edits().exposure);
    assert_eq!(window.steps().len(), 2);
}

#[test]
fn alt_gr_types_brackets_instead_of_turning_the_photo() {
    let Some(mut window) = Window::with_photo("altgr", [90; 3], [600, 400]) else { return };
    window.key_with(Key::OpenBracket, ALT_GR);
    window.key_with(Key::CloseBracket, ALT_GR);
    window.key_with(Key::CloseBracket, ALT_GR);
    assert_eq!(window.edits(), Edits::default());
    window.key(Key::H);
    window.frame(vec![]);
    window.click(window.canvas().center());
    let before = window.edits().spots[0].radius;
    window.key_with(Key::OpenBracket, ALT_GR);
    assert!(window.edits().spots[0].radius < before);
}

#[test]
fn keys_stay_in_a_dialog() {
    let Some(mut window) = Window::with_photo("behind", [90; 3], [3000, 2000]) else { return };
    window.app.page = Some(Page::About);
    window.settle();
    window.key(Key::Space);
    assert_eq!(window.zoom(), None);
    window.app.document.as_mut().unwrap().zoom = Some(1.0);
    window.key(Key::F);
    assert_eq!(window.zoom(), Some(1.0));
    window.app.page = None;
    window.settle();
    window.key(Key::F);
    assert_eq!(window.zoom(), None);
}

#[test]
fn about_leads_to_the_license() {
    let Some(mut window) = Window::new("license", 1) else { return };
    window.settle();
    window.choose("Help", "About Latent");
    window.find("Get the source");
    window.find(pages::SOURCE);
    window.click(window.find("Read the license"));
    window.settle();
    assert_eq!(window.app.page, Some(Page::License));
    window.find("License");
    window.key(Key::Escape);
    window.settle();
    assert_eq!(window.app.page, None);
}

#[test]
fn the_open_photo_is_always_one_of_the_selected() {
    let Some(mut window) = Window::new("toggle", 5) else { return };
    let ctx = window.ctx.clone();
    for i in [4, 1] {
        window.app.click(&ctx, Click::Toggle(window.photo(i)));
    }
    assert_eq!((window.open(), window.selected()), (0, vec![0, 1, 4]));
    window.app.click(&ctx, Click::Toggle(window.photo(0)));
    window.frame(vec![]);
    assert_eq!((window.open(), window.selected()), (1, vec![1, 4]));
}

#[test]
fn a_notice_goes_away_on_time() {
    let Some(mut window) = Window::new("notice", 1) else { return };
    window.settle();
    window.app.say("Something", false);
    window.app.notice.as_mut().unwrap().since = Instant::now().checked_sub(NOTICE_TIME - Duration::from_secs(1)).unwrap();
    (0..5).for_each(|_| window.frame(vec![]));
    let next = window.output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
    assert!(next <= Duration::from_secs(1), "{next:?}");
}

#[test]
fn ctrl_with_plus_minus_and_0_zooms_the_photo_and_not_the_window() {
    let Some(mut window) = Window::with_photo("zoom-keys", [90; 3], [3000, 2000]) else { return };
    let press = |window: &mut Window, key| {
        window.key_with(key, Modifiers::COMMAND);
        window.settle();
        assert_eq!(window.ctx.zoom_factor(), 1.0);
        window.zoom()
    };
    let fit = window.app.document.as_ref().unwrap().shown;
    assert!((0.25..0.5).contains(&fit), "{fit}");
    assert_eq!(press(&mut window, Key::Equals), Some(0.5));
    assert_eq!(press(&mut window, Key::Plus), Some(0.67));
    assert_eq!(press(&mut window, Key::Minus), Some(0.5));
    assert_eq!(press(&mut window, Key::Num0), None);
    // Never smaller than the window, and no stars.
    assert_eq!(press(&mut window, Key::Minus), None);
    let path = window.path();
    assert_eq!(window.app.library.summary(&path).mark.rating, 0);
    // While cropping, all of the photo is shown.
    window.key(Key::C);
    assert_eq!(press(&mut window, Key::Equals), None);
}

#[test]
fn settings_are_pasted_whatever_else_was_copied() {
    let Some(mut window) = Window::new("paste-anything", 2) else { return };
    let path = window.path();
    window.app.library.photo(&path).edits.exposure = 1.5;
    window.frame(vec![Event::Copy]);
    let paste = |window: &mut Window, events: Vec<Event>| {
        let path = window.path();
        window.app.library.photo(&path).edits.exposure = 0.0;
        window.settle();
        let before = window.steps().len();
        for event in events {
            window.frame(vec![event]);
        }
        window.settle();
        assert_eq!((window.edits().exposure, window.steps().len()), (1.5, before + 1));
    };
    let v = |pressed| Event::Key { key: Key::V, physical_key: None, pressed, repeat: false, modifiers: Modifiers::COMMAND };
    // What egui makes of Ctrl+V with a text, with a picture, and with anything else.
    paste(&mut window, vec![Event::Paste("some text".into()), v(false)]);
    paste(&mut window, vec![Event::PasteImage(egui::ColorImage::filled([1, 1], Color32::RED).into()), v(false)]);
    paste(&mut window, vec![v(false)]);
}

#[test]
fn the_window_looks_like_the_last_time() {
    let Some(mut window) = Window::new("remembered", 3) else { return };
    let settings = window.folder.join("settings/preferences.json");
    window.app.kept = Kept::load_from(Some(settings.clone()));
    let photo = window.photo(1);
    window.app.mark(&[photo.clone()], Change::Rating(4));
    window.settle();
    window.click(window.find("Light"));
    window.app.strip.set_filter(filmstrip::Filter { stars: 3, unsure: true, ..Default::default() });
    window.app.strip.grid_size = 260.0;
    window.key(Key::G);
    window.settle();
    window.restart(&settings, None);
    assert!(!controls::is_open(&window.ctx, "Light", true));
    assert_eq!(window.app.strip.grid_size, 260.0);
    // Only masks to check: that was for then.
    assert_eq!(window.app.strip.usual_filter(), filmstrip::Filter { stars: 3, ..Default::default() });
    assert!(window.app.grid);
    window.open_folder();
    window.settle();
    assert!(window.app.grid && window.app.strip.shown().eq([&photo]));

    // A photo that is opened by itself is shown large, and that changes nothing for the next time.
    window.restart(&settings, Some(photo.clone()));
    assert!(!window.app.grid);
    window.restart(&settings, None);
    assert!(window.app.grid);
    window.app.open(&window.ctx.clone(), photo);
    assert!(!window.app.grid);
}

#[test]
fn the_place_of_the_window_is_the_one_without_filling_the_screen() {
    let Some(mut window) = Window::new("place", 1) else { return };
    let mut look = |at: Pos2, size, maximized, full| {
        let mut input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), ..Default::default() };
        let inside = Rect::from_min_size(at + vec2(0.0, 30.0), size);
        input.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo {
            outer_rect: Some(inside.with_min_y(at.y)),
            inner_rect: Some(inside),
            maximized: Some(maximized),
            fullscreen: Some(full),
            ..Default::default()
        });
        let app = &mut window.app;
        let _ = window.ctx.run_ui(input, |ui| app.update_place(ui.ctx()));
        app.place
    };
    let first = Place { at: Some([-900, 50]), size: [1000.0, 700.0], maximized: false };
    assert_eq!(look(pos2(-900.0, 50.0), vec2(1000.0, 700.0), false, false), first);
    let maximized = Place { maximized: !system::MAC, ..first };
    if !system::MAC {
        assert_eq!(look(pos2(-8.0, -8.0), vec2(1920.0, 1040.0), true, false), maximized);
    }
    assert_eq!(look(pos2(0.0, 0.0), vec2(1920.0, 1080.0), false, true), maximized);
}

#[test]
fn an_export_starts_where_the_last_one_went() {
    let Some(mut window) = Window::new("export-folder", 1) else { return };
    let photo = window.photo(0);
    let folder = window.folder.join("exports");
    std::fs::create_dir_all(&folder).unwrap();
    assert_eq!(first_folder_for(&photo, None), window.folder);
    for to in [folder.clone(), folder.join("one.jpg")] {
        window.app.export_folder = None;
        window.app.export = Some(batch::Progress::new(1));
        window.app.tx.send(Message::ExportFinished(Some(to))).unwrap();
        window.frame(vec![]);
        assert_eq!(first_folder_for(&photo, window.app.export_folder.clone()), folder);
    }
    // On a disk that isn't there anymore.
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(first_folder_for(&photo, window.app.export_folder.clone()), window.folder);
}

/// A file that is dropped on the window.
#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> std::result::Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

impl Window {
    /// Press one key without letting it go, or let it go. egui sends more presses while a key is held.
    fn hold(&mut self, key: Key, pressed: bool) {
        self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }]);
    }

    fn center(&self) -> Vec2 {
        self.app.document.as_ref().unwrap().center
    }

    fn marks(&self) -> [(u8, Flag); 3] {
        [0, 1, 2].map(|i| {
            let mark = self.app.library.summary(&self.photo(i)).mark;
            (mark.rating, mark.flag)
        })
    }
}

/// With photos of these sizes.
fn with_sizes(name: &str, sizes: &[[u32; 2]]) -> Option<Window> {
    let mut window = Window::new(name, 0)?;
    for (i, [width, height]) in sizes.iter().enumerate() {
        image::RgbImage::from_pixel(*width, *height, image::Rgb([90; 3])).save(window.photo(i)).unwrap();
    }
    window.open_folder();
    window.settle();
    Some(window)
}

#[test]
fn the_next_photo_shows_the_same_part() {
    let Some(mut window) = with_sizes("carried", &[[3000, 2000], [3000, 2000], [2000, 3000]]) else { return };
    window.key(Key::Space);
    let middle = window.canvas().center();
    window.drag(middle, middle + vec2(200.0, 100.0));
    let place = (window.zoom(), window.center());
    assert!(place.0 == Some(1.0) && place.1.x < 0.45, "{place:?}");
    window.key(Key::ArrowRight);
    window.wait_until_ready();
    window.settle();
    assert_eq!((window.zoom(), window.center()), place);
    // Over one that nobody waited for, and with another shape.
    window.key(Key::ArrowLeft);
    window.key(Key::ArrowRight);
    window.key(Key::ArrowRight);
    window.wait_until_ready();
    window.settle();
    assert_eq!((window.open(), window.zoom()), (2, Some(1.0)));
    // All of a photo stays all of it.
    window.key(Key::F);
    window.key(Key::ArrowLeft);
    window.wait_until_ready();
    window.settle();
    assert_eq!(window.zoom(), None);
    // From all photos, one is shown as a whole.
    window.key(Key::Space);
    window.key(Key::G);
    window.key(Key::ArrowLeft);
    window.key(Key::G);
    window.wait_until_ready();
    window.settle();
    assert_eq!((window.open(), window.zoom()), (0, None));
}

#[test]
fn a_zoom_from_a_preview_shows_the_same_part_of_the_finished_photo() {
    let Ok(gpu) = Gpu::headless() else { return };
    let image = |width: u32| gpu.upload_picture(image::RgbaImage::new(width, width / 2).into()).unwrap();
    let mut document = Harness::new().document;
    let carried = |zoom, long, exact| Some(Carried { zoom, long, exact, set: None });
    // 100% of a finished photo is 100% of the next one, even if that has another size.
    (document.zoom, document.carried) = (Some(1.0), carried(1.0, 6000.0, true));
    document.show(image(1500));
    assert_eq!(document.zoom, Some(4.0));
    document.finish(image(3000));
    assert_eq!(document.zoom, Some(1.0));
    // Of a preview it's only known how much of the photo was seen.
    document.image = None;
    (document.zoom, document.carried) = (Some(4.0), carried(4.0, 1500.0, false));
    document.finish(image(3000));
    assert_eq!(document.zoom, Some(2.0));
    // The user was faster.
    document.image = None;
    (document.zoom, document.carried) = (Some(1.0), carried(1.0, 3000.0, true));
    document.show(image(1500));
    document.zoom = Some(8.0);
    document.finish(image(3000));
    assert_eq!(document.zoom, Some(4.0));
}

#[test]
fn a_tool_stays_open_for_the_next_photo() {
    let Some(mut window) = with_sizes("tool-stays", &[[900, 600]; 3]) else { return };
    for (key, tool) in [(Key::C, Tool::Crop), (Key::H, Tool::Heal), (Key::M, Tool::Masks)] {
        window.key(key);
        assert_eq!(window.app.tool(), tool);
        // Two at once: the first one is never ready.
        window.key(Key::ArrowRight);
        window.key(Key::ArrowRight);
        assert_eq!(window.app.shown_tool(), tool);
        window.wait_until_ready();
        window.settle();
        assert_eq!((window.open(), window.app.tool()), (2, tool));
        assert_eq!(window.edits(), Edits::default());
        window.key(Key::Enter);
        assert_eq!(window.app.tool(), Tool::Edit);
        window.key(Key::ArrowLeft);
        window.key(Key::ArrowLeft);
        window.wait_until_ready();
        window.settle();
        assert_eq!((window.open(), window.app.tool()), (0, Tool::Edit));
    }
    // The size of the brush stays, too. Esc or a look at all photos ends it.
    window.key(Key::H);
    window.key(Key::ArrowRight);
    window.app.reopen.as_ref().unwrap();
    window.key(Key::Escape);
    window.wait_until_ready();
    window.settle();
    assert_eq!(window.app.tool(), Tool::Edit);
    window.key(Key::C);
    window.key(Key::G);
    window.key(Key::ArrowLeft);
    window.key(Key::G);
    window.wait_until_ready();
    window.settle();
    assert_eq!(window.app.tool(), Tool::Edit);
}

#[test]
fn tab_hides_the_panels_and_a_tool_brings_them_back() {
    let Some(mut window) = Window::with_photo("panels", [90; 3], [900, 600]) else { return };
    let narrow = window.canvas();
    window.key(Key::Tab);
    window.settle();
    assert_eq!(window.canvas().width(), window.size.x);
    assert!(window.canvas().height() > narrow.height() && window.try_find("Light").is_none());
    window.find("1 photo"); // what is below the photo stays
    window.key_with(Key::Tab, Modifiers::SHIFT);
    assert!(!window.app.panels);
    window.key(Key::M);
    window.settle();
    assert_eq!(window.canvas(), narrow);
    window.find("Masks");
}

#[test]
fn shift_marks_and_goes_on() {
    let Some(mut window) = Window::new("mark-and-go", 3) else { return };
    window.settle();
    // On an American keyboard this types an exclamation mark, and on a French one the digit.
    for key in [Key::Exclamationmark, Key::Num1] {
        let modifiers = Modifiers::SHIFT;
        window.frame(vec![Event::Key { key, physical_key: Some(Key::Num1), pressed: true, repeat: false, modifiers }]);
        window.frame(vec![]);
    }
    assert_eq!(window.open(), 2);
    window.key_with(Key::X, Modifiers::SHIFT);
    assert_eq!(window.marks(), [(1, Flag::None), (1, Flag::None), (0, Flag::Reject)]);
    assert!(window.app.notice.is_none());
    // Without anything around the photo, a notice says what was done.
    window.key(Key::ArrowLeft);
    window.wait_until_ready();
    window.key(Key::F11);
    window.key(Key::Num4);
    window.settle();
    window.find("4 stars");
    window.key_with(Key::Z, Modifiers::SHIFT);
    window.settle();
    window.find("Picked");
    assert_eq!((window.open(), window.marks()[1]), (2, (4, Flag::Pick)));
}

#[test]
fn a_slider_moves_slowly_with_shift_and_in_steps_with_keys() {
    let Some(mut window) = Window::with_photo("fine", [90; 3], [900, 600]) else { return };
    let from = window.groove("Exposure", 0.2);
    window.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    // It doesn't jump to the mouse, and 10 points are as much as 2 usually.
    window.drag(from, from + vec2(10.0, 0.0));
    window.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    window.settle();
    let slowly = window.edits().exposure;
    assert!((0.1..0.25).contains(&slowly), "{slowly}");
    assert_eq!(window.steps().len(), 1);

    window.frame(vec![Event::PointerMoved(window.groove("Contrast", 0.8))]);
    window.key(Key::ArrowUp);
    window.key(Key::ArrowUp);
    window.key(Key::ArrowUp);
    window.key(Key::ArrowDown);
    window.frame(vec![Event::PointerMoved(window.find("Exposure"))]);
    window.key(Key::ArrowDown);
    (0..60).for_each(|_| window.frame(vec![]));
    assert_eq!(window.edits().contrast, 2.0);
    assert!((slowly - window.edits().exposure - 0.05).abs() < 1e-3);
    assert_eq!(window.steps().len(), 2, "keys in a row are one step");
    // Not while the mouse is somewhere else.
    window.frame(vec![Event::PointerMoved(window.canvas().center())]);
    window.key(Key::ArrowUp);
    assert_eq!(window.edits().contrast, 2.0);
}

#[test]
fn space_moves_the_photo_while_a_brush_is_on_it() {
    let Some(mut window) = Window::with_photo("hand", [90; 3], [3000, 2000]) else { return };
    window.key(Key::H);
    window.key(Key::Space); // a tap still switches to 100%
    window.settle();
    assert_eq!(window.zoom(), Some(1.0));
    let (from, before) = (window.canvas().center(), window.center());
    window.frame(vec![Event::PointerMoved(from)]);
    window.hold(Key::Space, true);
    window.frame(vec![]);
    window.drag(from, from + vec2(150.0, 0.0));
    window.hold(Key::Space, false);
    window.settle();
    assert_eq!((window.zoom(), window.edits().spots.len()), (Some(1.0), 0));
    assert!((before.x - window.center().x - 150.0 / 3000.0).abs() < 1e-3);
    // Held for long without moving anything: that isn't a tap.
    window.hold(Key::Space, true);
    window.settle();
    window.hold(Key::Space, false);
    assert_eq!(window.zoom(), Some(1.0));
    // Then it paints again, and Space during that does nothing.
    window.frame(vec![Event::PointerMoved(from)]);
    window.button(from, true);
    window.hold(Key::Space, true);
    window.hold(Key::Space, false);
    window.button(from, false);
    window.settle();
    assert_eq!((window.zoom(), window.edits().spots.len()), (Some(1.0), 1));
}

#[test]
fn photos_are_selected_with_keys() {
    let Some(mut window) = Window::new("select-keys", 6) else { return };
    window.settle();
    window.key(Key::ArrowRight);
    for (key, open, selected) in [
        (Key::ArrowRight, 2, &[1, 2][..]),
        (Key::ArrowRight, 3, &[1, 2, 3]),
        (Key::ArrowLeft, 2, &[1, 2]),
        (Key::ArrowLeft, 1, &[]),
        (Key::ArrowLeft, 0, &[0, 1]),
    ] {
        window.key_with(key, Modifiers::SHIFT);
        assert_eq!((window.open(), window.selected()), (open, selected.to_vec()));
    }
    window.key_with(Key::A, Modifiers::COMMAND);
    assert_eq!(window.selected().len(), 6);
    window.key_with(Key::A, Modifiers::COMMAND | Modifiers::SHIFT);
    assert!(window.selected().is_empty());
    window.key(Key::G);
    window.settle();
    window.key_with(Key::End, Modifiers::SHIFT);
    assert_eq!((window.open(), window.selected().len()), (5, 6));
    window.key(Key::ArrowLeft);
    assert!(window.selected().is_empty());
}

#[test]
fn the_menu_of_a_thumbnail_is_about_that_photo() {
    let Some(mut window) = Window::new("thumbnail-menu", 4) else { return };
    window.settle();
    let first = window.path();
    window.app.library.photo(&first).edits.exposure = 1.0;
    window.settle();
    window.key(Key::G);
    window.settle();
    let mut choose = |photo: &str, entry: &str| {
        window.right_click(window.find(photo));
        window.settle();
        window.click(window.find_on_top(entry));
        window.settle();
        (window.open(), window.selected())
    };
    assert_eq!(choose("0.png", "Copy settings"), (0, vec![]));
    assert_eq!(choose("2.png", "Paste settings"), (2, vec![]));
    window.app.selected = [window.photo(1), window.photo(2)].into();
    let mut choose = |photo: &str, entry: &str| {
        window.right_click(window.find(photo));
        window.settle();
        window.click(window.find_on_top(entry));
        window.settle();
        (window.open(), window.selected())
    };
    assert_eq!(choose("1.png", "Paste settings to 2 photos"), (1, vec![1, 2]));
    // One that isn't selected is meant alone.
    assert_eq!(choose("3.png", "Albums and keywords…"), (3, vec![]));
    assert_eq!(window.app.page, Some(Page::Labels));
    let exposure = [0, 1, 2, 3].map(|i| window.app.library.photo(&window.photo(i)).edits.exposure);
    assert_eq!(exposure, [1.0, 1.0, 1.0, 0.0]);
}

#[test]
fn dropped_photos_are_selected() {
    let Some(mut window) = Window::new("dropped", 4) else { return };
    let drop = |window: &mut Window, files: &[PathBuf]| {
        let dropped_files = files.iter().map(|path| Arc::new(Dropped(path.clone())) as Arc<dyn egui::DroppedFile + Send + Sync>).collect();
        let app = &mut window.app;
        let _ = window.ctx.run_ui(RawInput { dropped_files, ..Default::default() }, |ui| {
            eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest());
        });
        window.settle();
        (window.open(), window.selected())
    };
    let photo = |i: usize| window.folder.join(format!("{i}.png"));
    let [one, two, three] = [1, 2, 3].map(photo);
    assert_eq!(drop(&mut window, &[two.clone(), three]), (2, vec![2, 3]));
    assert_eq!(drop(&mut window, &[one]), (1, vec![]));
    let elsewhere = window.folder.join("other/7.png");
    assert_eq!(drop(&mut window, &[two, elsewhere]), (2, vec![]));
    window.find("Opened only the photos of the first folder");
}

#[test]
fn the_tools_are_in_a_menu_and_what_cannot_be_seen_is_off() {
    let Some(mut window) = Window::with_photo("tools-menu", [90; 3], [900, 600]) else { return };
    window.choose("Tools", "Heal");
    assert_eq!(window.app.tool(), Tool::Heal);
    window.click(window.canvas().center());
    window.settle();
    assert_eq!(window.edits().spots.len(), 1);
    let shown = |window: &Window| window.app.heal_tool.as_ref().unwrap().shows_marks();
    assert!(shown(&window));
    window.choose("Tools", "Show the mask or spots");
    assert!(!shown(&window));
    window.choose("Tools", "Delete the mask or spot");
    assert_eq!(window.edits().spots.len(), 0);
    window.choose("View", "Before and after");
    window.key(Key::Y);
    assert_eq!(window.app.split, None);
    window.key(Key::Escape);
    window.settle();
    assert_eq!(window.app.tool(), Tool::Edit);
    window.key(Key::Y);
    assert!(window.app.split.is_some());
    window.key_with(Key::J, Modifiers::COMMAND);
    assert!(!window.app.clipping);
}

#[test]
fn every_shortcut_of_the_menus_is_in_the_list() {
    let menus = include_str!("../../menu.rs").split("/// Collects what is chosen").nth(1).unwrap();
    let all: String = menu::SHORTCUTS.iter().flat_map(|(_, rows)| rows.iter()).map(|(_, keys)| format!(" {keys} ")).collect();
    // The texts behind the names of the entries.
    let keys = shortcuts_in(menus);
    assert!(keys.len() > 25, "{keys:?}");
    for key in keys {
        assert!(all.contains(&format!(" {key} ")), "{key} isn't in the list");
    }
}

/// Everything in quotes that looks like a shortcut.
fn shortcuts_in(code: &str) -> Vec<&str> {
    let is_key = |text: &&str| {
        let last = text.rsplit('+').next().unwrap_or("");
        let is_single = text.len() == 1 && text.bytes().all(|b| b.is_ascii_uppercase() || b"[]".contains(&b));
        is_single || text.starts_with("Ctrl+") && last.len() == 1 || ["Tab", "F1", "F11", "Delete", "→", "←"].contains(text)
    };
    code.lines().filter(|line| line.contains("Command::")).flat_map(|line| line.split('"').skip(1).step_by(2)).filter(is_key).collect()
}

#[test]
fn dragging_beside_the_frame_turns_the_photo() {
    let Some(mut window) = Window::with_photo("turn-by-hand", [90; 3], [900, 600]) else { return };
    window.key(Key::C);
    window.settle();
    // From the left of the middle upwards is clockwise.
    let middle = window.canvas().center();
    let from = pos2(window.canvas().left() + 4.0, middle.y);
    let away = middle.x - from.x;
    let to = middle - Vec2::angled(10f32.to_radians()) * away;
    window.drag(from, to);
    window.settle();
    let crop = window.edits().crop;
    assert!((crop.angle - 10.0).abs() < 0.5, "{crop:?}");
    assert!(crop.fits([900.0, 600.0]) && window.steps().len() == 1);
    // As far as it goes, and back to where it was, with the same frame as at first.
    window.drag(from, middle + vec2(0.0, -away));
    window.settle();
    assert_eq!(window.edits().crop.angle, crate::crop::MAX_ANGLE);
    window.click(window.find("Reset"));
    window.settle();
    assert_eq!(window.edits(), Edits::default());
}

#[test]
fn shift_keeps_the_shape_of_the_frame() {
    let Some(mut window) = Window::with_photo("shape", [90; 3], [900, 600]) else { return };
    window.key(Key::C);
    window.settle();
    let canvas = window.canvas().shrink(24.0);
    let size = canvas.width().min(canvas.height() * 1.5);
    let corner = canvas.center() + vec2(size, size / 1.5) / 2.0;
    let shape = |window: &mut Window| {
        let [w, h] = window.edits().crop.output_size([900.0, 600.0]);
        w as f32 / h as f32
    };
    window.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    window.drag(corner, corner - vec2(200.0, 20.0));
    window.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    assert_ne!(window.edits(), Edits::default());
    assert!((shape(&mut window) - 1.5).abs() < 0.01);
}

#[test]
fn a_section_can_be_switched_off_for_a_moment() {
    let Some(mut window) = Window::with_photo("section", [100; 3], [900, 600]) else { return };
    let path = window.path();
    let edits = &mut window.app.library.photo(&path).edits;
    (edits.exposure, edits.black_white) = (2.0, true);
    window.settle();
    let shown = |window: &mut Window| window.picture().get_pixel(500, 300).0[0];
    let bright = shown(&mut window);
    // Next to the buttons for auto and reset.
    let row = window.find("Light").y;
    let eye = pos2(window.find("Auto").x - 64.0, row);
    window.frame(vec![Event::PointerMoved(eye)]);
    window.button(eye, true);
    window.settle();
    let plain = shown(&mut window);
    window.button(eye, false);
    window.settle();
    assert!((98..=102).contains(&plain) && bright > 150, "{plain} {bright}");
    assert_eq!((shown(&mut window), window.edits().exposure, window.steps().len()), (bright, 2.0, 1));
}

#[test]
fn a_section_is_reset_without_the_others() {
    use panel::Section;
    let changed: Edits = {
        let mut edits = Edits { exposure: 1.0, vibrance: 5.0, noise: 9.0, clarity: 3.0, ..Default::default() };
        edits.calibration.hue[1] = 7.0;
        edits.point_colors.push(PointColor::default());
        edits
    };
    let mut all = changed.clone();
    for section in [
        Section::Light, Section::Color, Section::Curve, Section::Mixer, Section::PointColor,
        Section::Grading, Section::Detail, Section::Effects, Section::Lens, Section::Calibration,
    ] {
        section.reset(&mut all);
    }
    assert_eq!(all, Edits::default());
    let mut light = changed.clone();
    Section::Light.reset(&mut light);
    assert_eq!(light, Edits { exposure: 0.0, ..changed });
}

#[test]
fn how_an_older_version_worked_is_nothing_to_reset() {
    use panel::Section;
    let old = Edits { clip_highlights: true, plain_regions: true, plain_sharpness: true, plain_color: true, fixed_basics: true, ..Default::default() };
    // The button to hold does the same for a moment.
    let mut edits = Edits { highlights: -50.0, noise: 9.0, ..old.clone() };
    Section::Light.reset(&mut edits);
    Section::Detail.reset(&mut edits);
    assert_eq!(edits, old);

    let Some(mut window) = Window::with_photo("old-flags", [100; 3], [900, 600]) else { return };
    let path = window.path();
    // Whether there is a dot behind the title.
    let has_dot = |window: &mut Window, title: &str| {
        let row = window.reveal(title);
        window.output.shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Circle(dot) => dot.radius == 2.5 && (dot.center.y - row.y).abs() < 4.0 && (0.0..60.0).contains(&(dot.center.x - row.x)),
            _ => false,
        })
    };
    let changed = Edits { highlights: -50.0, noise: 9.0, ..old.clone() };
    // From the top of the panel to the bottom, because it only scrolls down.
    for (title, edits, expected) in [("Light", &old, false), ("Light", &changed, true), ("Detail", &changed, true), ("Detail", &old, false)] {
        window.app.library.photo(&path).edits = edits.clone();
        assert_eq!(has_dot(&mut window, title), expected, "{title}");
    }
}

impl Window {
    /// Until it is known that the open photo can't be developed.
    fn wait_until_failed(&mut self) {
        let start = Instant::now();
        while !matches!(self.app.document.as_ref().unwrap().state, State::Failed(_)) {
            assert!(start.elapsed().as_secs() < 20);
            self.frame(vec![]);
            thread::sleep(Duration::from_millis(1));
        }
        self.settle();
    }
}

#[test]
fn a_tool_does_not_wait_for_a_photo_that_cannot_be_opened() {
    let Some(mut window) = with_sizes("tool-failed", &[[900, 600]; 2]) else { return };
    std::fs::write(window.photo(1), "not a picture").unwrap();
    for key in [Key::C, Key::H, Key::M] {
        window.key(key);
        window.settle();
        assert_ne!(window.app.tool(), Tool::Edit);
        window.key(Key::ArrowRight);
        window.wait_until_failed();
        assert_eq!((window.open(), window.app.shown_tool()), (1, Tool::Edit));
        for text in ["Light", "Copy"] {
            window.find(text);
        }
        window.key(Key::ArrowLeft);
        window.wait_until_ready();
        window.settle();
    }
}

/// A DNG with a small JPEG, a large picture, and sensor data that nobody can read.
fn unreadable_raw(small: [u32; 2], large: [u32; 2]) -> Vec<u8> {
    let directory = |entries: &[(u16, u16, u32, u32)]| {
        let mut bytes = (entries.len() as u16).to_le_bytes().to_vec();
        for (tag, kind, count, value) in entries {
            bytes.extend([tag.to_le_bytes(), kind.to_le_bytes()].concat());
            bytes.extend([count.to_le_bytes(), value.to_le_bytes()].concat());
        }
        bytes.extend([0; 4]);
        bytes
    };
    const LONG: u16 = 4;
    // Kind, size, compression, how to read the colors, where it is and how long.
    let picture = |kind, [width, height]: [u32; 2], compression, colors, samples, start, bytes| {
        let values = [(254, kind), (256, width), (257, height), (258, 8), (259, compression), (262, colors), (273, start), (277, samples), (278, height), (279, bytes)];
        values.map(|(tag, value)| (tag, LONG, 1, value)).to_vec()
    };
    let jpeg = crate::export::jpeg(&image::RgbImage::from_pixel(small[0], small[1], image::Rgb([200, 100, 50])), 90, None).unwrap();
    let pixels = [50u8, 100, 200].repeat((large[0] * large[1]) as usize);
    let (raw, preview, list, names, start) = (300, 500, 700, 720, 800);
    let mut root = picture(1, small, 7, 6, 3, start, jpeg.len() as u32);
    root.extend([(271, 2, 5, names), (272, 2, 5, names), (330, LONG, 2, list), (50706, 1, 4, 0x0000_0401)]);
    root.sort_unstable();
    let mut file = b"II*\0\x08\0\0\0".to_vec();
    let mut put = |at: u32, bytes: &[u8]| {
        assert!(file.len() <= at as usize, "they overlap");
        file.resize(at as usize, 0);
        file.extend(bytes);
    };
    put(8, &directory(&root));
    put(raw, &directory(&picture(0, large, 9999, 32803, 1, start, 10)));
    put(preview, &directory(&picture(1, large, 1, 2, 3, start + jpeg.len() as u32, pixels.len() as u32)));
    put(list, &[raw, preview].map(u32::to_le_bytes).concat());
    put(names, b"Test\0");
    put(start, &[jpeg, pixels].concat());
    file
}

#[test]
fn a_raw_that_cannot_be_developed_shows_its_large_picture() {
    let Some(window) = Window::new("unreadable", 1) else { return };
    let path = window.folder.join("1.dng");
    std::fs::write(&path, unreadable_raw([1200, 40], [3000, 100])).unwrap();
    let load = |is_wanted: bool| {
        let events = std::sync::Mutex::new(Vec::new());
        let send = |event| {
            events.lock().unwrap().push(match event {
                LoadEvent::Preview(image) => image.width,
                LoadEvent::Failed(_) => 0,
                _ => panic!("nobody can read that"),
            });
            true
        };
        // Someone may have gone on to the next photo meanwhile.
        let asked = AtomicU64::new(0);
        load_guarded(&path, &window.app.gpu, &send, &|| asked.fetch_add(1, Ordering::Relaxed) == 0 || is_wanted);
        events.into_inner().unwrap()
    };
    assert_eq!(load(true), [1200, 3000, 0], "the small one first, and the reason last");
    assert_eq!(load(false), [1200, 0], "the large one takes a while");
}
