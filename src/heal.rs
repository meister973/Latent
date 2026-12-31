//! Spots of a photo that are replaced by something from elsewhere in it.
//!
//! Part of what is saved with a photo: the rules at the top of `edits.rs` apply here too. Places are
//! in units of the upright photo before cropping. What to do for a spot is worked out here, on
//! pixels as the file stores them; `gpu.rs` gets these from the graphics card and puts them back.

use std::{fmt, ops::Deref, sync::Arc};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    inpaint::{self, Method, Piece, Pixel, Shift},
    raw::Flips,
};

/// For spots that are new. Those in files keep theirs, or they would look different one day.
pub const NEWEST: Method = Method::Edges;

/// More than anybody has patience for. Protects against damaged files.
pub const MAX_SPOTS: usize = 1000;
const MAX_RADIUS: f32 = 0.5;
/// How many pixels around a spot are looked at, unless the spot itself is larger.
const MOST_PIXELS: f32 = 4e6;

/// All spots of a photo, in the order they were made. Cheap to clone.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Spots(Arc<Vec<Spot>>);

impl Spots {
    pub fn new(spots: Vec<Spot>) -> Self {
        Self(Arc::new(spots))
    }

    /// To change them. Other clones stay as they are.
    pub fn edit(&mut self) -> &mut Vec<Spot> {
        Arc::make_mut(&mut self.0)
    }

    pub fn sanitized(mut self) -> Self {
        if !self.is_empty() {
            let spots = self.edit();
            spots.retain(|spot| !spot.dabs.is_empty() && spot.radius > 0.0);
            spots.truncate(MAX_SPOTS);
            spots.iter_mut().for_each(Spot::sanitize);
        }
        self
    }

    /// Whether any of them is removed in a way that Latent didn't know before version 1.4.
    pub fn have_new_methods(&self) -> bool {
        self.iter().any(|spot| spot.repair == Repair::Remove && spot.method != Method::First)
    }
}

impl Deref for Spots {
    type Target = [Spot];

    fn deref(&self) -> &[Spot] {
        &self.0
    }
}

impl PartialEq for Spots {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

impl fmt::Debug for Spots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Repair {
    /// Puts something together from the surroundings.
    #[default]
    Remove,
    /// Copies one other place, in the light and color of this one.
    Heal,
    /// Copies one other place as it is.
    Clone,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spot {
    pub repair: Repair,
    /// Round dabs along a line, or a single one.
    pub dabs: Arc<Vec<[f32; 2]>>,
    /// In units of the longer side of the photo.
    pub radius: f32,
    /// How much of the radius is soft, from 0 to 100. Not for [`Repair::Remove`], which has no
    /// visible edge.
    pub feather: f32,
    /// From 0 to 100.
    pub opacity: f32,
    /// How far away to copy from. If it is missing, a good place is found.
    pub source: Option<[f32; 2]>,
    /// Another number finds something else to put there.
    pub variant: u32,
    /// How [`Repair::Remove`] finds something. New spots get [`NEWEST`]. The others have one too, for when they
    /// are changed to Remove.
    #[serde(skip_serializing_if = "is_first")]
    pub method: Method,
}

fn is_first(method: &Method) -> bool {
    *method == Method::First
}

impl Default for Spot {
    fn default() -> Self {
        Self {
            repair: Repair::Remove,
            dabs: Arc::default(),
            radius: 0.0,
            feather: 50.0,
            opacity: 100.0,
            source: None,
            variant: 0,
            method: Method::First,
        }
    }
}

impl Spot {
    fn sanitize(&mut self) {
        let place = |v: f32| if v.is_finite() { v.clamp(-1.0, 2.0) } else { 0.5 };
        if self.dabs.iter().flatten().any(|v| place(*v) != *v) {
            Arc::make_mut(&mut self.dabs).iter_mut().for_each(|at| *at = at.map(place));
        }
        self.radius = self.radius.min(MAX_RADIUS);
        self.feather = self.feather.clamp(0.0, 100.0);
        self.opacity = self.opacity.clamp(0.0, 100.0);
        self.source = self.source.filter(|by| by.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
    }
}

/// A part of the stored photo, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Area {
    pub fn width(&self) -> u32 {
        self.right.saturating_sub(self.left)
    }

    pub fn height(&self) -> u32 {
        self.bottom.saturating_sub(self.top)
    }

    pub fn is_empty(&self) -> bool {
        self.width() == 0 || self.height() == 0
    }

