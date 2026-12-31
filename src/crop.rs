//! Crop, straighten and rotate. Pure geometry: nothing here touches pixels.
//!
//! The *frame* is the upright photo after quarter turns. The photo is rotated by `angle` around
//! the middle of the frame, then tilted by `perspective`, and `rect` cuts a piece out of the result.
//! Frame coordinates run from 0 to 1 on each axis.

use serde::{Deserialize, Serialize};

/// Crops smaller than this are accidents.
const MIN_SIDE: f32 = 0.02;
pub const MAX_ANGLE: f32 = 45.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    /// Quarter turns clockwise, 0 to 3.
    pub turns: u8,
    /// Degrees clockwise.
    pub angle: f32,
    pub perspective: Perspective,
    /// Left, top, right, bottom.
    pub rect: [f32; 4],
}

/// Undoes that things get smaller further away. From -100 to 100.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Perspective {
    /// Negative makes the top larger, for photos that look up at something.
    pub vertical: f32,
    /// Negative makes the left side larger.
    pub horizontal: f32,
    /// Positive makes everything taller, negative wider.
    pub aspect: f32,
}

/// How much smaller things get towards the corners at 100. Together both directions have to stay
/// below 1, or a corner would be infinitely far away.
const MOST_TILTED: f32 = 0.5;

impl Perspective {
    /// For upright lines that meet in a place above the middle, at 1 / `lean` times half the
    /// diagonal. `focal` is the focal length, in the same unit, or 0 if it isn't known.
    pub fn upright(lean: f32, focal: f32) -> Self {
        // The tangent of how far the camera looked up. That also made things look shorter.
        let tilt = lean * focal;
        Self {
            vertical: (-lean / MOST_TILTED * 100.0).clamp(-100.0, 100.0),
            horizontal: 0.0,
            aspect: (50.0 * (1.0 + tilt * tilt).log2()).clamp(0.0, 100.0),
        }
    }

    /// How much smaller things get per half diagonal to the right and down.
    fn lean(&self) -> [f32; 2] {
        [self.horizontal, self.vertical].map(|v| -v / 100.0 * MOST_TILTED)
    }

    /// How much wider and taller things get.
    fn stretch(&self) -> [f32; 2] {
        [-self.aspect, self.aspect].map(|v| (v / 200.0).exp2())
    }
}

impl Default for Crop {
    fn default() -> Self {
        Self {
            turns: 0,
            angle: 0.0,
            perspective: Perspective::default(),
            rect: [0.0, 0.0, 1.0, 1.0],
        }
    }
}

/// Takes straight lines to straight lines: `(x * p.x + y * p.y + origin)`, divided by its third
/// number. Copied straight into the shader's uniforms, which need the fourth.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Projection {
    pub x: [f32; 4],
    pub y: [f32; 4],
    pub origin: [f32; 4],
}

