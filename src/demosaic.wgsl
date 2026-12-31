// Fills in the two colors that each pixel of a Bayer sensor doesn't see. Works on strips of the
// photo with a border, in four steps that each draw into a texture of their own.
//
// All values are white balanced and on a scale like a square root, so that noise and contrast are
// about the same in dark and bright areas. Green is the average of two estimates, because each is
// better in other photos: one looks at how the difference between the colors changes along rows and
// columns (after Zhang and Wu, 2005), the other at brightness on both sides and prefers the
// direction with less change (like RCD). Red and blue follow from their difference to green.

struct Params {
    black: vec4f,     // by position in the pattern: x % 2 + y % 2 * 2 on the sensor
    scale: vec4f,     // to 1 for white, times white balance
    color: vec4u,     // 0 red, 1 green, 2 blue
    wb: vec4f,
    origin: vec2i,    // where on the sensor the first pixel of a strip is
    data: vec2i,      // where on the sensor the uploaded values start
    first: vec2i,     // the part of the sensor that has values, both ends included
    last: vec2i,
    top: vec2i,       // from places in the photo to places in the strip
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var sensor: texture_2d<u32>;
@group(0) @binding(2) var values: texture_2d<f32>;
@group(0) @binding(3) var differences: texture_2d<f32>;
@group(0) @binding(4) var statistics: texture_2d<f32>;
@group(0) @binding(5) var greens: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32((i << 1u) & 2u) * 2.0 - 1.0, 1.0 - f32(i & 2u) * 2.0, 0.0, 1.0);
}

const DARK = 0.004;
const ROOT = 0.06324555; // of DARK

fn bend(v: f32) -> f32 {
    // Noise below black goes on in a straight line.
    return select(v / (2.0 * ROOT), sqrt(max(v, 0.0) + DARK) - ROOT, v > 0.0);
}

fn unbend(v: vec3f) -> vec3f {
    let up = v + ROOT;
    return select(v * 2.0 * ROOT, up * up - DARK, v > vec3f(0.0));
}

fn color_at(p: vec2i) -> u32 {
    let at = p + params.origin;
    return params.color[(at.x & 1) + (at.y & 1) * 2];
}

@fragment
fn fs_values(@builtin(position) at: vec4f) -> @location(0) f32 {
    var p = vec2i(at.xy) + params.origin;
    // Goes on mirrored outside of the sensor, which keeps the pattern.
    p = select(p, 2 * params.first - p, p < params.first);
    p = select(p, 2 * params.last - p, p > params.last);
    p = clamp(p, params.first, params.last);
    let i = (p.x & 1) + (p.y & 1) * 2;
    let v = f32(textureLoad(sensor, p - params.data, 0).r);
    return bend((v - params.black[i]) * params.scale[i]);
}

fn value(p: vec2i) -> f32 {
    return textureLoad(values, p, 0).r;
}

// Green minus the other color of the row, and of the column.
@fragment
fn fs_differences(@builtin(position) at: vec4f) -> @location(0) vec2f {
    let p = vec2i(at.xy);
    let x = vec2i(1, 0);
    let y = vec2i(0, 1);
    let v = value(p);
    let row = (value(p - x) + value(p + x) + v) / 2.0 - (value(p - 2 * x) + value(p + 2 * x)) / 4.0;
    let column = (value(p - y) + value(p + y) + v) / 2.0 - (value(p - 2 * y) + value(p + 2 * y)) / 4.0;
    return select(vec2f(row, column) - v, v - vec2f(row, column), color_at(p) == 1u);
}

// Smooth differences along the row and the column, how vertical the detail is, and brightness.
@fragment
fn fs_statistics(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let p = vec2i(at.xy);
    var weights = array(0.203125, 0.1796875, 0.1171875, 0.0703125, 0.03125);
    var smooth_ = textureLoad(differences, p, 0).rg * weights[0];
    var row: array<f32, 9>;
    var column: array<f32, 9>;
    for (var i = 0; i < 9; i++) {
        row[i] = value(p + vec2i(i - 4, 0));
        column[i] = value(p + vec2i(0, i - 4));
    }
    for (var i = 1; i < 5; i++) {
        smooth_ += weights[i] * vec2f(
            textureLoad(differences, p - vec2i(i, 0), 0).r + textureLoad(differences, p + vec2i(i, 0), 0).r,
            textureLoad(differences, p - vec2i(0, i), 0).g + textureLoad(differences, p + vec2i(0, i), 0).g,
        );
    }
    var change = vec2f(1e-10);
    for (var i = 0; i < 3; i++) {
        let across = row[i] + row[i + 6] - 3.0 * (row[i + 1] + row[i + 5]) - row[i + 2] - row[i + 4] + 6.0 * row[i + 3];
        let down = column[i] + column[i + 6] - 3.0 * (column[i + 1] + column[i + 5]) - column[i + 2] - column[i + 4] + 6.0 * column[i + 3];
        change += vec2f(across * across, down * down);
    }
    let corners = value(p + vec2i(-1, -1)) + value(p + vec2i(1, -1)) + value(p + vec2i(-1, 1)) + value(p + vec2i(1, 1));
    let light = row[4] / 4.0 + (row[3] + row[5] + column[3] + column[5]) / 8.0 + corners / 16.0;
    return vec4f(smooth_, change.y / (change.x + change.y), light);
}

