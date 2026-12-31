//! Small pictures of the open photo, one for each profile, preset or LUT in a list.
//!
//! They are made on other threads, and only for what is on the screen.

use std::{
    collections::HashMap,
    sync::{Arc, mpsc},
};

use eframe::egui::{self, ColorImage, TextureHandle};
use rayon::prelude::*;

use crate::{
    auto::Proxy,
    crop::Projection,
    display::{self, Display},
    edits::{Edits, Name},
    look::Look,
    mask::Here,
    raw::ColorParams,
    regions::Line,
    shelf,
};

/// Width and height in pixels.
const EDGE: usize = 80;
/// Pictures to keep, about 25 KB each.
const KEEP: usize = 200;

/// The middle of a photo, in linear camera colors.
pub struct Sample {
    pixels: Vec<([f32; 4], Line)>,
    color: ColorParams,
}

impl Sample {
    /// `to_stored` goes from units of the cropped photo, which has this `size`, to units of the
    /// stored one.
    pub fn new(proxy: &Proxy, to_stored: &Projection, size: [u32; 2]) -> Self {
        let [w, h] = size.map(|v| v.max(1) as f32);
        let square = [h.min(w) / w, h.min(w) / h];
        let at = |i: usize, half: usize| {
            let part = [i % EDGE, i / EDGE].map(|v| v as f32);
            let part = [part[0] + (half % 2) as f32 * 0.5, part[1] + (half / 2) as f32 * 0.5];
            let p = |c: usize| 0.5 + ((part[c] + 0.25) / EDGE as f32 - 0.5) * square[c];
            let place = to_stored.apply([p(0), p(1)]);
            (proxy.at(place), proxy.line_at(place))
        };
        let pixel = |i: usize| {
            let four: [([f32; 4], Line); 4] = std::array::from_fn(|half| at(i, half));
            let px = std::array::from_fn(|c| four.iter().map(|(px, _)| px[c]).sum::<f32>() / 4.0);
            (px, std::array::from_fn(|c| four.iter().map(|(_, line)| line[c]).sum::<f32>() / 4.0))
        };
        Self { pixels: (0..EDGE * EDGE).map(pixel).collect(), color: proxy.color() }
    }

    fn draw(&self, edits: &Edits, display: Option<&Display>) -> ColorImage {
        // Not through what the shelf keeps, or a long list would push out what the photo uses.
        let look = Look::with(&self.color, edits, shelf::read_look, shelf::read_lut);
        let draw = |(px, line): &([f32; 4], Line)| {
            display::color(display, look.to_srgb_with(*px, &Here::default().with(Some(*line))))
        };
        ColorImage::new([EDGE, EDGE], self.pixels.iter().map(draw).collect())
    }
}

/// Makes the settings to show from a key.
pub type Apply = fn(Name, &Edits) -> Edits;

pub struct Swatches {
    /// What the pictures are of.
    sample: Option<(Arc<Sample>, Edits, Apply)>,
    done: HashMap<Name, TextureHandle>,
    /// What the list has asked for since the last call of `start`.
    wanted: Vec<Name>,
    working: Option<mpsc::Receiver<(Name, ColorImage)>>,
    /// The monitor they are for.
    display: Option<Arc<Display>>,
}

impl Swatches {
    pub fn new() -> Self {
        Self { sample: None, done: HashMap::new(), wanted: Vec::new(), working: None, display: None }
    }