impl Projection {
    /// From where the corners of the unit square go.
    pub fn from_corners(f: impl Fn([f32; 2]) -> [f32; 2]) -> Self {
        let corners = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]].map(|p| f(p).map(f64::from));
        let [origin, right, below, across] = corners;
        // How far the fourth is from where it would be without perspective (Heckbert, 1989).
        let off: [f64; 2] = std::array::from_fn(|i| origin[i] - right[i] - below[i] + across[i]);
        let (mut g, mut h) = (0.0, 0.0);
        if off[0].abs().max(off[1].abs()) > 1e-6 {
            let a: [f64; 2] = std::array::from_fn(|i| right[i] - across[i]);
            let b: [f64; 2] = std::array::from_fn(|i| below[i] - across[i]);
            let size = a[0] * b[1] - b[0] * a[1];
            if size.abs() > 1e-12 {
                g = (off[0] * b[1] - b[0] * off[1]) / size;
                h = (a[0] * off[1] - off[0] * a[1]) / size;
            }
        }
        let to = |corner: [f64; 2], w: f64| {
            let way: [f64; 2] = std::array::from_fn(|i| corner[i] * (1.0 + w) - origin[i]);
            [way[0] as f32, way[1] as f32, w as f32, 0.0]
        };
        Self { x: to(right, g), y: to(below, h), origin: [origin[0] as f32, origin[1] as f32, 1.0, 0.0] }
    }

    /// The way back.
    pub fn inverse(&self) -> Self {
        let [a, b, c] = [self.x, self.y, self.origin].map(|v| v.map(f64::from));
        let minor = |p: [f64; 4], q: [f64; 4], i: usize| {
            let (j, k) = ((i + 1) % 3, (i + 2) % 3);
            p[j] * q[k] - p[k] * q[j]
        };
        // The adjugate. Its size doesn't matter, because everything is divided by the third number.
        let rows: [[f64; 3]; 3] = std::array::from_fn(|i| match i {
            0 => std::array::from_fn(|j| minor(b, c, j)),
            1 => std::array::from_fn(|j| minor(c, a, j)),
            _ => std::array::from_fn(|j| minor(a, b, j)),
        });
        let size = if rows[2][2].abs() < 1e-12 { 1.0 } else { rows[2][2] };
        let column = |j: usize| {
            let v: [f32; 3] = std::array::from_fn(|i| (rows[i][j] / size) as f32);
            [v[0], v[1], v[2], 0.0]
        };
        Self { x: column(0), y: column(1), origin: column(2) }
    }

    pub fn apply(&self, p: [f32; 2]) -> [f32; 2] {
        let at = |i: usize| self.x[i] * p[0] + self.y[i] * p[1] + self.origin[i];
        let w = at(2);
        [at(0) / w, at(1) / w]
    }
}

/// Which sides of the crop follow the mouse: -1 left/top, 1 right/bottom, 0 neither.
/// `[0, 0]` moves the whole crop.
pub type Edges = [i8; 2];

impl Crop {
    /// Size in pixels of the frame for an upright photo of `size`.
    pub fn frame(&self, [w, h]: [f32; 2]) -> [f32; 2] {
        if self.turns % 2 == 1 { [h, w] } else { [w, h] }
    }

    pub fn output_size(&self, size: [f32; 2]) -> [u32; 2] {
        let frame = self.frame(size);
        let side = |i: usize| ((self.rect[i + 2] - self.rect[i]) * frame[i]).round() as u32;
        [side(0).max(1), side(1).max(1)]
    }

    /// A point of the frame, in units of the upright photo.
    fn frame_to_photo(&self, size: [f32; 2], p: [f32; 2]) -> [f32; 2] {
        let frame = self.frame(size);
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let (mut x, mut y) = ((p[0] - 0.5) * frame[0], (p[1] - 0.5) * frame[1]);
        if self.perspective != Perspective::default() {
            let half = frame[0].hypot(frame[1]) / 2.0;
            let (lean, stretch) = (self.perspective.lean(), self.perspective.stretch());
            (x, y) = (x / stretch[0], y / stretch[1]);
            // Nothing is seen behind the camera: that ends up far away from the photo.
            let w = (1.0 - (lean[0] * x + lean[1] * y) / half).max(1e-3);
            (x, y) = (x / w, y / w);
        }
        let mut q = [
            (x * cos + y * sin) / frame[0] + 0.5,
            (y * cos - x * sin) / frame[1] + 0.5,
        ];
        for _ in 0..self.turns % 4 {
            q = [q[1], 1.0 - q[0]];
        }
        q
    }

    /// The way back, for places on the photo.
    fn photo_to_frame(&self, size: [f32; 2], mut p: [f32; 2]) -> [f32; 2] {
        for _ in 0..self.turns % 4 {
            p = [1.0 - p[1], p[0]];
        }
        let frame = self.frame(size);
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let (x, y) = ((p[0] - 0.5) * frame[0], (p[1] - 0.5) * frame[1]);
        let (x, y) = (x * cos - y * sin, x * sin + y * cos);
        let half = frame[0].hypot(frame[1]) / 2.0;
        let (lean, stretch) = (self.perspective.lean(), self.perspective.stretch());
        let w = 1.0 + (lean[0] * x + lean[1] * y) / half;
        [x * stretch[0] / w / frame[0] + 0.5, y * stretch[1] / w / frame[1] + 0.5]
    }