    pub fn touches(&self, other: &Self) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    fn new(from: [f32; 2], to: [f32; 2], size: [u32; 2]) -> Self {
        let low = |v: f32, size: u32| (v.floor().max(0.0) as u32).min(size);
        let high = |v: f32, size: u32| (v.ceil().max(0.0) as u32).min(size);
        Self {
            left: low(from[0], size[0]),
            top: low(from[1], size[1]),
            right: high(to[0], size[0]),
            bottom: high(to[1], size[1]),
        }
    }

    fn grown(&self, by: f32, size: [u32; 2]) -> Self {
        let [l, t, r, b] = [self.left, self.top, self.right, self.bottom].map(|v| v as f32);
        Self::new([l - by, t - by], [r + by, b + by], size)
    }

    fn with(&self, other: &Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    /// Where this is in a piece that covers `whole`: left, top, right, bottom.
    fn inside(&self, whole: &Self) -> [usize; 4] {
        [
            self.left - whole.left,
            self.top - whole.top,
            self.right - whole.left,
            self.bottom - whole.top,
        ]
        .map(|v| v as usize)
    }
}

/// A spot in pixels of a photo.
pub struct Placed {
    repair: Repair,
    dabs: Vec<[f32; 2]>,
    radius: f32,
    feather: f32,
    opacity: f32,
    source: Option<[i32; 2]>,
    variant: u32,
    method: Method,
    /// What changes.
    pub writes: Area,
    /// What has to be known for that.
    pub reads: Area,
}

impl Placed {
    /// `size` is that of the stored photo. `None` if the spot isn't on it.
    pub fn new(spot: &Spot, size: [u32; 2], flips: Flips) -> Option<Self> {
        let sides = size.map(|v| v as f32);
        let long = sides[0].max(sides[1]);
        let to_pixels = |at: [f32; 2]| {
            let at = flips.upright_to_stored(at);
            [at[0] * sides[0], at[1] * sides[1]]
        };
        let dabs: Vec<_> = spot.dabs.iter().map(|at| to_pixels(*at)).collect();
        // Less than this would be a single pixel or none.
        let radius = (spot.radius * long).max(1.5);
        let ends = |pick: fn(f32, f32) -> f32| {
            dabs.iter().copied().reduce(|a, b| [pick(a[0], b[0]), pick(a[1], b[1])])
        };
        let (low, high) = (ends(f32::min)?, ends(f32::max)?);
        let reach = radius + 1.0;
        let writes = Area::new(low.map(|v| v - reach), high.map(|v| v + reach), size);
        if writes.is_empty() {
            return None;
        }
        let source = spot.source.filter(|_| spot.repair != Repair::Remove).map(|by| {
            let (from, to) = (to_pixels([0.0; 2]), to_pixels(by));
            [to[0] - from[0], to[1] - from[1]].map(|v| v.round() as i32)
        });
        let reads = match source {
            Some([x, y]) => {
                let by = |v: u32, by: i32| v.saturating_add_signed(by);
                let there = Area {
                    left: by(writes.left, x).min(size[0]),
                    top: by(writes.top, y).min(size[1]),
                    right: by(writes.right, x).min(size[0]),
                    bottom: by(writes.bottom, y).min(size[1]),
                };
                let both = if there.is_empty() { writes } else { writes.with(&there) };
                both.grown(3.0, size)
            }
            None => {
                let (w, h) = (writes.width() as f32, writes.height() as f32);
                let wanted = (w.max(h) * 1.2).max(long * 0.03).max(60.0);
                // As far as it doesn't get too many pixels: (w + 2x) (h + 2x) = most.
                let half = (w + h) / 2.0;
                let room = ((half * half - (w * h - MOST_PIXELS)).max(0.0).sqrt() - half) / 2.0;
                writes.grown(wanted.min(room.max(w.min(h) * 0.5)), size)
            }
        };
        Some(Self {
            repair: spot.repair,
            dabs,
            radius,
            feather: if spot.repair == Repair::Remove { 0.0 } else { spot.feather / 100.0 },
            opacity: spot.opacity / 100.0,
            source,
            variant: spot.variant,
            method: spot.method,
            writes,
            reads,
        })
    }

