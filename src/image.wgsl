// Draws the visible part of one image. The color math mirrors Look::to_srgb in look.rs.

struct Params {
    wb: vec4f,
    from_camera: array<vec4f, 3>,
    luma: vec3f,
    gain: f32,
    highlights: f32,
    shadows: f32,
    mid_gray: f32,
    sharpness: f32,
    clarity: f32,
    texture: f32,
    // Work out what the sensor clipped from the colors that it didn't.
    recover: u32,
    // The light has colors outside of sRGB, and `colors` starts from linear ProPhoto.
    open: u32,
    // How much each camera color counts for the brightness of surroundings, and what is added. All 0 if highlights
    // and shadows look at each pixel by itself. See regions.rs.
    around: vec4f,
    // The widget's top-left corner and size, in units of the cropped photo.
    view_min: vec2f,
    view_size: vec2f,
    // From there to texture coordinates: crop, straighten, perspective, rotate, camera orientation.
    // To be divided by the third number.
    uv: mat3x3f,
    // Of brightness and color, measured in `stable` values. See measure.rs.
    noise: vec2f,
    // For brightness and color. 1 suits the measured noise.
    noise_reduction: vec2f,
    // Amount, midpoint, roundness and feather, all in units of 1.
    vignette: vec4f,
    // Amount and roughness in units of 1, size in pixels.
    grain: vec3f,
    // How much of `denoised` to show.
    denoised: f32,
    // Of the cropped photo, in pixels.
    size: vec2f,
    mask_count: u32,
    // The mask to show in red, -1 for nothing or -2 for clipping.
    overlay: i32,
    // What each mask adds where it is full.
    masks: array<Strength, 16>,
    // What the lens does, see lens.rs. From texture coordinates to steps of `lens`.
    lens_center: vec2f,
    lens_scale: vec2f,
    has_lens: u32,
    // Red and blue are at other places than green.
    fringes: u32,
    // Interpolate when magnified, instead of showing the pixels.
    smooth_pixels: u32,
    // The render target does the gamma encoding.
    linear_target: u32,
    // Radius in pixels, and how much of even areas to leave out.
    sharpening: vec2f,
    // How much color to take out of purple and green seams, in units of 1.
    defringe: vec2f,
    has_monitor: u32,
    // A bit for each mask that has curves.
    bent: u32,
    // Of the color space, if it doesn't need the curve of `monitor_curve`. Otherwise 0.
    monitor_power: f32,
    // Whether this is a raw that is sharpened by itself, see look::Basics.
    is_sharpened: u32,
    // What light of 1 is in other photos. Merged ones have room for more, see merge.rs.
    unit: f32,
    // How much more care it takes to clean this photo, from 0 to 1. See look::Basics.
    noisy: f32,
    // From texture coordinates to those of `lines`.
    line_scale: vec2f,
    film: Emulsion,
    // By distance from the middle: how much closer to it red, green and blue were recorded, and how
    // much brighter they have to be.
    lens: array<vec4f, LENS_STEPS>,
    // The colors of the monitor, see display.rs.
    monitor: array<vec4f, 3>,
    monitor_curve: array<vec4f, MONITOR_STEPS>,
    // What the curves of each mask add: the one for brightness, then red, green and blue.
    bends: array<array<vec4f, BEND_STEPS>, 16>,
}
const BEND_STEPS = 65;
const MONITOR_STEPS = 65;
const LENS_STEPS = 129;

// What a film does besides its colors, see film.rs. All sizes are in pixels of the photo.
struct Emulsion {
    // How far light spreads in red, green and blue, and how much stronger small differences become.
    blur: vec4f,
    // The share of the light that the base throws back, and how far away the brightest of it is.
    glow: vec4f,
    // For brightnesses from FAINTEST stops, one apart: how many stops red, green and blue change with the noise
    // of each layer, and how large that is in the last number.
    grain: array<array<vec4f, 3>, LIGHTS>,
}
const LIGHTS = 16;
const FAINTEST = -8.0;