    /// From units of the crop to units of the upright photo.
    pub fn to_photo(&self, size: [f32; 2], p: [f32; 2]) -> [f32; 2] {
        let [l, t, r, b] = self.rect;
        self.frame_to_photo(size, [l + p[0] * (r - l), t + p[1] * (b - t)])
    }

    /// Does the crop contain nothing but photo?
    pub fn fits(&self, size: [f32; 2]) -> bool {
        const SLACK: f32 = 1e-5;
        let inside = |v: f32| (-SLACK..=1.0 + SLACK).contains(&v);
        [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]
            .into_iter()
            .all(|corner| self.to_photo(size, corner).into_iter().all(inside))
    }

    /// Everything there is to see: the crop that just contains the whole rotated photo.
    pub fn overview(&self, size: [f32; 2]) -> Self {
        let mut rect = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        for corner in [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] {
            let at = self.photo_to_frame(size, corner);
            for i in 0..2 {
                rect[i] = rect[i].min(at[i]);
                rect[i + 2] = rect[i + 2].max(at[i]);
            }
        }
        Self { rect, ..*self }
    }

    /// The furthest this crop can go towards `to` while staying on the photo.
    /// Works because the photo is convex: if a crop fits, so does everything on the way back.
    fn towards(&self, to: [f32; 4], size: [f32; 2]) -> Self {
        let at = |t: f32| Self {
            rect: std::array::from_fn(|i| self.rect[i] + (to[i] - self.rect[i]) * t),
            ..*self
        };
        if at(1.0).fits(size) {
            return at(1.0);
        }
        let (mut good, mut bad) = (0.0, 1.0);
        for _ in 0..20 {
            let middle = (good + bad) / 2.0;
            if at(middle).fits(size) {
                good = middle;
            } else {
                bad = middle;
            }
        }
        at(good)
    }

    /// Unchanged if it fits, otherwise shrunk towards the middle of the photo until it does.
    pub fn fitted(&self, size: [f32; 2]) -> Self {
        if self.fits(size) {
            return *self;
        }
        let middle = Self {
            rect: [0.5; 4],
            ..*self
        };
        middle.towards(self.rect, size)
    }

    /// The same crop with another angle, shrunk if it has to be.
    pub fn straightened(&self, angle: f32, size: [f32; 2]) -> Self {
        self.adjusted(angle, self.perspective, size)
    }

    pub fn adjusted(&self, angle: f32, perspective: Perspective, size: [f32; 2]) -> Self {
        Self { angle, perspective, ..*self }.refitted(size)
    }

    /// Like [`Self::fitted`], but a crop that had everything on it gets as much as there is.
    fn refitted(&self, size: [f32; 2]) -> Self {
        if self.rect != Self::default().rect || self.perspective == Perspective::default() {
            return self.fitted(size);
        }
        // How large it can be around a place has only one peak, so going uphill finds it.
        let around = |[x, y]: [f32; 2]| {
            let middle = Self { rect: [x, y, x, y], ..*self };
            if !middle.fits(size) {
                return middle;
            }
            middle.towards([x - 1.5, y - 1.5, x + 1.5, y + 1.5], size)
        };
        let width = |crop: &Self| crop.rect[2] - crop.rect[0];
        let mut middle = [0.5; 2];
        let mut best = around(middle);
        let mut step = 0.1;
        while step > 0.0005 {
            let ways = [[1.0, 0.0], [-1.0, 0.0], [0.0, 1.0], [0.0, -1.0], [1.0, 1.0], [-1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]];
            let next = ways.map(|[x, y]: [f32; 2]| [middle[0] + x * step, middle[1] + y * step]);
            let next = next.map(|at| (at, around(at)));
            let [first, rest @ ..] = next;
            let most = rest.into_iter().fold(first, |a, b| if width(&b.1) > width(&a.1) { b } else { a });
            if width(&most.1) > width(&best) + 1e-5 {
                (middle, best) = most;
            } else {
                step /= 2.0;
            }
        }
        best
    }