    /// Forgets all pictures if they are not of this. `sample` is only called then.
    pub fn show(&mut self, from: Edits, apply: Apply, sample: impl FnOnce() -> Sample) {
        let same = |(_, old, how): &(_, Edits, Apply)| {
            *old == from && std::ptr::fn_addr_eq(*how, apply)
        };
        if !self.sample.as_ref().is_some_and(same) {
            *self = Self::new();
            self.sample = Some((Arc::new(sample()), from, apply));
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Call it for everything that is visible.
    pub fn get(&mut self, key: Name) -> Option<egui::TextureId> {
        let found = self.done.get(&key).map(TextureHandle::id);
        if found.is_none() {
            self.wanted.push(key);
        }
        found
    }

    /// Takes the pictures that are ready and starts to make missing ones. Call it after the list.
    pub fn update(&mut self, ctx: &egui::Context) {
        let mut wanted = std::mem::take(&mut self.wanted);
        let display = display::chosen(ctx);
        if display != self.display {
            // What is being made is for the old one, too.
            (self.done, self.working, self.display) = (HashMap::new(), None, display.clone());
        }
        while let Some(working) = &self.working {
            match working.try_recv() {
                Ok((key, image)) => {
                    if self.done.len() >= KEEP {
                        self.done.clear();
                    }
                    let image = ctx.load_texture("swatch", image, egui::TextureOptions::LINEAR);
                    self.done.insert(key, image);
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.working = None,
            }
        }
        wanted.retain(|key| !self.done.contains_key(key));
        let Some((sample, from, apply)) = self.sample.clone().filter(|_| !wanted.is_empty()) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.working = Some(rx);
        let ctx = ctx.clone();
        rayon::spawn(move || {
            wanted.par_iter().for_each_with(tx, |tx, key| {
                // Fails if the list has moved on to something else.
                let _ = tx.send((*key, sample.draw(&apply(*key, &from), display.as_deref())));
                ctx.request_repaint();
            });
            // Once more, because the last picture can arrive before the channel closes.
            ctx.request_repaint();
        });
    }
}

impl Default for Swatches {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 90 x 60: red left, green in the middle, blue right.
    fn proxy() -> Proxy {
        let colors = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
        let image = image::RgbaImage::from_fn(90, 60, |x, _| image::Rgba(colors[x as usize / 30]));
        Proxy::from_picture(&image)
    }

    #[test]
    fn swatches_show_the_middle_of_the_crop() {
        let whole = Projection::from_corners(|p| p);
        let image = Sample::new(&proxy(), &whole, [90, 60]).draw(&Edits::default(), None);
        let at = |x: usize| image.pixels()[EDGE * EDGE / 2 + x].to_array();
        assert_eq!([at(5)[0], at(EDGE / 2)[1], at(EDGE - 5)[2]], [255; 3], "15 to 75 of 90");
        // Only the right third, turned by a quarter.
        let right = Projection::from_corners(|[x, y]| [1.0 - y / 3.0, x]);
        let image = Sample::new(&proxy(), &right, [60, 30]).draw(&Edits::default(), None);
        assert!(image.pixels().iter().all(|px| px.to_array() == [0, 0, 255, 255]));
    }

    #[test]
    fn missing_swatches_are_made_and_kept() {
        fn apply(_: Name, edits: &Edits) -> Edits {
            Edits { exposure: -100.0, ..edits.clone() }
        }
        let ctx = egui::Context::default();
        let whole = Projection::from_corners(|p| p);
        let sample = || Sample::new(&proxy(), &whole, [90, 60]);
        let (mut swatches, key) = (Swatches::new(), Name::new("a"));
        swatches.show(Edits::default(), apply, sample);
        let start = std::time::Instant::now();
        while swatches.get(key).is_none() {
            swatches.update(&ctx);
            assert!(start.elapsed().as_secs() < 20);
            std::thread::yield_now();
        }
        swatches.show(Edits::default(), apply, || panic!("still the same photo"));
        assert!(swatches.get(key).is_some());
        swatches.show(Edits { contrast: 9.0, ..Default::default() }, apply, sample);
        assert!(swatches.get(key).is_none(), "the settings changed");
        swatches.show(Edits::default(), apply, sample);
        while swatches.get(key).is_none() {
            swatches.update(&ctx);
            std::thread::yield_now();
        }
        display::choose(&ctx, crate::space::Space::P3.display());
        swatches.update(&ctx);
        assert!(swatches.get(key).is_none(), "the monitor changed");
    }
}