    /// How much of each pixel in `writes` is replaced, from 0 to 255.
    fn weights(&self) -> Vec<u8> {
        let (width, height) = (self.writes.width() as usize, self.writes.height() as usize);
        let mut nearest = vec![f32::INFINITY; width * height];
        let reach = self.radius + 1.0;
        nearest.par_chunks_mut(width).enumerate().for_each(|(row, line)| {
            let y = self.writes.top as f32 + row as f32 + 0.5;
            for [cx, cy] in &self.dabs {
                let dy = (y - cy).abs();
                if dy > reach {
                    continue;
                }
                let half = (reach * reach - dy * dy).sqrt();
                let from = (cx - half - self.writes.left as f32).max(0.0) as usize;
                let to = ((cx + half - self.writes.left as f32).max(0.0) as usize + 1).min(width);
                for (i, v) in line.iter_mut().enumerate().take(to).skip(from) {
                    let dx = self.writes.left as f32 + i as f32 + 0.5 - cx;
                    *v = v.min(dx * dx + dy * dy);
                }
            }
        });
        // At least one pixel is soft.
        let soft = (self.radius * self.feather).max(1.0);
        let weight = |v: &f32| {
            let inside = ((self.radius + 0.5 - v.sqrt()) / soft).clamp(0.0, 1.0);
            (inside * inside * (3.0 - 2.0 * inside) * 255.0).round() as u8
        };
        nearest.iter().map(weight).collect()
    }

    /// Finds out where to copy from. `piece` is what the photo shows in `reads`, and `shown` is for
    /// [`inpaint::fill`]. `None` if there is nothing suitable.
    pub fn plan(&self, piece: &Piece, shown: impl Fn([f32; 3]) -> [f32; 3] + Sync) -> Option<Plan> {
        let mut plan = Plan {
            repair: self.repair,
            opacity: self.opacity,
            weights: self.weights(),
            shifts: Shifts::Same([0; 2]),
            writes: self.writes,
            reads: self.reads,
        };
        let hole = plan.hole();
        let target = self.writes.inside(&self.reads);
        plan.shifts = match (self.repair, self.source) {
            (Repair::Remove, _) => {
                let shifts = inpaint::fill(piece.clone(), hole, self.variant, self.method, shown)?;
                let rows = target[1]..target[3];
                let row = |y: usize| &shifts[y * piece.width + target[0]..y * piece.width + target[2]];
                Shifts::Each(rows.flat_map(row).copied().collect())
            }
            (_, Some(by)) => Shifts::Same(by.map(|v| v as i16)),
            (_, None) => Shifts::Same(inpaint::find_source(piece, &hole, target, self.repair == Repair::Heal)?),
        };
        Some(plan)
    }
}

/// What to copy from where.
pub struct Plan {
    repair: Repair,
    opacity: f32,
    weights: Vec<u8>,
    shifts: Shifts,
    writes: Area,
    reads: Area,
}

enum Shifts {
    Same(Shift),
    /// For each pixel in `writes`.
    Each(Vec<Shift>),
}

impl Plan {
    /// The pixels of `reads` that get something new.
    fn hole(&self) -> Vec<bool> {
        let width = self.reads.width() as usize;
        let mut hole = vec![false; width * self.reads.height() as usize];
        let [left, top, right, _] = self.writes.inside(&self.reads);
        for (row, line) in self.weights.chunks(right - left).enumerate() {
            let from = (top + row) * width + left;
            hole[from..from + line.len()].iter_mut().zip(line).for_each(|(hole, v)| *hole = *v > 0);
        }
        hole
    }

    /// The pixels of `writes` that stay as they are.
    pub fn untouched(&self) -> Vec<bool> {
        self.weights.iter().map(|v| *v == 0 || self.opacity == 0.0).collect()
    }

    /// The one place it copies from, if there is only one: how far away in units of the upright
    /// photo.
    pub fn source(&self, size: [u32; 2], flips: Flips) -> Option<[f32; 2]> {
        let Shifts::Same([x, y]) = self.shifts else { return None };
        let by = flips.stored_to_upright([f32::from(x) / size[0] as f32, f32::from(y) / size[1] as f32]);
        let zero = flips.stored_to_upright([0.0; 2]);
        Some([by[0] - zero[0], by[1] - zero[1]])
    }