    /// The largest crop with this shape (width / height in pixels) around the same middle.
    pub fn with_ratio(&self, ratio: f32, size: [f32; 2]) -> Self {
        let [l, t, r, b] = self.rect;
        let (x, y) = ((l + r) / 2.0, (t + b) / 2.0);
        let [w, h] = self.frame(size);
        let half = [1.5, 1.5 * w / h / ratio];
        let middle = Self {
            rect: [x, y, x, y],
            ..*self
        };
        middle.towards([x - half[0], y - half[1], x + half[0], y + half[1]], size)
    }

    /// Turn the photo and the crop together by a quarter.
    pub fn turned(&self, clockwise: bool) -> Self {
        let [l, t, r, b] = self.rect;
        let Perspective { vertical, horizontal, aspect } = self.perspective;
        // What was at the top is at the right now, or at the left.
        let way = if clockwise { 1.0 } else { -1.0 };
        Self {
            turns: (self.turns + if clockwise { 1 } else { 3 }) % 4,
            perspective: Perspective {
                vertical: horizontal * way,
                horizontal: -vertical * way,
                aspect: -aspect,
            },
            rect: if clockwise {
                [1.0 - b, l, 1.0 - t, r]
            } else {
                [t, 1.0 - r, b, 1.0 - l]
            },
            ..*self
        }
    }

    /// Move `edges` by `by` frame units, optionally keeping the shape (width / height in pixels).
    pub fn dragged(&self, edges: Edges, by: [f32; 2], ratio: Option<f32>, size: [f32; 2]) -> Self {
        let mut to = self.rect;
        for axis in 0..2 {
            let (low, high) = (self.rect[axis], self.rect[axis + 2]);
            match edges[axis] {
                -1 => to[axis] = (low + by[axis]).min(high - MIN_SIDE),
                1 => to[axis + 2] = (high + by[axis]).max(low + MIN_SIDE),
                _ if edges == [0, 0] => {
                    to[axis] += by[axis];
                    to[axis + 2] += by[axis];
                }
                _ => {}
            }
        }
        if let Some(ratio) = ratio
            && edges != [0, 0]
        {
            // The shape in frame units. The side that isn't being dragged follows the other one.
            let [w, h] = self.frame(size);
            let ratio = ratio * h / w;
            let (from, follows) = if edges[0] != 0 { (0, 1) } else { (1, 0) };
            let long = to[from + 2] - to[from];
            let other = if from == 0 {
                long / ratio
            } else {
                long * ratio
            };
            match edges[follows] {
                -1 => to[follows] = to[follows + 2] - other,
                1 => to[follows + 2] = to[follows] + other,
                _ => {
                    let middle = (to[follows] + to[follows + 2]) / 2.0;
                    to[follows] = middle - other / 2.0;
                    to[follows + 2] = middle + other / 2.0;
                }
            }
            return self.towards(to, size);
        }
        // One axis at a time, so that the crop slides along the border instead of sticking to it.
        self.towards([to[0], self.rect[1], to[2], self.rect[3]], size)
            .towards_axis_y(to, size)
    }

    fn towards_axis_y(&self, to: [f32; 4], size: [f32; 2]) -> Self {
        self.towards([self.rect[0], to[1], self.rect[2], to[3]], size)
    }

