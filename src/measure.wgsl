// Small numbers about a large photo, worked out where it is: on the graphics card.

struct Params {
    wb: vec4f,
    step: vec2i, // pixels of the photo for each pixel here
    unit: f32, // same as in image.wgsl
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var photo: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32((i << 1u) & 2u) * 2.0 - 1.0, 1.0 - f32(i & 2u) * 2.0, 0.0, 1.0);
}

@fragment
fn fs_shrink(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let corner = vec2i(at.xy) * params.step;
    var sum = vec4f(0.0);
    for (var y = 0; y < params.step.y; y++) {
        for (var x = 0; x < params.step.x; x++) {
            sum += textureLoad(photo, corner + vec2i(x, y), 0);
        }
    }
    return sum / f32(params.step.x * params.step.y);
}

const BLOCK = 16;
// Neighbors closer than this share noise, because demosaicing made them from the same values.
const LAG = 3;
// Keeps the square root from blowing up noise in black areas. Same as in image.wgsl.
const DARK = 0.004;

// How different neighbors are in one square of pixels: brightness, color, and whether to trust it.
// Differences leave out slow changes like a sky.
@fragment
fn fs_noise(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let corner = vec2i(at.xy) * params.step;
    var block: array<array<vec3f, BLOCK>, BLOCK>;
    var bright = 0.0;
    for (var y = 0; y < BLOCK; y++) {
        for (var x = 0; x < BLOCK; x++) {
            let v = textureLoad(photo, corner + vec2i(x, y), 0).rgb * params.wb.rgb;
            bright = max(bright, max(v.r, max(v.g, v.b)));
            let root = sqrt(max(v + DARK * params.unit, vec3f(0.0)));
            let gray = dot(root, vec3f(0.25, 0.5, 0.25));
            block[y][x] = vec3f(gray, root.r - gray, root.b - gray);
        }
    }
    var sum = vec3f(0.0);
    for (var y = 0; y < BLOCK - LAG; y++) {
        for (var x = 0; x < BLOCK - LAG; x++) {
            let across = block[y][x] - block[y][x + LAG];
            let down = block[y][x] - block[y + LAG][x];
            sum += across * across + down * down;
        }
    }
    // Two differences per pixel, each with twice the variance.
    let mean = sum / f32((BLOCK - LAG) * (BLOCK - LAG) * 4);
    // Clipped areas have no noise.
    return vec4f(sqrt(mean.x), sqrt((mean.y + mean.z) / 2.0), f32(bright < 0.9), 0.0);
}