// The most likely difference in one direction, and how uncertain that is.
fn likely(p: vec2i, step: vec2i, c: i32) -> vec2f {
    var sum = 0.0;
    var squares = 0.0;
    var noise = 0.0;
    for (var i = -4; i <= 4; i++) {
        let low = textureLoad(statistics, p + step * i, 0)[c];
        let off = low - textureLoad(differences, p + step * i, 0)[c];
        sum += low;
        squares += low * low;
        noise += off * off;
    }
    let mean = sum / 9.0;
    let real = max(squares / 9.0 - mean * mean, 0.0) + 1e-9;
    let random = noise / 9.0 + 1e-9;
    let share = real / (real + random);
    return vec2f(mean + (textureLoad(differences, p, 0)[c] - mean) * share, random * share);
}

// Green as seen from one side, and how much changes there.
fn side(p: vec2i, step: vec2i, here: f32, light: f32) -> vec2f {
    let next = value(p + step);
    let second = value(p + 2 * step);
    let change = 1e-5 + abs(next - value(p - step)) + abs(here - second)
        + abs(next - value(p + 3 * step)) + abs(second - value(p + 4 * step));
    let there = textureLoad(statistics, p + 2 * step, 0).a;
    return vec2f(next * (1.0 + (light - there) / (max(light + there, 0.0) + 0.1)), change);
}

@fragment
fn fs_green(@builtin(position) at: vec4f) -> @location(0) f32 {
    let p = vec2i(at.xy);
    let here = value(p);
    if color_at(p) == 1u {
        return here;
    }
    let x = vec2i(1, 0);
    let y = vec2i(0, 1);
    let row = likely(p, x, 0);
    let column = likely(p, y, 1);
    let first = here + (row.x * column.y + column.x * row.y) / (row.y + column.y);

    let statistic = textureLoad(statistics, p, 0);
    let around = (textureLoad(statistics, p + vec2i(-1, -1), 0).b + textureLoad(statistics, p + vec2i(1, -1), 0).b
        + textureLoad(statistics, p + vec2i(-1, 1), 0).b + textureLoad(statistics, p + vec2i(1, 1), 0).b) / 4.0;
    let vertical = select(statistic.b, around, abs(0.5 - statistic.b) < abs(0.5 - around));
    let up = side(p, -y, here, statistic.a);
    let down = side(p, y, here, statistic.a);
    let left = side(p, -x, here, statistic.a);
    let right = side(p, x, here, statistic.a);
    let from_column = (up.x * down.y + down.x * up.y) / (up.y + down.y);
    let from_row = (left.x * right.y + right.x * left.y) / (left.y + right.y);
    let second = mix(from_column, from_row, vertical);
    return (first + second) / 2.0;
}

fn green(p: vec2i) -> f32 {
    return textureLoad(greens, p, 0).r;
}

// The color that belongs to a red or blue pixel, minus green.
fn difference(p: vec2i) -> f32 {
    return value(p) - green(p);
}

@fragment
fn fs_colors(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let p = vec2i(at.xy) + params.top;
    let g = green(p);
    let color = color_at(p);
    var here: f32;  // of this pixel's color, or of the color left and right of it
    var other: f32;
    if color == 1u {
        // Two neighbors have the color, the other two are between four that have.
        let row = difference(p + vec2i(-1, 0)) + difference(p + vec2i(1, 0));
        let column = difference(p + vec2i(0, -1)) + difference(p + vec2i(0, 1));
        let beside = difference(p + vec2i(-2, -1)) + difference(p + vec2i(-2, 1)) + difference(p + vec2i(2, -1)) + difference(p + vec2i(2, 1));
        let above = difference(p + vec2i(-1, -2)) + difference(p + vec2i(1, -2)) + difference(p + vec2i(-1, 2)) + difference(p + vec2i(1, 2));
        here = g + row / 4.0 + (2.0 * row + above) / 16.0;
        other = g + column / 4.0 + (2.0 * column + beside) / 16.0;
    } else {
        here = value(p);
        other = g + (difference(p + vec2i(-1, -1)) + difference(p + vec2i(1, -1))
            + difference(p + vec2i(-1, 1)) + difference(p + vec2i(1, 1))) / 4.0;
    }
    let is_red = select(color, color_at(p + vec2i(1, 0)), color == 1u) == 0u;
    let bent = select(vec3f(other, g, here), vec3f(here, g, other), is_red);
    return vec4f(unbend(bent) / params.wb.rgb, 0.0);
}
