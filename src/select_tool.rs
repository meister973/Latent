//! The buttons of the mask screen that find the subject, the sky or an object, and the field to type
//! the name of anything else.

use eframe::egui;

use crate::{
    controls::{self, hint, section},
    mask::How,
    select::Hint,
    select_ai::{Method, Model, Question},
    system,
};

/// How far around a click the object is for sure, in units of the longer side.
const CLICK: f32 = 0.004;

/// What a button asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wish {
    Subject,
    Background,
    Sky,
    Object,
    /// What was typed.
    Named,
}

const WISHES: [(Wish, &str, &str); 4] = [
    (Wish::Subject, "Subject", "Find what the photo is about"),
    (Wish::Background, "Background", "Everything but the subject"),
    (Wish::Sky, "Sky", "Find the sky"),
    (Wish::Object, "Object", OBJECT_HINT),
];
pub const OBJECT_HINT: &str = "Drag a box around it, or click it";

/// Where the answer goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    NewMask,
    /// A new part of this mask.
    Part(usize, How),
    /// Instead of this part of this mask.
    Instead(usize, usize),
}

/// Something to look for in the photo.
#[derive(Clone, Debug)]
pub struct Request {
    pub wish: Wish,
    pub question: Question,
    pub method: Method,
    pub place: Place,
}

impl Request {
    pub fn name(&self) -> &str {
        if let Question::Named { text, .. } = &self.question {
            return text;
        }
        WISHES.iter().find(|(wish, ..)| *wish == self.wish).map_or("", |(_, name, _)| *name)
    }
}

/// What goes on in the background.
#[derive(Clone, Copy, Default)]
pub struct Status {
    /// The share of a model that has arrived.
    pub downloading: Option<f32>,
    pub working: bool,
    pub names: Names,
}

/// Whether things can be found by their name here.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Names {
    #[default]
    Impossible,
    Slow,
    Fast,
}

impl Names {
    /// It takes a graphics card.
    pub fn on(device: &eframe::wgpu::Device) -> Self {
        use eframe::wgpu::DeviceType;
        match device.adapter_info().device_type {
            DeviceType::DiscreteGpu => Self::Fast,
            DeviceType::Cpu => Self::Impossible,
            _ => Self::Slow,
        }
    }
}

pub struct SelectTool {
    method: Method,
    /// For the app to answer.
    pub request: Option<Request>,
    /// For the app to download, or to take from a file.
    pub wanted: Option<(Model, bool)>,
    /// For the app to stop the download.
    pub unwanted: bool,
    /// What was asked for, but needs this first.
    waiting: Option<(Model, Wish, Place)>,
    /// The mask and the part of it that show an object, and how it was found.
    object: Option<(usize, usize, Hint)>,
    /// What was typed.
    text: String,
    /// This isn't in the photo.
    missing: String,
    /// The field is still wanted.
    back_to_field: bool,
    /// The GB of memory of this computer, if the best model could slow it down and the user hasn't
    /// said that it's fine.
    tight: Option<u64>,
}

impl SelectTool {
    pub fn new() -> Self {
        Self {
            method: Method::remembered(),
            request: None,
            wanted: None,
            unwanted: false,
            waiting: None,
            object: None,
            text: String::new(),
            missing: String::new(),
            back_to_field: false,
            tight: if cfg!(test) { None } else { system::little_memory() },
        }
    }

    /// For another photo: what was typed and how to look for things stays.
    pub fn for_next(self) -> Self {
        Self { method: self.method, text: self.text, tight: self.tight, ..Self::new() }
    }

    #[cfg(test)]
    pub fn type_name(&mut self, text: &str) {
        self.text = text.into();
    }

    /// Without what only is on some computers.
    #[cfg(test)]
    pub fn without_ai(&mut self) {
        self.method = Method::Plain;
    }

    /// The best model on a computer with so many GB.
    #[cfg(test)]
    pub fn best_with(&mut self, memory: u64) {
        (self.method, self.tight) = (Method::Best, Some(memory));
    }

    #[cfg(test)]
    pub fn method(&self) -> Method {
        self.method
    }

    /// One button for each wish. Returns the one that was clicked.
    pub fn buttons(ui: &mut egui::Ui, placing_object: bool) -> Option<Wish> {
        let on = WISHES.iter().position(|(wish, ..)| placing_object && *wish == Wish::Object);
        let names = WISHES.iter().map(|(_, name, hint)| (*name, *hint));
        controls::buttons(ui, names, on).map(|i| WISHES[i].0)
    }

