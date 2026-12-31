// Puts the tiles that come out of the network together to a photo. `F` is defined by neural.rs.

// Tiles are this many 2x2 sensor blocks wide. See neural.rs for the order of the numbers.
const TILE = 512u;
// Parts of a tile that are averaged to compare its brightness with the sensor data.
const PART = 32u;

@group(0) @binding(0) var<storage, read> tile: array<vec4<F>>;
@group(0) @binding(1) var<storage, read_write> averages: array<vec4f>;

@compute @workgroup_size(16, 16)
fn average(@builtin(global_invocation_id) id: vec3u) {
    var sum = vec3f(0.0);
    for (var y = 0u; y < PART; y++) {
        for (var x = 0u; x < PART; x++) {
            let at = ((id.y * PART + y) * TILE + id.x * PART + x) * 3u;
            let colors = mat3x4f(vec4f(tile[at]), vec4f(tile[at + 1u]), vec4f(tile[at + 2u]));
            sum += vec4f(0.25) * colors;
        }
    }
    averages[id.y * (TILE / PART) + id.x] = vec4f(sum / f32(PART * PART), 0.0);
}

// The same for a network that makes red, green and blue of one pixel at a time.
@compute @workgroup_size(16, 16)
fn average_pixels(@builtin(global_invocation_id) id: vec3u) {
    var sum = vec4f(0.0);
    for (var y = 0u; y < PART; y++) {
        for (var x = 0u; x < PART; x++) {
            sum += vec4f(tile[(id.y * PART + y) * TILE + id.x * PART + x]);
        }
    }
    averages[id.y * (TILE / PART) + id.x] = sum / f32(PART * PART);
}

struct Place {
    // Where the tile starts, in pixels of the photo.
    origin: vec2f,
    // Where the tile takes over from the one before it, and hands over to the next, in blocks
    // from its start: first and last block of each fade.
    fade_x: vec4f,
    fade_y: vec4f,
    // What to multiply the colors in the middle of each part with.
    gains: array<vec4f, 256>,
    // From the network's colors to those of the camera. Only for `fs_pixels`.
    to_camera: mat3x3f,
}

@group(0) @binding(2) var<uniform> place: Place;
// What the network was given: red, green, green, blue, or for `fs_pixels` red, green, blue.
@group(0) @binding(3) var<storage, read> sensor: array<vec4<F>>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32((i << 1u) & 2u) * 2.0 - 1.0, 1.0 - f32(i & 2u) * 2.0, 0.0, 1.0);
}

fn fade(at: f32, ends: vec4f) -> f32 {
    return saturate((at - ends.x) / (ends.y - ends.x))
        * saturate((ends.w - at) / (ends.w - ends.z));
}

// Interpolated between the parts around a block.
fn gain(block: vec2f) -> vec3f {
    let last = i32(TILE / PART) - 1;
    let at = clamp(block / f32(PART) - 0.5, vec2f(0.0), vec2f(f32(last)));
    let a = vec2i(at);
    let b = min(a + 1, vec2i(last));
    let t = at - vec2f(a);
    let top = mix(place.gains[a.y * 16 + a.x], place.gains[a.y * 16 + b.x], t.x);
    let bottom = mix(place.gains[b.y * 16 + a.x], place.gains[b.y * 16 + b.x], t.x);
    return mix(top, bottom, t.y).rgb;
}

// Where the sensor is blown out, the real color is at least 1, whatever the network makes of it.
// Averaged, because in bright areas noise alone reaches 1 here and there.
fn clipped(block: vec2u) -> vec3f {
    var sum = vec4f(0.0);
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let at = clamp(vec2i(block) + vec2i(x, y), vec2i(0), vec2i(i32(TILE) - 1));
            sum += vec4f(sensor[at.y * i32(TILE) + at.x]) / 9.0;
        }
    }
    return smoothstep(vec3f(0.97), vec3f(1.0), vec3f(sum.x, min(sum.y, sum.z), sum.w));
}

// Tiles are added up, each multiplied with its weight. The weights of a pixel add up to 1.
@fragment
fn fs(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let at = position.xy - place.origin;
    let pixel = vec2u(at);
    let block = pixel / 2u;
    let corner = pixel.y % 2u * 2u + pixel.x % 2u;
    let start = (block.y * TILE + block.x) * 3u;
    let made = vec3f(
        f32(tile[start][corner]),
        f32(tile[start + 1u][corner]),
        f32(tile[start + 2u][corner]),
    );
    let matched = made * gain(at / 2.0);
    let color = mix(matched, max(matched, vec3f(1.0)), clipped(block));
    let weight = fade(at.x / 2.0, place.fade_x) * fade(at.y / 2.0, place.fade_y);
    return vec4f(color, 0.0) * weight;
}

// The same for tiles with one pixel per block, in other colors than the camera's.
@fragment
fn fs_pixels(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let at = position.xy - place.origin;
    let pixel = vec2i(at);
    let made = place.to_camera * vec4f(tile[pixel.y * i32(TILE) + pixel.x]).rgb;
    let matched = made * gain(at);
    var around = vec3f(0.0);
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let p = clamp(pixel + vec2i(x, y), vec2i(0), vec2i(i32(TILE) - 1));
            around += vec4f(sensor[p.y * i32(TILE) + p.x]).rgb / 9.0;
        }
    }
    let blown = smoothstep(vec3f(0.97), vec3f(1.0), place.to_camera * around);
    let color = mix(matched, max(matched, vec3f(1.0)), blown);
    return vec4f(color, 0.0) * fade(at.x, place.fade_x) * fade(at.y, place.fade_y);
}