    /// The new pixels of `writes`. `piece` is what the photo shows in `reads`.
    pub fn apply(&self, piece: &Piece) -> Vec<Pixel> {
        let hole = self.hole();
        let area = self.writes.inside(&self.reads);
        let [left, top, right, _] = area;
        let (width, columns) = (piece.width, right - left);
        let shift = |i: usize| match &self.shifts {
            Shifts::Same(shift) => *shift,
            Shifts::Each(all) => all[(i / width - top) * columns + i % width - left],
        };
        let old = |i: usize| piece.pixels[(top + i / columns) * width + left + i % columns];
        let mut new = match self.repair {
            Repair::Remove => inpaint::blend(piece, &hole, shift, area, true),
            Repair::Heal => inpaint::blend(piece, &hole, shift, area, false),
            Repair::Clone => {
                let there = |i: usize| {
                    let at = (top + i / columns) * width + left + i % columns;
                    let [dx, dy] = shift(at).map(i32::from);
                    let (x, y) = ((at % width) as i32 + dx, (at / width) as i32 + dy);
                    let inside = x >= 0 && y >= 0 && x < width as i32 && y < piece.height as i32;
                    if inside { piece.pixels[y as usize * width + x as usize] } else { old(i) }
                };
                (0..self.weights.len()).map(there).collect()
            }
        };
        for (i, (px, weight)) in new.iter_mut().zip(&self.weights).enumerate() {
            let share = match self.repair {
                Repair::Remove => f32::from(u8::from(*weight > 0)),
                _ => f32::from(*weight) / 255.0,
            } * self.opacity;
            let old = old(i);
            *px = std::array::from_fn(|c| old[c] + (px[c] - old[c]) * share);
        }
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_lie_like_the_file() {
        let spot = Spot {
            repair: Repair::Heal,
            dabs: Arc::new(vec![[0.25, 0.1]]),
            radius: 0.02,
            source: Some([0.1, 0.05]),
            ..Default::default()
        };
        for orientation in 1..=8 {
            let flips = Flips::from_exif(orientation);
            let size = [1000, 600];
            let placed = Placed::new(&spot, size, flips).unwrap();
            let at = flips.upright_to_stored([0.25, 0.1]);
            let middle = [(placed.writes.left + placed.writes.right) as f32, (placed.writes.top + placed.writes.bottom) as f32];
            assert!((middle[0] / 2000.0 - at[0]).abs() < 0.002 && (middle[1] / 1200.0 - at[1]).abs() < 0.002);
            assert_eq!((placed.writes.width(), placed.writes.height()), (42, 42));
            // Where it comes from survives the way there and back.
            let plan = Plan {
                repair: Repair::Heal,
                opacity: 1.0,
                weights: placed.weights(),
                shifts: Shifts::Same(placed.source.unwrap().map(|v| v as i16)),
                writes: placed.writes,
                reads: placed.reads,
            };
            let by = plan.source(size, flips).unwrap();
            assert!((by[0] - 0.1).abs() < 0.001 && (by[1] - 0.05).abs() < 0.001, "{by:?}");
            assert!(placed.weights()[21 * 42 + 21] == 255 && placed.weights()[0] == 0);
        }
    }

    #[test]
    fn spots_in_files_keep_their_method() {
        let read = |text: &str| serde_json::from_str::<Spots>(text).unwrap();
        let old = read(r#"[{"repair": "Remove", "dabs": [[0.5, 0.5]], "radius": 0.01, "variant": 2}]"#);
        assert_eq!((old[0].method, old.have_new_methods()), (Method::First, false));
        assert!(!serde_json::to_string(&old).unwrap().contains("method"), "the file stays as it was");
        let mut new = old.clone();
        new.edit()[0].method = NEWEST;
        assert!(new.have_new_methods() && new != old);
        assert_eq!(read(&serde_json::to_string(&new).unwrap()), new);
        // It means nothing for the others.
        new.edit()[0].repair = Repair::Heal;
        assert!(!new.have_new_methods());
    }

    #[test]
    fn damaged_spots_are_harmless() {
        let spot = |radius: f32, at: f32| Spot { radius, dabs: Arc::new(vec![[at, 0.5]]), ..Default::default() };
        let far = Spot { source: Some([f32::NAN, 0.0]), repair: Repair::Heal, ..spot(9.0, f32::INFINITY) };
        let all = vec![spot(0.0, 0.5), spot(f32::NAN, 0.5), Spot::default(), far];
        let spots = Spots::new(all).sanitized();
        assert_eq!(spots.len(), 1);
        assert_eq!((spots[0].radius, spots[0].source, spots[0].dabs[0]), (MAX_RADIUS, None, [0.5; 2]));
        assert!(Placed::new(&spot(0.1, -0.9), [100, 100], Flips::default()).is_none());
        // A source outside of the photo changes nothing there.
        let outside = Spot { source: Some([1.0, 1.0]), repair: Repair::Clone, ..spot(0.1, 0.5) };
        let placed = Placed::new(&outside, [100, 100], Flips::default()).unwrap();
        let (width, height) = (placed.reads.width() as usize, placed.reads.height() as usize);
        let piece = Piece { width, height, pixels: vec![[0.5; 4]; width * height] };
        let new = placed.plan(&piece, |px| px).unwrap().apply(&piece);
        assert!(new.iter().all(|px| *px == [0.5; 4]));
    }
}
