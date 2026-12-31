//! Finds out from a photo how far its lens spread the colors apart, for when neither the camera nor
//! a profile says so. Lenses enlarge red and blue a little differently than green. That shows at
//! every edge, more towards the corners.

use rayon::prelude::*;

use crate::raw::Negative;

/// How much farther from the middle red and blue are, as a share of the recorded radius of green:
/// `a + b * r * r`, with radii in units of half the diagonal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fringes {
    red: [f32; 2],
    blue: [f32; 2],
}

/// Tiles are squares of this many blocks of 2 x 2 pixels, and this many of them are looked at along
/// the long side.
const TILE: usize = 24;
const TILES: usize = 64;
/// Blocks around each tile. Colors can't be farther apart than one less.
const BORDER: usize = 5;
const SIDE: usize = TILE + 2 * BORDER;
/// No lens spreads them more than this, in units of half the diagonal.
const MOST: f32 = 0.004;
/// Sensors stop being linear before they are full.
const FULL: f32 = 0.9;

impl Fringes {
    #[cfg(test)]
    pub fn new(red: [f32; 2], blue: [f32; 2]) -> Self {
        Self { red, blue }
    }

    /// Red and blue radius, divided by that of green.
    pub fn at(&self, r: f32) -> [f32; 2] {
        let r = r.min(1.1);
        [self.red, self.blue].map(|[a, b]| 1.0 + a + b * r * r)
    }

    /// `None` if the photo can't tell, for example because its edges are out of focus. Takes some 20 ms.
    pub fn measure(negative: &Negative) -> Option<Self> {
        let mosaic = negative.mosaic()?;
        let size = [negative.width as f32, negative.height as f32];
        Self::of_blocks(|x, y| mosaic.block(x, y), mosaic.offset, size)
    }

    /// `block` gives red, green, green and blue of a block of pixels. The photo starts at pixel
    /// `offset` of the first one, and is `size` pixels large.
    fn of_blocks(
        block: impl Fn(i64, i64) -> [f32; 4] + Sync,
        offset: [usize; 2],
        size: [f32; 2],
    ) -> Option<Self> {
        let blocks = size.map(|side| side as usize / 2);
        if blocks[0].min(blocks[1]) < TILE * 4 {
            return None;
        }
        let step = (blocks[0].max(blocks[1]) as f32 / TILES as f32).max(TILE as f32);
        let half = size[0].hypot(size[1]) / 2.0;
        let count = blocks.map(|side| ((side - TILE) as f32 / step) as usize + 1);
        let found: Vec<[Option<Shift>; 2]> = (0..count[0] * count[1])
            .into_par_iter()
            .map(|i| {
                let corner = [i % count[0], i / count[0]].map(|i| (i as f32 * step) as usize);
                // From the middle of the photo to that of the tile, where the greens of a block meet.
                let way: [f32; 2] = std::array::from_fn(|i| {
                    (corner[i] * 2 + TILE) as f32 - offset[i] as f32 - size[i] / 2.0
                });
                let r = way[0].hypot(way[1]);
                if r < half * 0.15 {
                    return [None; 2];
                }
                let mut colors = [[0.0; SIDE * SIDE]; 3];
                #[expect(clippy::needless_range_loop)] // it is a place in all three
                for i in 0..SIDE * SIDE {
                    let at = |i: usize, corner: usize| (corner + i) as i64 - BORDER as i64;
                    let [red, a, b, blue] = block(at(i % SIDE, corner[0]), at(i / SIDE, corner[1]));
                    if red.max(blue).max(a).max(b) > FULL {
                        return [None; 2];
                    }
                    [colors[0][i], colors[1][i], colors[2][i]] = [red, (a + b) / 2.0, blue];
                }
                let out = way.map(|v| v / r);
                // Red is half a pixel before the middle of its block, and blue behind it.
                [(0, 0.25), (2, -0.25)].map(|(color, before)| {
                    let (shift, error) = shift(&colors[color], &colors[1], out)?;
                    let shift = (shift + before * (out[0] + out[1])) * 2.0 / half;
                    // Its content is found in green that much farther out.
                    Some(Shift { r: r / half, shift: -shift, error: error * 2.0 / half })
                })
            })
            .collect();
        let of = |color: usize| fit(found.iter().filter_map(|tile| tile[color]).collect(), half);
        let (red, blue) = (of(0), of(1));
        (red.is_some() || blue.is_some())
            .then(|| Self { red: red.unwrap_or_default(), blue: blue.unwrap_or_default() })
    }
}

/// How much farther out a color is than green in one tile, in units of half the diagonal.
#[derive(Clone, Copy, Debug)]
struct Shift {
    r: f32,
    shift: f32,
    /// How wrong that may be because of noise and a lack of edges.
    error: f32,
}

type Tile = [f32; SIDE * SIDE];