    /// Make values from a file safe to use.
    pub fn sanitized(&self) -> Self {
        let [l, t, r, b] = self.rect;
        let ok = self.rect.iter().all(|v| (-2.0..=3.0).contains(v))
            && r - l >= MIN_SIDE / 2.0
            && b - t >= MIN_SIDE / 2.0;
        Self {
            turns: self.turns % 4,
            angle: self.angle.clamp(-MAX_ANGLE, MAX_ANGLE),
            perspective: Perspective {
                vertical: self.perspective.vertical.clamp(-100.0, 100.0),
                horizontal: self.perspective.horizontal.clamp(-100.0, 100.0),
                aspect: self.perspective.aspect.clamp(-100.0, 100.0),
            },
            rect: if ok { self.rect } else { Self::default().rect },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [f32; 2] = [6000.0, 4000.0];

    fn near(a: &[f32], b: &[f32]) {
        let close = a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(close, "{a:?} {b:?}");
    }

    #[test]
    fn a_clockwise_turn_brings_the_bottom_left_to_the_top_left() {
        let crop = Crop::default().turned(true);
        assert_eq!(crop.output_size(SIZE), [4000, 6000]);
        near(&crop.to_photo(SIZE, [0.0, 0.0]), &[0.0, 1.0]);
        near(&crop.to_photo(SIZE, [1.0, 0.0]), &[0.0, 0.0]);
        assert_eq!(crop.turned(false), Crop::default());
    }

    #[test]
    fn turning_keeps_the_same_piece_of_the_photo() {
        let crop = Crop {
            rect: [0.1, 0.2, 0.4, 0.9],
            ..Default::default()
        };
        let before = crop.to_photo(SIZE, [0.0, 0.0]);
        near(&crop.turned(true).to_photo(SIZE, [1.0, 0.0]), &before);
        near(&crop.turned(false).to_photo(SIZE, [0.0, 1.0]), &before);
    }

    #[test]
    fn a_positive_angle_turns_the_photo_clockwise() {
        // The middle of the top edge moves right, so what is now straight above the middle
        // was left of it.
        let crop = Crop {
            angle: 10.0,
            ..Default::default()
        };
        assert!(crop.to_photo(SIZE, [0.5, 0.0])[0] < 0.5);
    }

    #[test]
    fn straightening_shrinks_the_crop_just_enough() {
        let tilted = Crop {
            angle: 5.0,
            ..Default::default()
        };
        assert!(!tilted.fits(SIZE));
        let crop = tilted.fitted(SIZE);
        assert!(crop.fits(SIZE));
        let width = crop.rect[2] - crop.rect[0];
        assert!((0.8..0.95).contains(&width), "{width}");
        assert_eq!(crop.fitted(SIZE), crop);
    }

    #[test]
    fn straightening_keeps_the_shape_and_stays_on_the_photo() {
        for turns in 0..4 {
            for angle in [-9.0, -0.4, 6.0] {
                let crop = Crop {
                    turns,
                    rect: [0.0, 0.3, 0.6, 1.0],
                    ..Default::default()
                };
                let shape = |crop: Crop| {
                    let [w, h] = crop.output_size(SIZE).map(|v| v as f32);
                    w / h
                };
                let level = crop.straightened(angle, SIZE);
                assert!(level.fits(SIZE) && level.angle == angle && level.turns == turns);
                assert!((shape(level) - shape(crop)).abs() < 0.01, "{level:?}");
            }
        }
    }

    #[test]
    fn ratios_come_out_in_pixels() {
        for turns in 0..2 {
            for ratio in [1.0, 0.8, 16.0 / 9.0] {
                let crop = Crop {
                    turns,
                    angle: 3.0,
                    ..Default::default()
                };
                let crop = crop.fitted(SIZE).with_ratio(ratio, SIZE);
                let [w, h] = crop.output_size(SIZE).map(|v| v as f32);
                assert!(
                    (w / h - ratio).abs() < 0.01 && crop.fits(SIZE),
                    "{w} {h} {ratio}"
                );
            }
        }
    }

    fn tilted() -> [Crop; 4] {
        let perspective = Perspective { vertical: -80.0, horizontal: 40.0, aspect: 30.0 };
        [0, 1, 2, 3].map(|turns| Crop { turns, angle: 7.0, perspective, ..Default::default() })
    }

    #[test]
    fn places_go_through_the_perspective_and_back() {
        for crop in tilted() {
            for place in [[0.0, 0.0], [1.0, 0.0], [0.3, 0.9], [0.5, 0.5], [1.0, 1.0]] {
                near(&crop.frame_to_photo(SIZE, crop.photo_to_frame(SIZE, place)), &place);
            }
            let whole = crop.overview(SIZE);
            let there = Projection::from_corners(|p| whole.to_photo(SIZE, p));
            for place in [[0.5, 0.5], [0.4, 0.7], [0.6, 0.35]] {
                near(&there.apply(place), &whole.to_photo(SIZE, place));
                near(&there.inverse().apply(there.apply(place)), &place);
            }
        }
    }

    #[test]
    fn upright_lines_become_parallel() {
        // They meet 2.5 half diagonals above the middle.
        let (lean, half) = (0.4, SIZE[0].hypot(SIZE[1]) / 2.0);
        let crop = Crop { perspective: Perspective::upright(lean, 1.0), ..Default::default() };
        for x in [-2000.0, 500.0, 1500.0] {
            let at = |y: f32| {
                let x = x * (1.0 + lean * y / half);
                crop.photo_to_frame(SIZE, [x / SIZE[0] + 0.5, y / SIZE[1] + 0.5])
            };
            assert!((at(-1500.0)[0] - at(1500.0)[0]).abs() < 1e-4);
        }
        // The camera looked up by 21.8 degrees, so what is upright looked shorter by the cosine.
        let [w, h] = crop.perspective.stretch();
        assert!((h / w - 1.0 / 0.4f32.atan().cos()).abs() < 1e-3);
        assert!(crop.perspective.vertical < 0.0);
    }

    #[test]
    fn a_tilted_photo_keeps_as_much_as_it_can() {
        for vertical in [-100.0, -30.0, 60.0] {
            let perspective = Perspective { vertical, ..Default::default() };
            let crop = Crop::default().adjusted(0.0, perspective, SIZE);
            assert!(crop.fits(SIZE));
            let [l, t, r, b] = crop.rect;
            near(&[r - l], &[b - t]);
            // Better than around the middle, and nothing nearby is better still.
            let middle = Crop { perspective, ..Default::default() }.fitted(SIZE).rect;
            assert!(r - l > middle[2] - middle[0] + 0.005, "{vertical}: {crop:?}");
            let more = [l - 0.01, t - 0.01, r + 0.01, b + 0.01];
            assert!(!Crop { rect: more, ..crop }.fits(SIZE));
            assert_eq!(crop.adjusted(0.0, Perspective::default(), SIZE).perspective, Perspective::default());
        }
    }

    #[test]
    fn turning_takes_the_perspective_along() {
        for crop in tilted() {
            let crop = Crop { rect: [0.4, 0.3, 0.6, 0.8], ..crop };
            // The angle and the perspective don't come in another order for a quarter turn.
            for (clockwise, corner) in [(true, [1.0, 0.0]), (false, [0.0, 1.0])] {
                near(&crop.turned(clockwise).to_photo(SIZE, corner), &crop.to_photo(SIZE, [0.0, 0.0]));
            }
        }
    }

    #[test]
    fn dragging_stops_at_the_border_but_slides_along_it() {
        let crop = Crop {
            rect: [0.2, 0.2, 0.6, 0.6],
            ..Default::default()
        };
        let moved = crop.dragged([0, 0], [0.9, 0.1], None, SIZE);
        near(&moved.rect, &[0.6, 0.3, 1.0, 0.7]);
        let corner = crop.dragged([1, 1], [0.1, 9.0], None, SIZE);
        near(&corner.rect, &[0.2, 0.2, 0.7, 1.0]);
        let crossed = crop.dragged([-1, 0], [0.9, 0.0], None, SIZE);
        assert!(crossed.rect[0] < crossed.rect[2]);
    }

    #[test]
    fn dragging_with_a_ratio_keeps_it() {
        let square = Crop::default().with_ratio(1.0, SIZE);
        for edges in [[1, 1], [-1, 0], [0, -1]] {
            let by = [-0.1 * edges[0] as f32, -0.1 * edges[1] as f32];
            let crop = square.dragged(edges, by, Some(1.0), SIZE);
            let [w, h] = crop.output_size(SIZE);
            assert!(w.abs_diff(h) <= 2 && w < 4000, "{edges:?} {w} {h}");
        }
    }

    #[test]
    fn nonsense_from_a_file_becomes_the_whole_photo() {
        let crop = Crop {
            turns: 9,
            angle: 500.0,
            perspective: Default::default(),
            rect: [0.9, 0.0, 0.1, f32::NAN],
        };
        let crop = crop.sanitized();
        assert_eq!(
            (crop.turns, crop.angle, crop.rect),
            (1, 45.0, [0.0, 0.0, 1.0, 1.0])
        );
    }
}