// See mask.rs.
struct Strength {
    exposure: f32,
    contrast: f32,
    highlights: f32,
    shadows: f32,
    whites: f32,
    blacks: f32,
    clarity: f32,
    texture: f32,
    dehaze: f32,
    saturation: f32,
    temperature: f32,
    tint: f32,
    sharpness: f32,
    noise: f32,
    color_noise: f32,
    hue: f32,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var image: texture_2d<f32>;
@group(0) @binding(2) var pixel_sampler: sampler;
@group(0) @binding(3) var smooth_sampler: sampler;
// The same photo after AI noise reduction, or just the same photo again.
@group(0) @binding(4) var denoised_image: texture_2d<f32>;
// What to show for each linear color. See grade.rs.
@group(0) @binding(5) var colors: texture_3d<f32>;
// The weights of each mask.
@group(0) @binding(6) var mask_layers: texture_2d_array<f32>;
// Slope and height of the lines from the brightness of a pixel to that of its surroundings. See regions.rs.
@group(0) @binding(7) var lines: texture_2d<f32>;

struct VertexOut {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VertexOut {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return VertexOut(vec4f(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0), p);
}

fn decode(v: vec3f) -> vec3f {
    return select(pow((v + 0.055) / 1.055, vec3f(2.4)), v / 12.92, v <= vec3f(0.04045));
}

fn encode(v: vec3f) -> vec3f {
    return select(1.055 * pow(v, vec3f(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3f(0.0031308));
}

// The same for values that sRGB doesn't have: what is below 0 mirrors what is above.
fn decode_any(v: vec3f) -> vec3f {
    return sign(v) * decode(abs(v));
}

fn encode_any(v: vec3f) -> vec3f {
    return sign(v) * encode(abs(v));
}

// What the monitor needs to show this sRGB color. The same as Display::show.
fn on_monitor(rgb: vec3f) -> vec3f {
    let light = decode_any(rgb);
    let own = vec3f(
        dot(params.monitor[0].rgb, light),
        dot(params.monitor[1].rgb, light),
        dot(params.monitor[2].rgb, light),
    );
    if params.monitor_power > 0.0 {
        return pow(clamp(own, vec3f(0.0), vec3f(1.0)), vec3f(1.0 / params.monitor_power));
    }
    let at = encode(clamp(own, vec3f(0.0), vec3f(1.0))) * f32(MONITOR_STEPS - 1);
    let low = min(vec3u(at), vec3u(MONITOR_STEPS - 2u));
    let part = at - vec3f(low);
    return vec3f(
        mix(params.monitor_curve[low.r].r, params.monitor_curve[low.r + 1u].r, part.r),
        mix(params.monitor_curve[low.g].g, params.monitor_curve[low.g + 1u].g, part.g),
        mix(params.monitor_curve[low.b].b, params.monitor_curve[low.b + 1u].b, part.b),
    );
}

struct Recovered {
    cam: vec4f,
    // From 0 to 1, where nothing is known.
    blown: f32,
}

// The same as look::recovered.
fn recovered(texel: vec4f, wb: vec4f) -> Recovered {
    let peak = max(wb.r, max(wb.g, wb.b));
    let least = min(texel.r, min(texel.g, texel.b));
    var cam = max(texel.rgb * wb.rgb, vec3f(0.0));
    let root = pow(cam, vec3f(1.0 / 3.0));
    let middle = (root.gbr + root.brg) * 0.5;
    cam = mix(cam, max(cam, middle * middle * middle), smoothstep(vec3f(0.95), vec3f(0.99), texel.rgb));
    cam = min(mix(cam, vec3f(peak), smoothstep(0.95, 0.99, least)), vec3f(peak));
    return Recovered(vec4f(cam, 0.0), smoothstep(0.7, 1.0, least));
}

// How much brighter a pixel is than its surroundings, in stops. The same as regions::detail.
fn detail_here(texel: vec4f, uv: vec2f) -> f32 {
    let line = textureSampleLevel(lines, smooth_sampler, uv * params.line_scale, 0.0);
    let stops = log2(max(dot(texel.rgb, params.around.rgb), 0.0) + params.around.w);
    return clamp(stops - (line.r * stops + line.g), -4.0, 4.0);
}

fn regions(luma: f32, around: f32, gain: f32, mask: Strength, blown: f32) -> f32 {
    let headroom = max(log2(gain / params.mid_gray), 1.0);
    let highlights = clamp(params.highlights + mask.highlights, -0.34, 0.34);
    let shadows = clamp(params.shadows + mask.shadows, -4.0, 4.0);
    let stops = log2(max(around, 1e-6) / params.mid_gray);
    let height = stops / headroom;
    var bright = smoothstep(0.0, 0.65, height);
    if highlights < 0.0 {
        bright *= 1.0 - select(smoothstep(0.65, 1.0, log2(max(luma, 1e-6) / params.mid_gray) / headroom), blown, params.recover != 0u);
    }
    let dark = smoothstep(0.5, 4.5, -stops);
    return exp2(highlights * headroom * bright + shadows * dark);
}

// Looks a color up between the four nearest points of the grid, which keeps gray exact.
fn show(linear: vec3f) -> vec3f {
    const END = 8.0;
    const BEND = 16.0 / 33.0;
    let root = sqrt(max(linear, vec3f(0.0)));
    let last = i32(textureDimensions(colors).x) - 1;
    let place = min(root / (root + BEND) * ((END + BEND) / END), vec3f(1.0)) * f32(last);
    let low = min(vec3i(place), vec3i(last - 1));
    let part = place - vec3f(low);
    // The way from the low to the high corner takes the largest step first.
    var first = vec3i(1, 0, 0);
    var large = part.x;
    if part.y > large { first = vec3i(0, 1, 0); large = part.y; }
    if part.z > large { first = vec3i(0, 0, 1); large = part.z; }
    var third = vec3i(0, 0, 1);
    var small = part.z;
    if part.y < small { third = vec3i(0, 1, 0); small = part.y; }
    if part.x < small { third = vec3i(1, 0, 0); small = part.x; }
    let middle = part.x + part.y + part.z - large - small;
    if large == small {
        first = vec3i(1, 0, 0);
        third = vec3i(0, 0, 1);
    }
    return textureLoad(colors, low, 0).rgb * (1.0 - large)
        + textureLoad(colors, low + first, 0).rgb * (large - middle)
        + textureLoad(colors, low + 1 - third, 0).rgb * (middle - small)
        + textureLoad(colors, low + 1, 0).rgb * small;
}

// How far from green the lens put red and blue. The same for everything one pixel looks at.
var<private> to_red: vec2f;
var<private> to_blue: vec2f;

// Next to each other when magnified, unless `smooth_pixels` says otherwise.
fn read(uv: vec2f, zoom: f32) -> vec4f {
    if params.smooth_pixels != 0u {
        return read_level(uv, zoom);
    }
    // Rounding must not turn full size into slightly smaller, which would be blurred.
    let level = select(zoom, 0.0, zoom < 0.001);
    var v = vec4f(0.0);
    // Without the AI, both are the same photo.
    if params.denoised < 1.0 {
        v = textureSampleLevel(image, pixel_sampler, uv, level) * (1.0 - params.denoised);
    }
    if params.denoised > 0.0 {
        v += textureSampleLevel(denoised_image, pixel_sampler, uv, level) * params.denoised;
    }
    return v;
}

// Between pixels, without the blur of averaging four of them: a Catmull-Rom curve through 16, in 9
// samples. Only for the largest copy of the photo.
fn sharp(photo: texture_2d<f32>, uv: vec2f) -> vec4f {
    let size = vec2f(textureDimensions(photo));
    let at = uv * size - 0.5;
    let f = fract(at);
    let corner = floor(at) + 0.5;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let x = vec3f(corner.x - 1.0, corner.x + w2.x / w12.x, corner.x + 2.0) / size.x;
    let y = vec3f(corner.y - 1.0, corner.y + w2.y / w12.y, corner.y + 2.0) / size.y;
    let wx = vec3f(w0.x, w12.x, w3.x);
    let wy = vec3f(w0.y, w12.y, w3.y);
    var sum = vec4f(0.0);
    for (var j = 0; j < 3; j++) {
        for (var i = 0; i < 3; i++) {
            sum += textureSampleLevel(photo, smooth_sampler, vec2f(x[i], y[j]), 0.0) * wx[i] * wy[j];
        }
    }
    return sum;
}

fn read_sharp(uv: vec2f) -> vec4f {
    var v = vec4f(0.0);
    if params.denoised < 1.0 {
        v = aligned(image, uv) * (1.0 - params.denoised);
    }
    if params.denoised > 0.0 {
        v += aligned(denoised_image, uv) * params.denoised;
    }
    return v;
}

fn aligned(photo: texture_2d<f32>, uv: vec2f) -> vec4f {
    var v = sharp(photo, uv);
    if params.fringes != 0u {
        v.r = sharp(photo, uv + to_red).r;
        v.b = sharp(photo, uv + to_blue).b;
    }
    return v;
}

fn detail(v: vec4f) -> f32 {
    return dot(v.rgb, vec3f(0.25, 0.5, 0.25));
}

// Camera colors as square roots, in which noise is about equally strong everywhere.
fn stable(uv: vec2f, level: f32) -> vec3f {
    return stabilized(read_level(uv, level));
}
fn stabilized(texel: vec4f) -> vec3f {
    return sqrt(max(texel.rgb * params.wb.rgb + dark(), vec3f(0.0)));
}
// How far a place is from blown out, from 0 to 1. What the sensor clipped has the wrong color.
fn unclipped(texel: vec4f) -> f32 {
    return 1.0 - smoothstep(0.7, 0.95, max(texel.r, max(texel.g, texel.b)));
}
const DARK = 0.004;
// Next to strong noise, DARK is so little that the noise in dark places is much stronger than measured, and would
// look like colors of the photo.
fn dark() -> f32 {
    return DARK * params.unit + params.noisy * 50.0 * params.noise.y * params.noise.y;
}
const GRAY = vec3f(0.25, 0.5, 0.25);

// Averages the surroundings of a pixel, as far as they look the same. Similarity is judged on
// shrunk copies of the photo, which have less noise. `level` is the copy that matches the zoom.
// `strength` is for brightness and color. 1 suits the measured noise.
fn reduce_noise(texel: vec4f, uv: vec2f, level: f32, strength: vec2f) -> vec4f {
    let px = 1.0 / vec2f(textureDimensions(image));
    let here = sqrt(max(texel.rgb * params.wb.rgb + dark(), vec3f(0.0)));
    var gray = dot(here, GRAY);
    var color = here - gray;
    // Shrinking the photo has averaged some of the noise away already.
    let noise = params.noise * exp2(-level) * (1.0 - 0.9 * params.denoised);

    if strength.x > 0.0 {
        let step = px * exp2(level) * (1.25 + 0.25 * strength.x);
        let middle = dot(stable(uv, level + 1.0), GRAY);
        let tolerance = 1.0 / (noise.x * strength.x * 1.2 + 1e-5);
        var sum = vec2f(0.0);
        for (var y = -2; y <= 2; y++) {
            for (var x = -2; x <= 2; x++) {
                let at = uv + vec2f(f32(x), f32(y)) * step;
                let v = dot(stable(at, level), GRAY);
                let difference = (dot(stable(at, level + 1.0), GRAY) - middle) * tolerance;
                let weight = exp(-0.5 * difference * difference - f32(x * x + y * y) / 6.0);
                sum += vec2f(v, 1.0) * weight;
            }
        }
        gray = mix(gray, sum.x / sum.y, min(strength.x * 2.0, 1.0));
    }
    if strength.y > 0.0 {
        let coarse = level + 2.0;
        // Fewer and wider steps do for what every raw gets, which has to be quick.
        let is_little = strength.y <= 0.5;
        let reach = select(3, 2, is_little);
        let wide = select(1.0, 1.35, is_little);
        let step = px * exp2(coarse) * (1.0 + strength.y) * wide;
        // Strong noise is still there in the small copy, and only what looks like the middle counts.
        let middle = stable(uv, coarse + params.noisy);
        let middle_gray = dot(middle, GRAY);
        let middle_color = middle - middle_gray;
        let gray_tolerance = 1.0 / (noise.x * strength.y * 2.0 + 0.01 * sqrt(params.unit));
        let color_tolerance = 1.0 / (noise.y * strength.y * 1.5 + 1e-5);
        // In the small copy, edges are a mix of both sides. Next to something blown out, that isn't a color of
        // the photo at all, and nothing tells it from one.
        var trusted = unclipped(texel);
        var sum = vec4f(0.0);
        for (var y = -reach; y <= reach; y++) {
            for (var x = -reach; x <= reach; x++) {
                let far = x * x + y * y;
                if is_little && far > 5 {
                    continue;
                }
                let there = read_level(uv + vec2f(f32(x), f32(y)) * step, coarse);
                let v = stabilized(there);
                let v_gray = dot(v, GRAY);
                let v_color = v - v_gray;
                let a = (v_gray - middle_gray) * gray_tolerance;
                let b = (v_color - middle_color) * color_tolerance;
                let weight = exp(-0.5 * (a * a + dot(b, b)) - f32(far) * wide * wide / 12.0);
                let share = unclipped(there);
                sum += vec4f(v_color, 1.0) * weight * share;
                if far <= 2 {
                    trusted = min(trusted, share);
                }
            }
        }
        // More of a change than noise can make is from the other side of an edge, or a small thing of another
        // color. Single pixels can be further off than that in very noisy photos.
        let change = sum.rgb / max(sum.w, 1e-5) - color;
        let most = noise.y * max(strength.y, 1.0) * (3.0 + 6.0 * params.noisy) + 1e-5;
        let is_noise = (1.0 - smoothstep(most, 2.0 * most, length(change))) * smoothstep(0.0, 0.05, sum.w);
        color += change * is_noise * trusted * min(strength.y * 2.0, 1.0);
    }
    let clean = max(gray + color, vec3f(0.0));
    // Averages of roots, squared, are darker than averages of light, by the square of what was taken away. Dark
    // places would turn darker and green.
    let taken = clean - here;
    let lost = params.noisy * dot(taken * taken, GRAY);
    return vec4f((clean * clean - dark() + lost) / params.wb.rgb, texel.a);
}

// 1 for this hue and those nearby, both in degrees.
fn is_hue(hue: f32, wanted: f32, width: f32) -> f32 {
    let away = abs(hue - wanted);
    return 1.0 - smoothstep(width * 0.6, width, min(away, 360.0 - away));
}

// How purple (x) and how green (y) balanced camera colors look, from 0 to 1.
fn purple_green(cam: vec4f) -> vec2f {
    let light = max(vec3f(
        dot(params.from_camera[0], cam),
        dot(params.from_camera[1], cam),
        dot(params.from_camera[2], cam),
    ), vec3f(0.0));
    let high = max(light.r, max(light.g, light.b));
    let range = high - min(light.r, min(light.g, light.b));
    if range <= 0.02 * high {
        return vec2f(0.0);
    }
    var hue = 0.0;
    if high == light.r {
        hue = (light.g - light.b) / range;
    } else if high == light.g {
        hue = 2.0 + (light.b - light.r) / range;
    } else {
        hue = 4.0 + (light.r - light.g) / range;
    }
    hue = (hue + select(0.0, 6.0, hue < 0.0)) * 60.0;
    return vec2f(is_hue(hue, 285.0, 60.0), is_hue(hue, 130.0, 55.0)) * range / high;
}

// Gives purple and green seams next to bright things the color of what is around them.
fn defringe(texel: vec4f, uv: vec2f, level: f32) -> vec4f {
    let least = min(min(params.wb.x, params.wb.y), min(params.wb.z, params.wb.w));
    let gains = params.wb / least;
    // Without the limit, blown out places would be purple.
    let cam = min(texel * gains, vec4f(1.0));
    let own = purple_green(cam) * vec2f(params.defringe > vec2f(0.0));
    if max(own.x, own.y) <= 0.0 {
        return texel;
    }
    let kind = select(vec2f(0.0, 1.0), vec2f(1.0, 0.0), own.x > own.y);
    let strength = dot(own, kind);
    // Seams are a few pixels wide, more of them in larger photos.
    let size = vec2f(textureDimensions(image));
    let wide = max(max(size.x, size.y) / 3000.0, exp2(level));
    var brightest = 0.0;
    var darkest = 1e6;
    var alike = 0.0;
    var others = vec3f(0.0);
    for (var i = 0; i < 16; i++) {
        let angle = f32(i) * 0.7853982;
        let way = vec2f(cos(angle), sin(angle)) * wide * select(2.0, 5.0, i > 7);
        let around = min(read_level(uv + way / size, log2(wide)) * gains, vec4f(1.0));
        let v = max(dot(around.rgb, GRAY), 0.0) + 0.005 * params.unit;
        brightest = max(brightest, v);
        darkest = min(darkest, v);
        if i > 7 {
            let same = smoothstep(0.3, 0.6, dot(purple_green(around), kind) / strength);
            alike += same;
            // All count the same, or dark things would get the color of the sky behind them.
            others += max(around.rgb, vec3f(0.0)) / (v + 0.02 * params.unit) * (1.0 - same);
        }
    }
    // A seam goes on in two directions. In more of them, it is the edge of a thing with this color.
    let thin = 1.0 - smoothstep(2.2, 3.6, alike);
    let edge = smoothstep(1.0, 2.5, log2(brightest / darkest)) * smoothstep(0.08, 0.3, brightest / params.unit);
    let share = dot(params.defringe, kind) * smoothstep(0.02, 0.12, strength) * thin * edge;
    if share <= 0.0 {
        return texel;
    }
    let color = (others + 1e-4) / (dot(others, GRAY) + 1e-4);
    let filled = color * max(dot(cam.rgb, GRAY), 0.0);
    // The fourth color of the few cameras that have one is a second green.
    return mix(texel, vec4f(filled, filled.g) / gains, share);
}

// Unsharp mask on brightness, against what is around it. Returns the gain for this pixel.
fn sharpen(texel: vec4f, uv: vec2f, level: f32, sharpness: f32, noise_reduction: f32) -> f32 {
    let px = 1.0 / vec2f(textureDimensions(image));
    var around = 0.0;
    let radius = params.sharpening.x;
    if radius == 1.0 {
        around = (detail(read(uv + vec2f(px.x, 0.0), level)) + detail(read(uv - vec2f(px.x, 0.0), level))
            + detail(read(uv + vec2f(0.0, px.y), level)) + detail(read(uv - vec2f(0.0, px.y), level))) / 4.0;
    } else {
        // Two rings of 8 and 4 places.
        for (var i = 0; i < 12; i++) {
            let angle = f32(i) * 0.7853982 * select(1.0, 2.0, i > 7) + select(0.0, 0.7853982, i > 7);
            let way = vec2f(cos(angle), sin(angle)) * radius * select(1.0, 0.5, i > 7);
            around += detail(read_level(uv + way * px, level)) / 12.0;
        }
    }
    // The constant keeps noise in deep shadows from being sharpened.
    let base = max(around, 0.0) + 0.01 * params.unit;
    var edge = (detail(texel) - around) / base;
    // Don't bring back what noise reduction takes away.
    var least_edge = 3.0 * min(noise_reduction, 1.0);
    if params.is_sharpened != 0u {
        // What every raw gets must not make noise much stronger, whether that is reduced or not. Where the
        // AI was, there is less of it, as in reduce_noise.
        least_edge = max(least_edge, 1.2) * (1.0 - 0.9 * params.denoised);
    }
    let grain = least_edge * params.noise.x / sqrt(base);
    edge = sign(edge) * max(abs(edge) - grain, 0.0);
    let masking = params.sharpening.y;
    if masking > 0.0 {
        // Brightness that changes over a few pixels, compared to how bright it is. In a smaller copy,
        // or noise would count as well.
        let step = px * exp2(level) * 2.0;
        let across = detail(read_level(uv + vec2f(step.x, 0.0), level + 1.0)) - detail(read_level(uv - vec2f(step.x, 0.0), level + 1.0));
        let down = detail(read_level(uv + vec2f(0.0, step.y), level + 1.0)) - detail(read_level(uv - vec2f(0.0, step.y), level + 1.0));
        let change = length(vec2f(across, down)) / base;
        let least = 0.3 * masking * masking + 0.01;
        edge *= smoothstep(0.5 * least, 1.5 * least, change);
    }
    return clamp(1.0 + sharpness * edge, 0.5, 2.0);
}

// Always between pixels, in a copy of the photo that is smaller by `level` halvings.
fn read_level(uv: vec2f, level: f32) -> vec4f {
    var v = vec4f(0.0);
    if params.denoised < 1.0 {
        v = one_level(image, uv, level) * (1.0 - params.denoised);
    }
    if params.denoised > 0.0 {
        v += one_level(denoised_image, uv, level) * params.denoised;
    }
    return v;
}

fn one_level(photo: texture_2d<f32>, uv: vec2f, level: f32) -> vec4f {
    var v = textureSampleLevel(photo, smooth_sampler, uv, level);
    if params.fringes != 0u {
        v.r = textureSampleLevel(photo, smooth_sampler, uv + to_red, level).r;
        v.b = textureSampleLevel(photo, smooth_sampler, uv + to_blue, level).b;
    }
    return v;
}

// Brightness around a pixel in stops, blurred smoothly over about 3 pixels of mip `level`.
fn surroundings(uv: vec2f, level: f32) -> f32 {
    let size = vec2f(textureDimensions(image, i32(level)));
    // A cubic B-spline made of 4 samples between pixels.
    let at = uv * size - 0.5;
    let f = fract(at);
    let corner = floor(at) + 0.5;
    let g = 1.0 - f;
    let w0 = g * g * g / 6.0;
    let w1 = (4.0 - 6.0 * f * f + 3.0 * f * f * f) / 6.0;
    let w3 = f * f * f / 6.0;
    let w2 = 1.0 - w0 - w1 - w3;
    let before = w0 + w1;
    let after = w2 + w3;
    let a = (corner - 1.0 + w1 / before) / size;
    let b = (corner + 1.0 + w3 / after) / size;
    let light = (brightness(vec2f(a.x, a.y), level) * before.x + brightness(vec2f(b.x, a.y), level) * after.x) * before.y
        + (brightness(vec2f(a.x, b.y), level) * before.x + brightness(vec2f(b.x, b.y), level) * after.x) * after.y;
    return log2(max(light, 0.0) + 0.002);
}

// The same for levels between two copies. The zoom isn't the same everywhere with a corrected lens or
// perspective, and a jump from one copy to the next would show.
fn surroundings_between(uv: vec2f, level: f32) -> f32 {
    let low = floor(level);
    let part = level - low;
    let near = surroundings(uv, low);
    if part == 0.0 {
        return near;
    }
    return mix(near, surroundings(uv, low + 1.0), part);
}

fn brightness(uv: vec2f, level: f32) -> f32 {
    return dot(textureSampleLevel(image, smooth_sampler, uv, level).rgb * params.wb.rgb, GRAY);
}

// The gain for more or less contrast between a pixel's surroundings nearby and further away.
fn local_contrast(uv: vec2f, level: f32, clarity: f32, fine: f32) -> f32 {
    let full = vec2f(textureDimensions(image));
    let last = f32(textureNumLevels(image) - 1u);
    // Everything is relative to the size of the photo.
    let scale = log2(max(full.x, full.y) / 1024.0);
    var stops = 0.0;
    if clarity != 0.0 {
        let near = clamp(floor(scale), level, last);
        let far = clamp(floor(scale + 3.5), near, last);
        let d = surroundings_between(uv, near) - surroundings_between(uv, far);
        stops += clarity * 0.9 * d / (1.0 + abs(d));
    }
    if fine != 0.0 {
        let near = clamp(floor(scale - 2.0), level, last);
        let far = clamp(floor(scale + 0.5), near, last);
        let d = surroundings_between(uv, near) - surroundings_between(uv, far);
        stops += fine * 1.2 * d / (1.0 + 1.5 * abs(d));
    }
    return exp2(stops);
}

fn vignette(shown: vec2f) -> f32 {
    let amount = params.vignette.x;
    let roundness = params.vignette.z;
    let shape = params.size / max(params.size.x, params.size.y);
    // From an ellipse to a circle, or the other way to a rectangle.
    let stretch = mix(vec2f(1.0), shape, max(roundness, 0.0));
    let power = 2.0 + 6.0 * max(-roundness, 0.0);
    let from_middle = abs(shown * 2.0 - 1.0) * stretch;
    let away = pow(from_middle, vec2f(power));
    let corner = pow(stretch, vec2f(power));
    let distance = pow((away.x + away.y) / (corner.x + corner.y), 1.0 / power);
    let start = 0.35 + 0.55 * params.vignette.y;
    let soft = 0.02 + 0.5 * params.vignette.w;
    return exp2(amount * 2.5 * smoothstep(start - soft, start + soft, distance));
}

// Random but always the same for a point of a grid. From PCG3D (Jarzynski and Olano, 2020).
fn random(at: vec2i, layer: u32) -> f32 {
    var v = vec3u(vec2u(at), layer) * 1664525u + 1013904223u;
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    v ^= v >> vec3u(16u);
    v.x += v.y * v.z;
    return f32(v.x >> 8u) / 16777215.0 - 0.5;
}

fn clumps(at: vec2f, layer: u32) -> f32 {
    let corner = vec2i(floor(at));
    let f = fract(at);
    let s = f * f * (3.0 - 2.0 * f);
    let top = mix(random(corner, layer), random(corner + vec2i(1, 0), layer), s.x);
    let bottom = mix(random(corner + vec2i(0, 1), layer), random(corner + vec2i(1, 1), layer), s.x);
    return mix(top, bottom, s.y);
}

// Like silver in film: strongest in the middle tones.
fn grain(pixel: vec2f, footprint: f32, gray: f32) -> f32 {
    let size = params.grain.z;
    // Turned, so that the grid of the noise doesn't line up with the pixels.
    let at = vec2f(pixel.x * 0.8 - pixel.y * 0.6, pixel.x * 0.6 + pixel.y * 0.8) / size;
    let fine = clumps(at * 1.7, 0u) + clumps(at * 1.7 + 0.5, 1u);
    let coarse = clumps(at * 0.6, 2u) * 2.0;
    let mixed = mix(fine, coarse, params.grain.y * 0.7);
    // Seen from further away, grain averages out.
    let fade = 1.0 / max(footprint / size, 1.0);
    return mixed * fade * params.grain.x * (0.05 + 0.6 * sqrt(max(gray * (1.0 - gray), 0.0)));
}

// Light spreads in a film, and most in the red layer, which is the lowest. A bell curve over 5x5 pixels in 9
// samples, some of them between two pixels.
fn spread(texel: vec4f, uv: vec2f, footprint: f32) -> vec4f {
    // Of what is shown. Seen from further away, it is as sharp as anything else.
    let p = max(footprint, 1.0);
    let wide = params.film.blur.rgb / p;
    if max(wide.r, max(wide.g, wide.b)) < 0.2 {
        return texel;
    }
    let narrow = 1.0 / max(wide * wide, vec3f(0.01));
    let first = exp(-0.5 * narrow);
    let second = exp(-2.0 * narrow);
    let weight = first + second;
    let away = (1.0 + second.g / max(weight.g, 1e-9)) * p / vec2f(textureDimensions(image));
    var sum = texel.rgb;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            if x != 0 || y != 0 {
                let there = read_level(uv + vec2f(f32(x), f32(y)) * away, log2(p)).rgb;
                sum += there * select(vec3f(1.0), weight, x != 0) * select(vec3f(1.0), weight, y != 0);
            }
        }
    }
    let all = 1.0 + 2.0 * weight;
    return vec4f(sum / (all * all), texel.a);
}

// At edges, developer is used up on the bright side and left over on the dark one: small differences become
// larger, over about 10 micrometers.
fn edges(uv: vec2f, level: f32) -> f32 {
    // Light spreads over 229 micrometers in `glow`, so this is 20.
    let around = max(log2(params.film.glow.w * 0.09), 0.0);
    if level > around + 0.5 {
        return 1.0;
    }
    let own = log2(max(brightness(uv, level), 0.0) + 0.002);
    return exp2(params.film.blur.w * clamp(own - surroundings(uv, around), -1.0, 1.0));
}

// What the base of the film throws back into the layers around bright things, in the colors of `texel`.
// Light that meets its back at more than 42 degrees comes back completely, so most of it lands in a ring around
// where it came in. How bright the ring is follows from the angle: with t = tan(angle), a share of
// (1 + t0^2) / (1 + t^2) lands outside of t.
fn thrown_back(uv: vec2f, level: f32, wb: vec4f) -> array<vec3f, 2> {
    const STEPS = 20;
    const START = 0.916;
    // Another pattern for each pixel, or a lamp would show it.
    let turned = random(vec2i(uv * vec2f(textureDimensions(image)) / exp2(floor(level))), 77u) * 1.6;
    let px = 1.0 / vec2f(textureDimensions(image));
    let last = f32(textureNumLevels(image) - 1u);
    var near = vec4f(0.0);
    var all = vec4f(0.0);
    // At night, what is as bright as the sensor can tell is a lamp, and those are much brighter than that. By
    // day it is the sky or something white, and not by much.
    let scene = textureSampleLevel(image, smooth_sampler, uv, max(last - 2.0, 0.0));
    let night = 1.0 - smoothstep(0.03, 0.25, max(scene.r, max(scene.g, scene.b)));
    for (var i = 0; i < STEPS; i++) {
        let share = (f32(i) + 0.5) / f32(STEPS);
        var t = START * sqrt(share * 4.0);
        var weight = 0.4;
        if share > 0.25 {
            t = sqrt((1.0 + START * START) / (1.0 - (share - 0.25) / 0.77) - 1.0);
            // It crosses the dark layer at an angle, which takes away more.
            weight = exp(-2.0 * (sqrt(1.0 + t * t) - 1.356));
        }
        let away = t / START * params.film.glow.w;
        let angle = f32(i) * 2.3999632 + turned;
        let at = uv + vec2f(cos(angle), sin(angle)) * away * px;
        let texel = textureSampleLevel(image, smooth_sampler, at, clamp(log2(away), level, last));
        let most = clamp(max(texel.r, max(texel.g, texel.b)), 0.0, 1.0);
        let brighter = 2.0 * smoothstep(0.85, 1.0, most) + 24.0 * night * most * most * most;
        let light = min(max(texel.rgb * wb.rgb, vec3f(0.0)), vec3f(max(wb.r, max(wb.g, wb.b)))) * (1.0 + brighter);
        all += vec4f(light, 1.0) * weight;
        weight *= exp(-1.5 * t);
        near += vec4f(light, 1.0) * weight;
    }
    return array<vec3f, 2>(all.rgb / all.w, near.rgb / near.w);
}

// The light at which films are white, the same as look::BASE_GAIN.
const WHITE = 2.05;

// The grain of a film: each layer has its own clumps of dye, at the same place of the photo however it is
// cropped or shown. It changes the light, and what the film makes of that hides it in black and white.
fn film_grain(light: vec3f, uv: vec2f, footprint: f32) -> vec3f {
    let size = params.film.grain[0][0].w;
    let place = uv * vec2f(textureDimensions(image)) / size;
    // Seen from further away, clumps average out like all noise.
    let p = footprint / size / 1.35;
    let fade = 1.0 / sqrt(1.0 + vec2f(p * p, p * p / 4.84));
    // Each photo has its own.
    let own = bitcast<u32>(params.noise.x) % 9973u * 8u;
    var stops = vec3f(0.0);
    for (var i = 0; i < 3; i++) {
        let angle = 0.6 + f32(i) * 0.5;
        let way = vec2f(cos(angle), sin(angle));
        let at = vec2f(place.x * way.x - place.y * way.y, place.x * way.y + place.y * way.x) + 17.3 * f32(i);
        let layer = own + u32(i) * 2u;
        let noise = clumps(at, layer) * fade.x + 0.5 * clumps(at / 2.2 + 0.4, layer + 1u) * fade.y;
        let step = clamp(log2(max(light[i], 1e-9) / params.mid_gray) - FAINTEST, 0.0, f32(LIGHTS - 1));
        let low = min(u32(step), u32(LIGHTS - 2));
        stops += noise * mix(params.film.grain[low][i], params.film.grain[low + 1u][i], step - f32(low)).rgb;
    }
    // What the sensor clipped was brighter than it says, and is just white.
    let shown = 1.0 - smoothstep(0.6, 1.0, min(light.r, min(light.g, light.b)) / WHITE);
    return light * exp2(clamp(stops * shown, vec3f(-4.0), vec3f(4.0)));
}

// How much each mask counts at this place.
var<private> weights: array<f32, 16>;

// Adds up all masks at a place.
fn masked(uv: vec2f) -> Strength {
    var sum = Strength();
    for (var i = 0u; i < params.mask_count; i++) {
        let weight = textureSampleLevel(mask_layers, smooth_sampler, uv, i, 0.0).r;
        weights[i] = weight;
        let mask = params.masks[i];
        sum.exposure += mask.exposure * weight;
        sum.contrast += mask.contrast * weight;
        sum.highlights += mask.highlights * weight;
        sum.shadows += mask.shadows * weight;
        sum.whites += mask.whites * weight;
        sum.blacks += mask.blacks * weight;
        sum.clarity += mask.clarity * weight;
        sum.texture += mask.texture * weight;
        sum.dehaze += mask.dehaze * weight;
        sum.saturation += mask.saturation * weight;
        sum.temperature += mask.temperature * weight;
        sum.tint += mask.tint * weight;
        sum.sharpness += mask.sharpness * weight;
        sum.noise += mask.noise * weight;
        sum.color_noise += mask.color_noise * weight;
        sum.hue += mask.hue * weight;
    }
    return sum;
}

// The curves of all masks together at a brightness.
fn bent(v: f32) -> vec4f {
    let at = clamp(v, 0.0, 1.0) * f32(BEND_STEPS - 1);
    let low = min(u32(at), BEND_STEPS - 2u);
    var sum = vec4f(v);
    for (var i = 0u; i < params.mask_count; i++) {
        if (params.bent & (1u << i)) != 0u {
            sum += mix(params.bends[i][low], params.bends[i][low + 1u], at - f32(low)) * weights[i];
        }
    }
    return clamp(sum, vec4f(0.0), vec4f(1.0));
}

// The same as Here::curve in mask.rs, and what sRGB doesn't have stays as far from the ends.
fn curved(color: vec3f) -> vec3f {
    let rgb = clamp(color, vec3f(0.0), vec3f(1.0));
    let high = max(rgb.r, max(rgb.g, rgb.b));
    let low = min(rgb.r, min(rgb.g, rgb.b));
    let top = bent(high).x;
    let bottom = bent(low).x;
    var toned = vec3f(top);
    if high > low {
        toned = bottom + (rgb - low) * (top - bottom) / (high - low);
    }
    return vec3f(bent(toned.r).y, bent(toned.g).z, bent(toned.b).w) + color - rgb;
}

// Turns a color by some radians in OKLab. The same as grade::turn.
fn turn(rgb: vec3f, angle: f32) -> vec3f {
    let light = decode_any(rgb);
    let cones = cube_root(vec3f(
        dot(light, vec3f(0.41222147, 0.53633254, 0.051445995)),
        dot(light, vec3f(0.2119035, 0.6806995, 0.10739696)),
        dot(light, vec3f(0.08830246, 0.28171885, 0.6299787)),
    ));
    let lightness = dot(cones, vec3f(0.21045426, 0.7936178, -0.004072047));
    let a = dot(cones, vec3f(1.9779985, -2.4285922, 0.4505937));
    let b = dot(cones, vec3f(0.025904037, 0.78277177, -0.80867577));
    let s = sin(angle);
    let c = cos(angle);
    let lab = vec3f(lightness, a * c - b * s, a * s + b * c);
    let root = vec3f(
        dot(lab, vec3f(1.0, 0.39633778, 0.21580376)),
        dot(lab, vec3f(1.0, -0.105561346, -0.06385417)),
        dot(lab, vec3f(1.0, -0.08948418, -1.2914855)),
    );
    let back = root * root * root;
    return encode_any(vec3f(
        dot(back, vec3f(4.0767417, -3.3077116, 0.23096994)),
        dot(back, vec3f(-1.268438, 2.6097574, -0.34131938)),
        dot(back, vec3f(-0.0041960863, -0.7034186, 1.7076147)),
    ));
}

fn cube_root(v: vec3f) -> vec3f {
    return sign(v) * pow(abs(v), vec3f(1.0 / 3.0));
}

// Masks don't move colors any further out of sRGB than they are.
fn limit(moved: vec3f, before: vec3f) -> vec3f {
    return clamp(moved, min(before, vec3f(0.0)), max(before, vec3f(1.0)));
}

fn dehaze(rgb: vec3f, amount: f32) -> vec3f {
    if amount < 0.0 {
        return mix(rgb, vec3f(0.75), -amount * 0.45);
    }
    let haze = 0.2 * amount;
    let gray = gray_of(rgb);
    let clear = pow(max(gray - haze * (1.0 - gray), 0.0), 1.0 - 0.25 * amount);
    let gain = clear / max(gray, 1e-4);
    return clear + (rgb * gain - clear) * (1.0 + 0.2 * amount);
}
const LUMA = vec3f(0.2126, 0.7152, 0.0722);

// The same as look::gray_of.
fn gray_of(rgb: vec3f) -> f32 {
    return dot(clamp(rgb, vec3f(0.0), vec3f(1.0)), LUMA);
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4f {
    let shown = params.view_min + in.uv * params.view_size;
    let projected = params.uv * vec3f(shown, 1.0);
    let corrected = projected.xy / projected.z;
    var uv = corrected;
    var lens_gain = 1.0;
    if params.has_lens != 0u {
        let way = corrected - params.lens_center;
        let step = min(length(way * params.lens_scale), f32(LENS_STEPS - 1));
        let low = min(u32(step), LENS_STEPS - 2u);
        let bend = mix(params.lens[low], params.lens[low + 1u], step - f32(low));
        uv = params.lens_center + way * bend.g;
        to_red = way * (bend.r - bend.g);
        to_blue = way * (bend.b - bend.g);
        lens_gain = bend.a;
    }
    let texels = uv * vec2f(textureDimensions(image));
    let footprint = max(length(dpdx(texels)), length(dpdy(texels)));
    let level = max(log2(footprint), 0.0);
    var texel = vec4f(0.0);
    if params.smooth_pixels == 0u {
        texel = read(uv, level);
    } else {
        // A corrected lens changes the footprint within the photo. A limit at 1 would show there as a circle.
        let near = 1.0 - smoothstep(1.2, 1.5, footprint);
        if near > 0.0 {
            texel = read_sharp(uv) * near;
        }
        if near < 1.0 {
            texel += read_level(uv, level) * (1.0 - near);
        }
    }
    var gain = 1.0;
    let mask = masked(uv);
    var any_sharpness = params.sharpness != 0.0;
    for (var i = 0u; i < params.mask_count; i++) {
        any_sharpness |= params.masks[i].sharpness != 0.0;
    }
    let less_noise = clamp(params.noise_reduction + vec2f(mask.noise, mask.color_noise), vec2f(0.0), vec2f(2.0));
    // Seen from further away, what is around a pixel is the pixel itself.
    let sharpened = 1.0 - smoothstep(1.0, 1.5, level - log2(max(params.sharpening.x, 1.0)));
    if any_sharpness && sharpened > 0.0 {
        gain = mix(1.0, sharpen(texel, uv, level, max(params.sharpness + mask.sharpness, -1.0), less_noise.x), sharpened);
    }
    if any(params.film.blur.rgb > vec3f(0.0)) {
        texel = spread(texel, uv, footprint);
    }
    // Seen from further away there is no noise left.
    if any(less_noise > vec2f(0.0)) && level < 3.0 {
        texel = reduce_noise(texel, uv, level, less_noise);
    }
    if any(params.defringe > vec2f(0.0)) {
        texel = defringe(texel, uv, level);
    }
    let place = vec4f(shown, corrected);
    if any(place < vec4f(-1e-4)) || any(place > vec4f(1.0001)) {
        discard;
    }
    // The same steps as in Look::to_srgb_with.
    let shift = vec4f(mask.temperature, -mask.tint, -mask.temperature, -mask.tint);
    let wb = params.wb * exp2(shift);
    let least = min(min(wb.x, wb.y), min(wb.z, wb.w));
    let exposure = params.gain * lens_gain * exp2(mask.exposure) * least;
    // The most that any color can be.
    var peak = 1.0;
    var blown = 0.0;
    var cam = texel * wb / least;
    if params.recover != 0u {
        peak = max(wb.x, max(wb.y, wb.z)) / least;
        let better = recovered(texel, wb / least);
        cam = better.cam;
        blown = better.blown;
    }
    cam = min(cam * gain, vec4f(peak));
    var light = exposure * vec3f(
        dot(params.from_camera[0], cam),
        dot(params.from_camera[1], cam),
        dot(params.from_camera[2], cam),
    );
    if params.open == 0u {
        light = max(light, vec3f(0.0));
    }
    if params.film.glow.r > 0.0 {
        let back = thrown_back(uv, level, wb / least);
        let from_red = dot(params.from_camera[0].rgb, back[0]);
        let from_green = dot(params.from_camera[1].rgb, back[1]);
        let from_blue = dot(params.from_camera[2].rgb, back[1]);
        // Only what is more than here: even areas were as bright when the film was measured.
        light += params.film.glow.rgb * max(exposure * vec3f(from_red, from_green, from_blue) - light, vec3f(0.0));
    }
    if params.film.blur.w > 0.0 {
        light *= edges(uv, level);
    }
    let luma = dot(light, params.luma);
    var around = luma;
    let has_regions = any(vec4f(params.highlights, params.shadows, mask.highlights, mask.shadows) != vec4f(0.0));
    if has_regions && params.around.w > 0.0 {
        around *= exp2(-detail_here(texel * gain, uv));
    }
    light *= regions(luma, around, exposure * peak, mask, blown);
    let clarity = params.clarity + mask.clarity;
    let fine = params.texture + mask.texture;
    if clarity != 0.0 || fine != 0.0 {
        light *= local_contrast(uv, level, clarity, fine);
    }
    if params.vignette.x != 0.0 {
        light *= vignette(shown);
    }
    if mask.contrast != 0.0 {
        let power = exp2(clamp(mask.contrast, -1.4, 1.4));
        light = params.mid_gray * sign(light) * pow(abs(light) / params.mid_gray, vec3f(power));
    }
    if params.open != 0u {
        light = vec3f(
            dot(light, vec3f(0.529346, 0.330073, 0.140581)),
            dot(light, vec3f(0.098374, 0.873461, 0.028165)),
            dot(light, vec3f(0.016883, 0.117672, 0.865444)),
        );
    }
    if params.film.grain[0][0].w > 0.0 {
        light = film_grain(light, uv, footprint);
    }
    var rgb = show(light);
    if mask.whites != 0.0 || mask.blacks != 0.0 {
        let room = max(1.0 + mask.whites - mask.blacks, 0.1);
        rgb = limit((rgb - mask.blacks) / room, rgb);
    }
    if mask.dehaze != 0.0 {
        rgb = limit(dehaze(rgb, clamp(mask.dehaze, -1.0, 1.0)), rgb);
    }
    if params.bent != 0u {
        rgb = curved(rgb);
    }
    if mask.hue != 0.0 {
        rgb = limit(turn(rgb, mask.hue), rgb);
    }
    if mask.saturation != 0.0 {
        let gray = gray_of(rgb);
        rgb = limit(gray + (rgb - gray) * max(1.0 + mask.saturation, 0.0), rgb);
    }
    if params.grain.x > 0.0 {
        let gray = gray_of(rgb);
        rgb += grain(shown * params.size, footprint, gray);
    }
    if params.has_monitor == 0u {
        rgb = clamp(rgb, vec3f(0.0), vec3f(1.0));
    }
    if params.overlay >= 0 {
        let weight = textureSampleLevel(mask_layers, smooth_sampler, uv, params.overlay, 0.0).r;
        rgb = mix(rgb, vec3f(0.9, 0.1, 0.1), weight * 0.55);
    }
    if params.overlay == -2 {
        // Half a step of 8 bits away from the ends.
        if any(rgb > vec3f(0.998)) {
            rgb = vec3f(1.0, 0.1, 0.1);
        } else if all(rgb < vec3f(0.002)) {
            rgb = vec3f(0.15, 0.3, 1.0);
        }
    }
    if params.has_monitor != 0u {
        rgb = on_monitor(rgb);
    }
    return vec4f(select(rgb, decode(rgb), params.linear_target != 0u), 1.0);
}

// Puts a photo that is drawn already into the window, pixel by pixel. What is outside of the photo is empty.
@fragment
fn fs_again(in: VertexOut) -> @location(0) vec4f {
    let texel = textureLoad(mip_source, vec2i(in.uv * vec2f(textureDimensions(mip_source))), 0);
    if texel.a == 0.0 {
        discard;
    }
    return texel;
}

// Halves a mip level: one bilinear tap in the middle of each 2x2 block.
@group(0) @binding(0) var mip_source: texture_2d<f32>;
@group(0) @binding(1) var mip_sampler: sampler;

@fragment
fn fs_mip(in: VertexOut) -> @location(0) vec4f {
    return textureSampleLevel(mip_source, mip_sampler, in.uv, 0.0);
}