/// How far `out` in `green` one finds what is in the middle of `color`, and how certain that is. In
/// blocks. Brightness and contrast of the two may differ.
fn shift(color: &Tile, green: &Tile, out: [f32; 2]) -> Option<(f32, f32)> {
    let mut at = [0.0f32; 2];
    let mut error = 0.0;
    for round in 0..4 {
        let moved = moved(green, at);
        // color = a * green + b * (green to the right) + c * (green further down) + d
        let mut sums = [[0.0f64; 4]; 4];
        let mut mean = [0.0f64; 4];
        let each = || {
            (BORDER..BORDER + TILE).flat_map(|y| (BORDER..BORDER + TILE).map(move |x| y * SIDE + x))
        };
        let values = |i: usize| {
            let right = (moved[i + 1] - moved[i - 1]) / 2.0;
            let down = (moved[i + SIDE] - moved[i - SIDE]) / 2.0;
            [moved[i], right, down, color[i]].map(f64::from)
        };
        let n = (TILE * TILE) as f64;
        for i in each() {
            let v = values(i);
            for a in 0..4 {
                mean[a] += v[a] / n;
                for b in 0..4 {
                    sums[a][b] += v[a] * v[b];
                }
            }
        }
        for a in 0..4 {
            for b in 0..4 {
                sums[a][b] -= mean[a] * mean[b] * n;
            }
        }
        let inverse = inverse([0, 1, 2].map(|a| [0, 1, 2].map(|b| sums[a][b])))?;
        let [same, right, down] =
            inverse.map(|row| (0..3).map(|i| row[i] * sums[i][3]).sum::<f64>());
        // They have to look alike.
        let explained = same * sums[0][3] + right * sums[1][3] + down * sums[2][3];
        if same <= 0.0 || explained < sums[3][3] * 0.5 {
            return None;
        }
        at[0] += (right / same) as f32;
        at[1] += (down / same) as f32;
        if at[0].abs().max(at[1].abs()) > BORDER as f32 - 2.0 {
            return None;
        }
        if round == 3 {
            let noise = (sums[3][3] - explained).max(0.0) / n;
            let o = out.map(f64::from);
            let spread = o[0] * o[0] * inverse[1][1]
                + 2.0 * o[0] * o[1] * inverse[1][2]
                + o[1] * o[1] * inverse[2][2];
            error = (noise * spread).max(0.0).sqrt() / same;
        }
    }
    // Lenses only spread colors outwards or inwards. Anything else is something in the photo.
    // Red and blue pixels are 0.35 blocks away from the middle, though.
    let across = at[0] * out[1] - at[1] * out[0];
    (across.abs() < 0.9 && error.is_finite()).then_some((at[0] * out[0] + at[1] * out[1], error as f32))
}

/// `tile` as seen `by` farther right and down, with a Catmull-Rom curve between the values.
fn moved(tile: &Tile, by: [f32; 2]) -> Tile {
    let weights = |f: f32| {
        [
            f * (-0.5 + f * (1.0 - 0.5 * f)),
            1.0 + f * f * (-2.5 + 1.5 * f),
            f * (0.5 + f * (2.0 - 1.5 * f)),
            f * f * (-0.5 + 0.5 * f),
        ]
    };
    let along = |from: &Tile, by: f32, next: usize| {
        let whole = by.floor();
        let weights = weights(by - whole);
        let start = (whole as isize - 1) * next as isize;
        let mut to = [0.0; SIDE * SIDE];
        for (i, to) in to.iter_mut().enumerate() {
            *to = (0..4).map(|k| {
                let at = i as isize + start + (k * next) as isize;
                weights[k] * from[at.clamp(0, (SIDE * SIDE - 1) as isize) as usize]
            }).sum();
        }
        to
    };
    along(&along(tile, by[0], 1), by[1], SIDE)
}

fn inverse(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let minor = |a: usize, b: usize| {
        let (a1, a2, b1, b2) = ((a + 1) % 3, (a + 2) % 3, (b + 1) % 3, (b + 2) % 3);
        m[a1][b1] * m[a2][b2] - m[a1][b2] * m[a2][b1]
    };
    let size = (0..3).map(|b| m[0][b] * minor(0, b)).sum::<f64>();
    let scale = m[0][0] * m[1][1] * m[2][2];
    (scale > 0.0 && size > scale * 1e-9)
        .then(|| [0, 1, 2].map(|a| [0, 1, 2].map(|b| minor(b, a) / size)))
}

