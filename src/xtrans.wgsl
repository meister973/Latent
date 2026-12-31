// Fills in the two colors that each pixel of an X-Trans sensor doesn't see. Works on strips of the
// photo with a border, in steps that each draw into a texture of their own.
//
// All values are white balanced and on a scale like a square root, so that noise and contrast are
// about the same in dark and bright areas. Each missing color is a weighted sum of the 7x7 values
// around the pixel. The weights follow the direction of the detail there: they are a sum of six
// sets, each times a number made from the direction. The sets were fitted to photos, see
// `tools/fit-xtrans.py`. Weights that depend on the local direction are an idea from RAISR (Romano,
// Isidoro and Milanfar, 2016), which sorts directions into classes instead.

struct Params {
    black: vec4f,     // by position: x % 2 + y % 2 * 2 on the sensor
    gain: vec4f,      // to 1 for white
    wb: vec4f,
    origin: vec2i,    // where on the sensor the first pixel of a strip is
    data: vec2i,      // where on the sensor the uploaded values start
    first: vec2i,     // the part of the sensor that has values, both ends included
    last: vec2i,
    low: vec2i,       // where to mirror the values to go on outside of that part
    high: vec2i,
    top: vec2i,       // from places in the photo to places in the strip
    shift: vec2i,     // from places on the sensor to places in the pattern
};

const LIGHT_TAPS = 25u;
const TAPS = 49u;
const PAIRS = 3u; // of sets of weights

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var sensor: texture_2d<u32>;
@group(0) @binding(2) var values: texture_2d<f32>;
@group(0) @binding(3) var lights: texture_2d<f32>;
@group(0) @binding(4) var slopes: texture_2d<f32>;
@group(0) @binding(5) var directions: texture_2d<f32>;
// For each of the 6x6 places in the pattern. `weights` are for the two missing colors, red before
// green before blue, and of two sets.
@group(0) @binding(6) var<storage, read> light_weights: array<f32>;
@group(0) @binding(7) var<storage, read> weights: array<vec4f>;
@group(0) @binding(8) var<storage, read> pattern: array<u32>;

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

// Where in the pattern a place on the sensor is.
fn place(at: vec2i) -> u32 {
    let p = vec2u(at + params.shift) % 6u;
    return p.y * 6u + p.x;
}

@fragment
fn fs_values(@builtin(position) at: vec4f) -> @location(0) f32 {
    var p = vec2i(at.xy) + params.origin;
    p = select(p, 2 * params.low - p, p < params.first);
    p = select(p, 2 * params.high - p, p > params.last);
    let i = (p.x & 1) + (p.y & 1) * 2;
    let v = f32(textureLoad(sensor, p - params.data, 0).r);
    return bend((v - params.black[i]) * params.gain[i] * params.wb[pattern[place(p)]]);
}

// Brightness: a quarter red, half green and a quarter blue.
@fragment
fn fs_light(@builtin(position) at: vec4f) -> @location(0) f32 {
    let p = vec2i(at.xy);
    let at_weight = place(p + params.origin) * LIGHT_TAPS;
    var sum = 0.0;
    for (var i = 0u; i < LIGHT_TAPS; i++) {
        let to = vec2i(vec2u(i % 5u, i / 5u)) - 2;
        sum += textureLoad(values, p + to, 0).r * light_weights[at_weight + i];
    }
    return sum;
}

fn light(p: vec2i) -> f32 {
    return textureLoad(lights, p, 0).r;
}

// Squares and product of how brightness changes along x and y.
@fragment
fn fs_slopes(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let p = vec2i(at.xy);
    let a = light(p + vec2i(-1, -1));
    let b = light(p + vec2i(1, -1));
    let c = light(p + vec2i(-1, 1));
    let d = light(p + vec2i(1, 1));
    let x = (light(p + vec2i(1, 0)) - light(p + vec2i(-1, 0))) / 4.0 + (b - a + d - c) / 8.0;
    let y = (light(p + vec2i(0, 1)) - light(p + vec2i(0, -1))) / 4.0 + (c - a + d - b) / 8.0;
    // Small numbers would lose too much in 16 bits.
    return vec4f(x * x, y * y, x * y, 0.0) * 1000.0;
}

fn smoothed(p: vec2i, step: vec2i) -> vec3f {
    var sum = 7.0 * textureLoad(slopes, p, 0).rgb;
    var factors = array(6.0, 3.0, 1.0);
    for (var i = 0; i < 3; i++) {
        let to = step * (i + 1);
        sum += factors[i] * (textureLoad(slopes, p - to, 0).rgb + textureLoad(slopes, p + to, 0).rgb);
    }
    return sum / 27.0;
}

@fragment
fn fs_smooth(@builtin(position) at: vec4f) -> @location(0) vec4f {
    return vec4f(smoothed(vec2i(at.xy), vec2i(1, 0)), 0.0);
}

// Points to twice the angle of the detail. As long as 1 if all of it has the same direction.
@fragment
fn fs_direction(@builtin(position) at: vec4f) -> @location(0) vec2f {
    let s = smoothed(vec2i(at.xy), vec2i(0, 1));
    return vec2f(s.x - s.y, 2.0 * s.z) / (s.x + s.y + 0.01);
}

@fragment
fn fs_colors(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let p = vec2i(at.xy) + params.top;
    let here = place(p + params.origin);
    let d = textureLoad(directions, p, 0).rg;
    let size = length(d);
    let color = pattern[here];
    let twice = vec2f(d.x * d.x - d.y * d.y, 2.0 * d.x * d.y) / (size + 1e-9);
    let first = vec4f(1.0, 1.0, d.x, d.x);
    let second = vec4f(d.y, d.y, twice.x, twice.x);
    let third = vec4f(twice.y, twice.y, size, size);
    var at_weight = here * TAPS * PAIRS;
    var sum = vec4f(0.0);
    for (var i = 0u; i < TAPS; i++) {
        let to = vec2i(vec2u(i % 7u, i / 7u)) - 3;
        let weight = first * weights[at_weight] + second * weights[at_weight + 1u] + third * weights[at_weight + 2u];
        sum += weight * textureLoad(values, p + to, 0).r;
        at_weight += PAIRS;
    }
    let known = textureLoad(values, p, 0).r;
    let missing = sum.xy + sum.zw;
    var bent = vec3f(missing, known);
    if color == 0u {
        bent = vec3f(known, missing);
    } else if color == 1u {
        bent = vec3f(missing.x, known, missing.y);
    }
    return vec4f(unbend(bent) / params.wb.rgb, 0.0);
}