    /// A field for the name of what to find. True when the user is done with it.
    pub fn field(&mut self, ui: &mut egui::Ui, status: Status) -> bool {
        if self.method == Method::Plain || status.names == Names::Impossible {
            return false;
        }
        ui.add_space(2.0);
        let hint = "Or type what: dog, red car, hands…";
        let field = egui::TextEdit::singleline(&mut self.text).hint_text(hint).char_limit(100);
        let response = ui.add(field.desired_width(f32::INFINITY));
        if std::mem::take(&mut self.back_to_field) {
            response.request_focus();
        }
        let done = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        done && !self.text.trim().is_empty()
    }

    /// What the field says.
    pub fn typed(&self, status: Status) -> Option<&str> {
        let works = self.method != Method::Plain && status.names != Names::Impossible;
        Some(self.text.trim()).filter(|text| works && !text.is_empty())
    }

    /// There is no such thing. Returns what to tell the user.
    pub fn nothing_found(&mut self, asked: &Request) -> String {
        match &asked.question {
            Question::Named { text, insist: false } => {
                self.missing.clone_from(text);
                self.back_to_field = true;
                format!("Found no {text}. Press Enter again to select what comes closest")
            }
            Question::Named { text, .. } => format!("Found nothing like {text}"),
            Question::Sky => "Found no sky".into(),
            Question::Object(_) => "Found no object there".into(),
            Question::Subject => "Found no subject".into(),
        }
    }

    /// The choice between AI and other ways.
    pub fn choice(&mut self, ui: &mut egui::Ui) {
        let before = self.method;
        controls::list("select with")
            .selected_text(self.method.name())
            .width(120.0)
            .show_ui(ui, |ui| {
                for method in Method::ALL {
                    let hint = match method {
                        Method::Plain => "Small and fast, for photos where things stand out",
                        Method::Ai => "Runs on this computer. Nothing is sent anywhere",
                        Method::Best => {
                            "For the subject: takes some seconds and 3 GB of memory while it works"
                        }
                    };
                    ui.selectable_value(&mut self.method, method, method.name()).on_hover_text(hint);
                }
            })
            .response
            .on_hover_text("How to find the subject, the sky and objects");
        if self.method != before {
            self.waiting = None;
            self.method.remember();
        }
    }