/// `[a, b]` so that `r * (a + b * r * r)` fits most tiles. Colored things have edges of their own, so
/// tiles that disagree with the others count less.
fn fit(tiles: Vec<Shift>, half: f32) -> Option<[f32; 2]> {
    // Differences below a tenth of a pixel are never certain, and can't be seen.
    let pixel = 1.0 / half;
    let tiles: Vec<Shift> =
        tiles.into_iter().filter(|t| t.shift.abs() < MOST && t.error < pixel / 2.0).collect();
    let mut found = [0.0f64; 2];
    let mut wide = pixel; // how far off tiles usually are
    let mut unsure = f64::INFINITY;
    for _ in 0..12 {
        // Without evidence, the colors are where they belong.
        let doubt = |usual: f32| 1.0 / f64::from(usual * usual);
        let mut m = [[doubt(1e-3), 0.0], [0.0, doubt(1e-3)]];
        let mut v = [0.0f64; 2];
        for tile in &tiles {
            let r = f64::from(tile.r);
            let terms = [r, r * r * r];
            let off = f64::from(tile.shift) - terms[0] * found[0] - terms[1] * found[1];
            let error = f64::from(tile.error.hypot(wide / 2.0).hypot(pixel / 10.0));
            let weight = 1.0 / (error * error * (1.0 + (off / error).powi(2)).powi(2));
            for a in 0..2 {
                v[a] += weight * terms[a] * f64::from(tile.shift);
                for b in 0..2 {
                    m[a][b] += weight * terms[a] * terms[b];
                }
            }
        }
        let size = m[0][0] * m[1][1] - m[0][1] * m[1][0];
        // How wrong the result may be, not far from the corners.
        let r = 0.8f64;
        unsure = r * ((m[1][1] - 2.0 * r * r * m[0][1] + r.powi(4) * m[0][0]) / size).sqrt();
        found = [
            (v[0] * m[1][1] - v[1] * m[0][1]) / size,
            (v[1] * m[0][0] - v[0] * m[1][0]) / size,
        ];
        let mut off: Vec<f32> = tiles
            .iter()
            .map(|t| (t.shift - t.r * (found[0] as f32 + found[1] as f32 * t.r * t.r)).abs())
            .collect();
        if off.is_empty() {
            return None;
        }
        let middle = off.len() / 2;
        wide = *off.select_nth_unstable_by(middle, f32::total_cmp).1;
    }
    (unsure < f64::from(pixel) * 0.15).then_some(found.map(|v| v as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [f32; 2] = [3000.0, 2000.0];

    /// Blobs of all sizes, by pixels from the middle of the photo.
    fn scene(x: f32, y: f32) -> f32 {
        let wave = |a: f32, b: f32, c: f32| (x * a + y * b + 3.0 * (x * c - y * a * 0.3).sin()).sin();
        0.3 + 0.08 * (wave(0.11, 0.07, 0.013) + wave(-0.05, 0.13, 0.021) + wave(0.031, -0.043, 0.008))
    }

    /// What a sensor sees of it when red and blue are enlarged.
    fn block(offset: [usize; 2], scale: impl Fn(f32) -> [f32; 2]) -> impl Fn(i64, i64) -> [f32; 4] {
        move |x, y| {
            let half = SIZE[0].hypot(SIZE[1]) / 2.0;
            let pixel = |dx: i64, dy: i64, color: usize| {
                let x = (x * 2 + dx - offset[0] as i64) as f32 + 0.5 - SIZE[0] / 2.0;
                let y = (y * 2 + dy - offset[1] as i64) as f32 + 0.5 - SIZE[1] / 2.0;
                let [red, blue] = scale(x.hypot(y) / half);
                let by = [red, 1.0, blue][color];
                scene(x / by, y / by) * [0.5, 1.0, 0.7][color]
            };
            [pixel(0, 0, 0), pixel(1, 0, 1), pixel(0, 1, 1), pixel(1, 1, 2)]
        }
    }

    #[test]
    fn enlarged_colors_are_found() {
        for offset in [[0, 0], [1, 1]] {
            let truth = Fringes { red: [0.0004, 0.0008], blue: [-0.001, 0.0006] };
            let found = Fringes::of_blocks(block(offset, |r| truth.at(r)), offset, SIZE).unwrap();
            for r in [0.3, 0.6, 0.9] {
                for (found, truth) in found.at(r).iter().zip(truth.at(r)) {
                    let pixels = (found - truth).abs() * r * SIZE[0].hypot(SIZE[1]) / 2.0;
                    assert!(pixels < 0.1, "{offset:?} {r}: {found} {truth}");
                }
            }
        }
    }

    #[test]
    fn photos_that_show_nothing_change_nothing() {
        assert_eq!(Fringes::of_blocks(|_, _| [0.2; 4], [0, 0], SIZE), None);
        assert_eq!(Fringes::of_blocks(|_, _| [f32::NAN; 4], [0, 0], SIZE), None);
        // Noise that differs between the colors.
        let noise = |x: i64, y: i64| {
            [0, 1, 2, 3].map(|c| {
                let mut v = (y * 100_000 + x * 4 + c + 1_000_000) as u64;
                for _ in 0..3 {
                    v = (v ^ (v >> 31)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                }
                (v >> 40) as f32 / (1 << 24) as f32 * 0.5
            })
        };
        assert_eq!(Fringes::of_blocks(noise, [0, 0], SIZE), None);
        assert_eq!(Fringes::of_blocks(|_, _| [0.2; 4], [0, 0], [30.0, 20.0]), None);
    }
}
