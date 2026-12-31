//! Color tables: the building blocks of camera profiles, creative profiles and LUTs.
//!
//! The math of [`HueSat`] and [`tone`] follows the DNG specification, so that Adobe's profiles look
//! like they do in Lightroom.

use half::f16;

use crate::{
    edits::Light,
    look::{decode, encode},
};

pub type Rgb = [f32; 3];
pub type Matrix = [[f32; 3]; 3];

/// Linear ProPhoto RGB, the space profiles work in, to linear sRGB.
pub const PROPHOTO_TO_SRGB: Matrix = [
    [2.034076, -0.727334, -0.306742],
    [-0.228813, 1.231730, -0.002917],
    [-0.008570, -0.153287, 1.161856],
];
pub const SRGB_TO_PROPHOTO: Matrix = [
    [0.529346, 0.330073, 0.140581],
    [0.098374, 0.873461, 0.028165],
    [0.016883, 0.117672, 0.865444],
];
/// From XYZ under D50.
pub const XYZ_TO_PROPHOTO: Matrix = [
    [1.345943, -0.255608, -0.051112],
    [-0.544599, 1.508167, 0.020535],
    [0.0, 0.0, 1.211813],
];
const IDENTITY: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

pub fn multiply(m: &Matrix, v: Rgb) -> Rgb {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// Lightness and two directions of color, in which equal steps look about equally large. From
/// linear sRGB. By Björn Ottosson, 2020 (public domain).
pub fn to_oklab(rgb: Rgb) -> [f32; 3] {
    let cones = multiply(
        &[
            [0.412_221_47, 0.536_332_54, 0.051_445_995],
            [0.211_903_5, 0.680_699_5, 0.107_396_96],
            [0.088_302_46, 0.281_718_85, 0.629_978_7],
        ],
        rgb,
    );
    multiply(
        &[
            [0.210_454_26, 0.793_617_8, -0.004_072_047],
            [1.977_998_5, -2.428_592_2, 0.450_593_7],
            [0.025_904_037, 0.782_771_77, -0.808_675_77],
        ],
        cones.map(f32::cbrt),
    )
}

pub fn from_oklab(lab: [f32; 3]) -> Rgb {
    let cones = multiply(
        &[
            [1.0, 0.396_337_78, 0.215_803_76],
            [1.0, -0.105_561_346, -0.063_854_17],
            [1.0, -0.089_484_18, -1.291_485_5],
        ],
        lab,
    );
    multiply(
        &[
            [4.076_741_7, -3.307_711_6, 0.230_969_94],
            [-1.268_438, 2.609_757_4, -0.341_319_38],
            [-0.004_196_086_3, -0.703_418_6, 1.707_614_7],
        ],
        cones.map(|v| v * v * v),
    )
}

pub fn mix(a: Rgb, b: Rgb, amount: f32) -> Rgb {
    std::array::from_fn(|c| a[c] + (b[c] - a[c]) * amount)
}

/// Light of a color temperature: millionths of its inverse, its place in the CIE 1960 diagram, and
/// the slope of the line with the same temperature there. From Wyszecki and Stiles, "Color
/// Science", with the values that Adobe's DNG SDK uses.
#[rustfmt::skip]
const LIGHTS: [[f32; 4]; 31] = [
    [0.0, 0.18006, 0.26352, -0.24341],
    [10.0, 0.18066, 0.26589, -0.25479],
    [20.0, 0.18133, 0.26846, -0.26876],
    [30.0, 0.18208, 0.27119, -0.28539],
    [40.0, 0.18293, 0.27407, -0.3047],
    [50.0, 0.18388, 0.27709, -0.32675],
    [60.0, 0.18494, 0.28021, -0.35156],
    [70.0, 0.18611, 0.28342, -0.37915],
    [80.0, 0.18740, 0.28668, -0.40955],
    [90.0, 0.18880, 0.28997, -0.44278],
    [100.0, 0.19032, 0.29326, -0.47888],
    [125.0, 0.19462, 0.30141, -0.58204],
    [150.0, 0.19962, 0.30921, -0.70471],
    [175.0, 0.20525, 0.31647, -0.84901],
    [200.0, 0.21142, 0.32312, -1.0182],
    [225.0, 0.21807, 0.32909, -1.2168],
    [250.0, 0.22511, 0.33439, -1.4512],
    [275.0, 0.23247, 0.33904, -1.7298],
    [300.0, 0.24010, 0.34308, -2.0637],
    [325.0, 0.24702, 0.34655, -2.4681],
    [350.0, 0.25591, 0.34951, -2.9641],
    [375.0, 0.26400, 0.35200, -3.5814],
    [400.0, 0.27218, 0.35407, -4.3633],
    [425.0, 0.28039, 0.35577, -5.3762],
    [450.0, 0.28863, 0.35714, -6.7262],
    [475.0, 0.29685, 0.35823, -8.5955],
    [500.0, 0.30505, 0.35907, -11.324],
    [525.0, 0.31320, 0.35968, -15.628],
    [550.0, 0.32129, 0.36011, -23.325],
    [575.0, 0.32931, 0.36038, -40.77],
    [600.0, 0.33724, 0.36051, -116.45],
];

/// The XYZ color of a white thing under this light. Its Y is 1.
pub fn xyz_of(light: Light) -> Rgb {
    /// How far one step of tint goes from the line of daylight and candles.
    const TINT: f32 = -1.0 / 3000.0;
    let inverse = 1e6 / light.kelvin;
    let i = LIGHTS.iter().position(|row| row[0] > inverse).unwrap_or(LIGHTS.len() - 1).max(1);
    let (from, to) = (LIGHTS[i - 1], LIGHTS[i]);
    let share = ((inverse - from[0]) / (to[0] - from[0])).clamp(0.0, 1.0);
    let mix = |a: f32, b: f32| a + (b - a) * share;
    let direction = |slope: f32| {
        let length = slope.hypot(1.0);
        [1.0 / length, slope / length]
    };
    let (a, b) = (direction(from[3]), direction(to[3]));
    let across = [mix(a[0], b[0]), mix(a[1], b[1])];
    let length = across[0].hypot(across[1]);
    let u = mix(from[1], to[1]) + across[0] / length * light.tint * TINT;
    let v = mix(from[2], to[2]) + across[1] / length * light.tint * TINT;
    let scale = u - 4.0 * v + 2.0;
    let (x, y) = (1.5 * u / scale, v / scale);
    [x / y, 1.0, (1.0 - x - y) / y]
}

pub fn invert(m: &Matrix) -> Matrix {
    let minor = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det: f32 = (0..3).map(|c| m[0][c] * minor(0, c)).sum();
    std::array::from_fn(|i| std::array::from_fn(|j| minor(j, i) / det))
}

/// Hue from 0 to 6, saturation and value.
pub fn to_hsv([r, g, b]: Rgb) -> Rgb {
    let v = r.max(g).max(b);
    let gap = v - r.min(g).min(b);
    if gap <= 0.0 {
        return [0.0, 0.0, v];
    }
    let h = if r == v {
        (g - b) / gap
    } else if g == v {
        2.0 + (b - r) / gap
    } else {
        4.0 + (r - g) / gap
    };
    [if h < 0.0 { h + 6.0 } else { h }, gap / v, v]
}

pub fn from_hsv([h, s, v]: Rgb) -> Rgb {
    if s <= 0.0 {
        return [v; 3];
    }
    let h = h.rem_euclid(6.0);
    let i = (h as usize).min(5);
    let f = h - i as f32;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match i {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Changes hue (in degrees), saturation and value (both as factors), depending on all three.
#[derive(Clone, Debug, PartialEq)]
pub struct HueSat {
    hues: usize,
    saturations: usize,
    values: usize,
    /// Values are looked up as sRGB instead of linear.
    encoded: bool,
    /// By value, then hue, then saturation.
    cells: Vec<Rgb>,
}

impl HueSat {
    pub fn new(
        [hues, saturations, values]: [usize; 3],
        encoded: bool,
        cells: Vec<Rgb>,
    ) -> Option<Self> {
        let count = hues.checked_mul(saturations)?.checked_mul(values)?;
        let usable = hues > 0 && saturations > 1 && values > 0 && cells.len() == count;
        let finite = cells.iter().flatten().all(|v| v.is_finite());
        (usable && finite).then_some(Self {
            hues,
            saturations,
            values,
            encoded: encoded && values > 1,
            cells,
        })
    }

    /// `share` of this one and the rest of `other`.
    pub fn blend(&self, other: &Self, share: f32) -> Self {
        let mut result = self.clone();
        if self.cells.len() == other.cells.len() && self.hues == other.hues {
            for (cell, other) in result.cells.iter_mut().zip(&other.cells) {
                *cell = mix(*other, *cell, share);
            }
        }
        result
    }

    /// Nothing gets brighter than `limit`.
    pub fn apply(&self, rgb: Rgb, amount: f32, limit: f32) -> Rgb {
        let [h, s, v] = to_hsv(rgb);
        let v = if self.encoded {
            encode(v.clamp(0.0, 1.0))
        } else {
            v
        };
        let place = |at: f32, count: usize| {
            let at = at * (count - 1) as f32;
            let i = (at as usize).min(count.saturating_sub(2));
            (i, at - i as f32)
        };
        let hue = h * self.hues as f32 / 6.0;
        let first = (hue as usize).min(self.hues - 1);
        let hue_part = hue - first as f32;
        let hues = [
            (first, 1.0 - hue_part),
            ((first + 1) % self.hues, hue_part),
        ];
        let (s0, s_part) = place(s, self.saturations);
        let (v0, v_part) = place(v, self.values);
        let mut change = [0.0; 3];
        for (dv, v_share) in [(0, 1.0 - v_part), (1, v_part)] {
            if v_share == 0.0 || v0 + dv >= self.values {
                continue;
            }
            for (hue, hue_share) in hues {
                let row = ((v0 + dv) * self.hues + hue) * self.saturations + s0;
                let share = v_share * hue_share;
                for c in 0..3 {
                    let (a, b) = (self.cells[row][c], self.cells[row + 1][c]);
                    change[c] += share * (a + (b - a) * s_part);
                }
            }
        }
        let factor = |change: f32| (1.0 + (change - 1.0) * amount).max(0.0);
        let h = h + change[0] * amount / 60.0;
        let s = (s * factor(change[1])).min(1.0);
        let v = (v * factor(change[2])).min(limit);
        from_hsv([h, s, if self.encoded { decode(v) } else { v }])
    }
}

/// A function from 0..=1 to 0..=1 as a table.
#[derive(Clone, Debug, PartialEq)]
pub struct Curve(Vec<f32>);

const CURVE_STEPS: usize = 1024;

impl Curve {
    pub fn from_fn(f: impl Fn(f32) -> f32) -> Self {
        let at = |i| f(i as f32 / CURVE_STEPS as f32);
        Self((0..=CURVE_STEPS).map(at).collect())
    }

    /// A smooth curve through points that are sorted by x: a natural cubic spline, like Adobe's.
    pub fn through(points: &[[f32; 2]]) -> Option<Self> {
        let n = points.len();
        let rising = points.windows(2).all(|p| p[1][0] > p[0][0]);
        if n < 2 || !rising || !points.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        // Solves for the slope at each point.
        let width = |i: usize| points[i + 1][0] - points[i][0];
        let rise = |i: usize| (points[i + 1][1] - points[i][1]) / width(i);
        let (mut upper, mut slope) = (vec![0.0f32; n], vec![0.0f32; n]);
        for i in 0..n {
            let (low, middle, high, right) = if i == 0 {
                (0.0, 2.0, 1.0, 3.0 * rise(0))
            } else if i == n - 1 {
                (1.0, 2.0, 0.0, 3.0 * rise(n - 2))
            } else {
                let (a, b) = (width(i - 1), width(i));
                let right = 3.0 * (b * rise(i - 1) + a * rise(i));
                (b, 2.0 * (a + b), a, right)
            };
            let (above, before) = if i > 0 {
                (upper[i - 1], slope[i - 1])
            } else {
                (0.0, 0.0)
            };
            let pivot = middle - low * above;
            upper[i] = high / pivot;
            slope[i] = (right - low * before) / pivot;
        }
        for i in (0..n - 1).rev() {
            slope[i] -= upper[i] * slope[i + 1];
        }
        Some(Self::from_fn(|x| {
            if x <= points[0][0] {
                return points[0][1];
            }
            let Some(next) = points.iter().position(|p| p[0] > x) else {
                return points[n - 1][1];
            };
            let (i, h) = (next - 1, width(next - 1));
            let t = (x - points[i][0]) / h;
            let start = points[i][1] * (1.0 + 2.0 * t) + h * slope[i] * t;
            let end = points[next][1] * (3.0 - 2.0 * t) + h * slope[next] * (t - 1.0);
            (start * (1.0 - t) * (1.0 - t) + end * t * t).clamp(0.0, 1.0)
        }))
    }

    pub fn at(&self, x: f32) -> f32 {
        let at = x.clamp(0.0, 1.0) * CURVE_STEPS as f32;
        let i = (at as usize).min(CURVE_STEPS - 1);
        self.0[i] + (self.0[i + 1] - self.0[i]) * (at - i as f32)
    }
}

/// Applies a curve to the brightest and the darkest channel and keeps the hue in between.
pub fn tone(rgb: Rgb, curve: impl Fn(f32) -> f32) -> Rgb {
    let high = rgb[0].max(rgb[1]).max(rgb[2]);
    let low = rgb[0].min(rgb[1]).min(rgb[2]);
    let (top, bottom) = (curve(high), curve(low));
    if high <= low {
        return [top; 3];
    }
    let slope = (top - bottom) / (high - low);
    rgb.map(|v| bottom + (v - low) * slope)
}

/// The colors a cube is made for. It gives back the same kind, except for the logarithmic ones,
/// which make finished sRGB pictures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    from_prophoto: Matrix,
    to_prophoto: Matrix,
    gamma: Gamma,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gamma {
    Linear,
    Srgb,
    Power(f32),
    Rec2020,
    Cineon,
    SLog3,
}

impl Space {
    pub const SRGB: Self = Self {
        from_prophoto: PROPHOTO_TO_SRGB,
        to_prophoto: SRGB_TO_PROPHOTO,
        gamma: Gamma::Srgb,
    };
    pub const CINEON: Self = Self {
        gamma: Gamma::Cineon,
        ..Self::SRGB
    };

    pub fn sony_log() -> Self {
        // S-Gamut3.Cine
        let from_prophoto = [
            [1.253367, -0.165189, -0.088197],
            [0.002930, 0.848642, 0.148479],
            [0.038467, 0.004547, 0.957346],
        ];
        Self::new(from_prophoto, Gamma::SLog3)
    }

    fn new(from_prophoto: Matrix, gamma: Gamma) -> Self {
        Self {
            to_prophoto: invert(&from_prophoto),
            from_prophoto,
            gamma,
        }
    }

    /// By the numbers that Adobe's files use.
    pub fn from_adobe(primaries: u32, gamma: u32) -> Option<Self> {
        let from_prophoto = match primaries {
            0 => PROPHOTO_TO_SRGB,
            1 => [
                [1.389521, -0.169320, -0.220201],
                [-0.228813, 1.231730, -0.002917],
                [-0.017637, -0.096265, 1.113902],
            ],
            2 => IDENTITY,
            3 => [
                [1.632465, -0.379690, -0.252850],
                [-0.153681, 1.166689, -0.013020],
                [0.010396, -0.062824, 1.052825],
            ],
            4 => [
                [1.200580, -0.057510, -0.143110],
                [-0.069928, 1.080608, -0.010690],
                [0.005544, -0.040799, 1.035644],
            ],
            _ => return None,
        };
        let gamma = match gamma {
            0 => Gamma::Linear,
            1 => Gamma::Srgb,
            2 => Gamma::Power(1.8),
            3 => Gamma::Power(2.2),
            4 => Gamma::Rec2020,
            _ => return None,
        };
        Some(Self::new(from_prophoto, gamma))
    }

    /// The cube expects the light of the scene, not a finished picture.
    pub fn is_scene(&self) -> bool {
        matches!(self.gamma, Gamma::Cineon | Gamma::SLog3)
    }

    /// From linear ProPhoto.
    pub fn enter(&self, rgb: Rgb) -> Rgb {
        multiply(&self.from_prophoto, rgb).map(|v| self.gamma.encode(v))
    }

    /// To linear ProPhoto.
    pub fn leave(&self, rgb: Rgb) -> Rgb {
        if self.is_scene() {
            return multiply(&SRGB_TO_PROPHOTO, rgb.map(decode));
        }
        multiply(&self.to_prophoto, rgb.map(|v| self.gamma.decode(v)))
    }
}

impl Gamma {
    fn encode(self, v: f32) -> f32 {
        let v = v.max(0.0);
        match self {
            Self::Linear => v,
            Self::Srgb => encode(v),
            Self::Power(p) => v.powf(1.0 / p),
            Self::Rec2020 if v < 0.018054 => 4.5 * v,
            Self::Rec2020 => 1.099297 * v.powf(0.45) - 0.099297,
            // Printing density: white at 685 and black at 95 of 1023, 0.002 per step.
            Self::Cineon => {
                let black = 10f32.powf((95.0 - 685.0) * 0.002 / 0.6);
                (685.0 + 300.0 * (v * (1.0 - black) + black).log10()) / 1023.0
            }
            Self::SLog3 if v >= 0.01125 => {
                (420.0 + ((v + 0.01) / 0.19).log10() * 261.5) / 1023.0
            }
            Self::SLog3 => (v * (171.210_29 - 95.0) / 0.01125 + 95.0) / 1023.0,
        }
    }

    fn decode(self, v: f32) -> f32 {
        let v = v.max(0.0);
        match self {
            Self::Linear => v,
            Self::Power(p) => v.powf(p),
            Self::Rec2020 if v < 4.5 * 0.018054 => v / 4.5,
            Self::Rec2020 => ((v + 0.099297) / 1.099297).powf(1.0 / 0.45),
            Self::Srgb | Self::Cineon | Self::SLog3 => decode(v),
        }
    }
}

/// Colors at the points of a grid, for red, green and blue from 0 to 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Cube {
    pub space: Space,
    size: usize,
    /// Blue changes fastest.
    cells: Vec<[f16; 3]>,
    /// Curves for each channel that come first.
    pub shaper: Option<Box<[Curve; 3]>>,
}

impl Cube {
    pub fn new(space: Space, size: usize, cells: impl Iterator<Item = Rgb>) -> Option<Self> {
        if !(2..=256).contains(&size) {
            return None;
        }
        let count = size * size * size;
        let mut all = Vec::with_capacity(count);
        all.extend(cells.take(count).map(|cell| cell.map(f16::from_f32)));
        let usable = all.len() == count && all.iter().flatten().all(|v| v.is_finite());
        usable.then_some(Self {
            space,
            size,
            cells: all,
            shaper: None,
        })
    }

    /// Looks up a color in the cube's own space.
    pub fn at(&self, mut rgb: Rgb) -> Rgb {
        if let Some(shaper) = &self.shaper {
            rgb = std::array::from_fn(|c| shaper[c].at(rgb[c]));
        }
        let cell = |i: usize| self.cells[i].map(f16::to_f32);
        interpolate(self.size, rgb.map(|v| v.clamp(0.0, 1.0)), cell)
    }

    /// From and to linear ProPhoto.
    pub fn apply(&self, rgb: Rgb, amount: f32) -> Rgb {
        let before = self.space.enter(rgb);
        let after = self.at(before);
        if self.space.is_scene() {
            return self.space.leave(after);
        }
        self.space.leave(mix(before.map(|v| v.min(1.0)), after, amount))
    }
}

/// Interpolates in a grid with `size` points per side between four corners, which keeps gray exact.
/// `at` is from 0 to 1; blue changes fastest. The shader does the same.
pub fn interpolate(size: usize, at: Rgb, cell: impl Fn(usize) -> Rgb) -> Rgb {
    let scaled = at.map(|v| v * (size - 1) as f32);
    let low = scaled.map(|v| (v as usize).min(size - 2));
    let part: Rgb = std::array::from_fn(|c| scaled[c] - low[c] as f32);
    let steps = [size * size, size, 1];
    let mut order = [0, 1, 2];
    order.sort_by(|a, b| part[*b].total_cmp(&part[*a]));
    let mut index = low[0] * steps[0] + low[1] * steps[1] + low[2];
    let mut share = 1.0 - part[order[0]];
    let mut sum = cell(index).map(|v| v * share);
    for (i, axis) in order.into_iter().enumerate() {
        index += steps[axis];
        share = part[axis] - order.get(i + 1).map_or(0.0, |next| part[*next]);
        let corner = cell(index);
        (0..3).for_each(|c| sum[c] += corner[c] * share);
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Rgb, b: Rgb, tolerance: f32) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() <= tolerance)
    }

    const COLORS: [Rgb; 6] = [
        [0.2, 0.4, 0.7],
        [0.9, 0.1, 0.3],
        [0.5, 0.5, 0.5],
        [0.0, 0.8, 0.1],
        [0.33, 0.32, 0.0],
        [1.0, 1.0, 1.0],
    ];

    #[test]
    fn hue_saturation_value_and_back() {
        for rgb in COLORS {
            assert!(close(from_hsv(to_hsv(rgb)), rgb, 1e-5), "{rgb:?}");
        }
    }

    #[test]
    fn hue_table_finds_its_cells() {
        // Turns by 10 degrees per hue step and brightens with saturation.
        let cells = (0..2 * 6 * 3).map(|i| {
            let (value, hue, saturation) = (i / 18, i / 3 % 6, i % 3);
            [hue as f32 * 10.0, 1.0, 1.0 + 0.1 * (saturation * value) as f32]
        });
        let table = HueSat::new([6, 3, 2], false, cells.collect()).unwrap();
        // Pure yellow at half brightness: hue step 1, saturation step 2, between both values.
        let [h, s, v] = to_hsv(table.apply([0.5, 0.5, 0.0], 1.0, 1.0));
        assert!((h - 70.0 / 60.0).abs() < 1e-4 && (s - 1.0).abs() < 1e-5, "{h} {s}");
        assert!((v - 0.55).abs() < 1e-5, "{v}");
        assert!(close(table.apply(COLORS[1], 0.0, 1.0), COLORS[1], 1e-5));
        assert!(HueSat::new([6, 3, 2], false, vec![[0.0; 3]; 35]).is_none());
    }

    #[test]
    fn curves_go_through_their_points() {
        let points = [[0.0, 0.0], [0.2, 0.1], [0.5, 0.6], [1.0, 1.0]];
        let curve = Curve::through(&points).unwrap();
        for [x, y] in points {
            assert!((curve.at(x) - y).abs() < 2e-3, "{x}: {}", curve.at(x));
        }
        let straight = Curve::through(&[[0.0, 0.0], [0.3, 0.3], [1.0, 1.0]]).unwrap();
        assert!((straight.at(0.77) - 0.77).abs() < 1e-5);
        assert!(Curve::through(&[[0.0, 0.0], [0.0, 1.0]]).is_none());
        assert!(Curve::through(&[[0.0, f32::NAN], [1.0, 1.0]]).is_none());
    }

    #[test]
    fn spaces_come_back_and_keep_white() {
        for primaries in 0..5 {
            for gamma in 0..5 {
                let space = Space::from_adobe(primaries, gamma).unwrap();
                assert!(close(space.enter([1.0; 3]), [1.0; 3], 1e-3), "{space:?}");
                let gray = [0.2, 0.25, 0.22]; // inside all of them
                assert!(close(space.leave(space.enter(gray)), gray, 1e-4), "{space:?}");
            }
        }
        // Published values for 18% gray and black.
        let sony = Space::sony_log().enter([0.18; 3]);
        assert!(close(sony, [420.0 / 1023.0; 3], 1e-3), "{sony:?}");
        assert!(close(Space::CINEON.enter([1.0; 3]), [685.0 / 1023.0; 3], 1e-3));
        assert!(close(Space::CINEON.enter([0.0; 3]), [95.0 / 1023.0; 3], 1e-3));
    }

    #[test]
    fn a_cube_that_changes_nothing() {
        for size in [2, 17, 33] {
            let at = |i: usize| i as f32 / (size - 1) as f32;
            let count = size * size * size;
            let cells = (0..count)
                .map(|i| [at(i / (size * size)), at(i / size % size), at(i % size)]);
            let cube = Cube::new(Space::SRGB, size, cells).unwrap();
            for rgb in COLORS {
                assert!(close(cube.at(rgb), rgb, 1e-3), "{size} {rgb:?}");
            }
        }
        assert!(Cube::new(Space::SRGB, 3, std::iter::empty()).is_none());
    }
}