    /// What it is doing, or what it needs first. Returns a wish that can go on.
    pub fn progress(&mut self, ui: &mut egui::Ui, status: Status) -> Option<(Wish, Place)> {
        if let Some(done) = status.downloading {
            ui.add(egui::ProgressBar::new(done).desired_height(6.0));
            ui.horizontal(|ui| {
                hint(ui, "Getting the AI model…");
                self.unwanted |= ui.small_button("Stop").clicked();
            });
        } else if status.working {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.weak("Looking at the photo…");
            });
        }
        let (model, wish, place) = self.waiting?;
        if status.downloading.is_some() {
            return None;
        }
        if let (Model::SubjectBest, Some(memory)) = (model, self.tight) {
            return self.warn(ui, memory).then(|| {
                self.waiting = None;
                (wish, place)
            });
        }
        let megabytes = (model.download_bytes() as f64 / 1e6).round();
        ui.add_space(4.0);
        hint(ui, &format!("This needs an AI model, a download of {megabytes} MB. Only once."));
        if model == Model::Named {
            hint(ui, match status.names {
                Names::Fast => "It runs on the graphics card and needs up to 1 GB of its memory.",
                _ => "It is made for strong graphics cards, so it will be slow on this computer.",
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Download").clicked() {
                self.wanted = Some((model, false));
            }
            if model == Model::Named {
                let hint = "Choose sam3.1_multiplex_fp16.safetensors, for example from ComfyUI";
                if ui.button("I have it").on_hover_text(hint).clicked() {
                    self.wanted = Some((model, true));
                }
                if ui.button("Cancel").clicked() {
                    self.waiting = None;
                }
                return;
            }
            if ui.button("Without AI").on_hover_text("Less exact").clicked() {
                self.method = Method::Plain;
                self.method.remember();
            }
        });
        ui.add_space(4.0);
        self.method.eq(&Method::Plain).then(|| {
            self.waiting = None;
            (wish, place)
        })
    }

    /// Before the best model fills a small memory. True once the user has decided.
    fn warn(&mut self, ui: &mut egui::Ui, memory: u64) -> bool {
        ui.add_space(4.0);
        hint(ui, &format!(
            "The best quality needs about 3 GB of memory for some seconds. This computer has {memory} GB, so \
             it may get slow. Closing other programs helps."
        ));
        let decided = ui.horizontal(|ui| {
            let smaller = ui.button("Use normal AI").on_hover_text("Edges are a bit less exact").clicked();
            if smaller {
                self.method = Method::Ai;
                self.method.remember();
            }
            let anyway = ui.button("Use it anyway").on_hover_text("Doesn’t ask again until Latent is closed").clicked();
            if anyway {
                self.tight = None;
            }
            smaller || anyway
        });
        ui.add_space(4.0);
        decided.inner
    }

    /// Whether this can be asked now. If not, the user is asked to download what is missing, or
    /// whether there is enough memory.
    pub fn is_possible(&mut self, wish: Wish, place: Place) -> bool {
        let missing = Model::for_question(&self.question(wish, Hint::default()), self.method)
            .filter(|model| !model.is_here() || *model == Model::SubjectBest && self.tight.is_some());
        self.waiting = missing.map(|model| (model, wish, place));
        missing.is_none()
    }

    /// A model has arrived. Returns what was waiting for it.
    pub fn downloaded(&mut self, model: Model) -> Option<(Wish, Place)> {
        let (_, wish, place) = self.waiting.take_if(|(wanted, ..)| *wanted == model)?;
        Some((wish, place))
    }

    pub fn ask(&mut self, wish: Wish, place: Place, hint: Hint) {
        let question = self.question(wish, hint);
        self.missing.clear();
        self.request = Some(Request { wish, question, method: self.method, place });
    }

    fn question(&self, wish: Wish, hint: Hint) -> Question {
        match wish {
            Wish::Subject | Wish::Background => Question::Subject,
            Wish::Sky => Question::Sky,
            Wish::Object => Question::Object(hint),
            Wish::Named => {
                let text = self.text.trim().to_owned();
                Question::Named { insist: text == self.missing, text }
            }
        }
    }

    /// Something was found and is this part of this mask now.
    pub fn found(&mut self, mask: usize, part: usize, request: &Request) {
        if let Question::Object(hint) = &request.question {
            self.object = Some((mask, part, hint.clone()));
        }
    }

    /// The masks have other numbers now.
    pub fn forget_object(&mut self) {
        self.object = None;
    }

    /// The hint for the object in this part of this mask, if it can be changed.
    pub fn hint(&self, mask: usize, part: usize) -> Option<&Hint> {
        let (m, p, hint) = self.object.as_ref()?;
        ((*m, *p) == (mask, part)).then_some(hint)
    }

    /// Say about one more place whether it belongs to the object.
    pub fn add_point(&mut self, at: [f32; 2], belongs: bool) {
        let Some((mask, part, hint)) = &mut self.object else { return };
        hint.radius = CLICK;
        if belongs { &mut hint.inside } else { &mut hint.outside }.push(at);
        let (place, hint) = (Place::Instead(*mask, *part), hint.clone());
        self.ask(Wish::Object, place, hint);
    }
}

/// What the user means by dragging from one place to another. `small` is for clicks.
pub fn hint_from([from, to]: [[f32; 2]; 2], small: bool) -> Hint {
    if small {
        return Hint { inside: vec![from], radius: CLICK, ..Default::default() };
    }
    let place = |i: usize, f: fn(f32, f32) -> f32| f(from[i], to[i]).clamp(0.0, 1.0);
    let area = [place(0, f32::min), place(1, f32::min), place(0, f32::max), place(1, f32::max)];
    Hint { area: Some(area), radius: CLICK, ..Default::default() }
}

/// Room for the heading in front of the choice.
pub fn heading(ui: &mut egui::Ui, tool: &mut SelectTool) {
    section(ui, "New mask", |ui| tool.choice(ui));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn little_memory_is_a_question_only_for_the_best_model() {
        let mut tool = SelectTool::new();
        tool.best_with(8);
        for wish in [Wish::Subject, Wish::Background] {
            assert!(!tool.is_possible(wish, Place::NewMask), "it asks first, also when the model is here");
        }
        assert_eq!(tool.is_possible(Wish::Sky, Place::NewMask), Model::Sky.is_here());
        tool.tight = None;
        assert_eq!(tool.is_possible(Wish::Subject, Place::NewMask), Model::SubjectBest.is_here());
        tool.best_with(8);
        tool.method = Method::Ai;
        assert_eq!(tool.is_possible(Wish::Subject, Place::NewMask), Model::Subject.is_here());
    }
}
