// The steps of a NAFNet denoiser. neural.rs compiles this after putting `F` in front, the number
// type of weights and pixels, and repeats each line that has a `#` in it for pixels 0 to 7.
//
// Images are arrays of vec4, four channels each, with all channels of a pixel next to each other.
// Kernels are matrices from 4 input to 4 output channels, ordered by output, tap, then input.
//
// Nearly all the time goes into the 1x1 convolutions. Those do 8 pixels per invocation, so that
// each weight is read once for 8 uses.

// Vec4s per pixel, and pixels per row, of the source.
override IN: u32 = 1;
override OUT: u32 = 1;
override WIDTH: u32 = 1;

@group(0) @binding(0) var<storage, read> kernel: array<mat4x4<F>>;
@group(0) @binding(1) var<storage, read> bias: array<vec4<F>>;
@group(0) @binding(2) var<storage, read> source: array<vec4<F>>;
@group(0) @binding(3) var<storage, read_write> result: array<vec4<F>>;
// How much of a step's outcome is added to the image.
@group(0) @binding(4) var<storage, read> strength: array<vec4<F>>;
@group(0) @binding(5) var<storage, read> attention: array<vec4<F>>;

// 1x1 convolution.
@compute @workgroup_size(64)
fn widen(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let b = bias[o];
    var sum# = b;
    for (var i = 0u; i < IN; i++) {
        let k = kernel[o * IN + i];
        sum# += k * source[(first + #) * IN + i];
    }
    result[(first + #) * OUT + o] = sum#;
}

// 1x1 convolution to twice as many channels, then one half times the other.
@compute @workgroup_size(64)
fn widen_gate(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let b = bias[o];
    let b_gate = bias[o + OUT];
    var sum# = b;
    var gate# = b_gate;
    for (var i = 0u; i < IN; i++) {
        let k = kernel[o * IN + i];
        let k_gate = kernel[(o + OUT) * IN + i];
        let v# = source[(first + #) * IN + i];
        sum# += k * v#;
        gate# += k_gate * v#;
    }
    result[(first + #) * OUT + o] = sum# * gate#;
}

// 1x1 convolution, added to the image.
@compute @workgroup_size(64)
fn project(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let b = bias[o];
    let s = strength[o];
    var sum# = b;
    for (var i = 0u; i < IN; i++) {
        let k = kernel[o * IN + i];
        sum# += k * source[(first + #) * IN + i];
    }
    result[(first + #) * OUT + o] += sum# * s;
}

// The same, after scaling each channel of the source by its attention.
@compute @workgroup_size(64)
fn project_attended(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let b = bias[o];
    let s = strength[o];
    var sum# = b;
    for (var i = 0u; i < IN; i++) {
        let k = kernel[o * IN + i];
        let a = attention[i];
        sum# += k * (source[(first + #) * IN + i] * a);
    }
    result[(first + #) * OUT + o] += sum# * s;
}

// 1x1 convolution whose channels become the 2x2 pixels of an image twice as big, added to it.
// The kernel is ordered by 2x2 pixel first.
@compute @workgroup_size(64)
fn up(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    var sum# = vec4<F>();
    for (var i = 0u; i < IN; i++) {
        let k = kernel[o * IN + i];
        sum# += k * source[(first + #) * IN + i];
    }
    let channels = OUT / 4;
    let corner = o / channels;
    // All 8 pixels are in the same row, because rows are multiples of 8.
    let y = first / WIDTH * 2 + corner / 2;
    let x = first % WIDTH * 2 + corner % 2;
    let to = (y * WIDTH * 2 + x) * channels + o % channels;
    result[to + # * 2 * channels] += sum#;
}

// Normalizes each pixel over its channels. `strength` holds the scales, `bias` the offsets.
@compute @workgroup_size(64)
fn normalize_pixel(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x * IN;
    var total = vec4f();
    for (var i = 0u; i < IN; i++) {
        total += vec4f(source[first + i]);
    }
    let count = f32(IN * 4);
    let mean = dot(total, vec4f(1.0)) / count;
    var squares = 0.0;
    for (var i = 0u; i < IN; i++) {
        let v = vec4f(source[first + i]) - mean;
        squares += dot(v, v);
    }
    let scale = 1.0 / sqrt(squares / count + 1e-6);
    for (var i = 0u; i < IN; i++) {
        let v = (vec4f(source[first + i]) - mean) * scale;
        result[first + i] = vec4<F>(v * vec4f(strength[i]) + vec4f(bias[i]));
    }
}

@group(0) @binding(0) var<storage, read> taps: array<vec4<F>>;

const AROUND = array<vec2i, 9>(
    vec2i(-1, -1), vec2i(0, -1), vec2i(1, -1),
    vec2i(-1, 0), vec2i(0, 0), vec2i(1, 0),
    vec2i(-1, 1), vec2i(0, 1), vec2i(1, 1),
);

// 3x3 convolution of each channel on its own, then one half of the channels times the other.
@compute @workgroup_size(64)
fn depthwise_gate(@builtin(global_invocation_id) id: vec3u) {
    let pixel = id.x / OUT;
    let o = id.x % OUT;
    let at = vec2i(vec2u(pixel % WIDTH, pixel / WIDTH));
    var sum = bias[o];
    var gate = bias[o + OUT];
    for (var t = 0u; t < 9; t++) {
        let p = at + AROUND[t];
        if all(p >= vec2i(0)) && all(p < vec2i(i32(WIDTH))) {
            let start = u32(p.y * i32(WIDTH) + p.x) * IN + o;
            sum += taps[o * 9 + t] * source[start];
            gate += taps[(o + OUT) * 9 + t] * source[start + OUT];
        }
    }
    result[id.x] = sum * gate;
}

// 3x3 convolution.
@compute @workgroup_size(64)
fn convolve(@builtin(global_invocation_id) id: vec3u) {
    let pixel = id.x / OUT;
    let o = id.x % OUT;
    let at = vec2i(vec2u(pixel % WIDTH, pixel / WIDTH));
    var sum = bias[o];
    for (var t = 0u; t < 9; t++) {
        let p = at + AROUND[t];
        if all(p >= vec2i(0)) && all(p < vec2i(i32(WIDTH))) {
            let start = u32(p.y * i32(WIDTH) + p.x) * IN;
            for (var i = 0u; i < IN; i++) {
                sum += kernel[(o * 9 + t) * IN + i] * source[start + i];
            }
        }
    }
    result[id.x] = sum;
}

// 2x2 convolution to an image half as big.
@compute @workgroup_size(64)
fn down(@builtin(global_invocation_id) id: vec3u) {
    let pixel = id.x / OUT;
    let o = id.x % OUT;
    let half_width = WIDTH / 2;
    let corner = pixel / half_width * 2 * WIDTH + pixel % half_width * 2;
    var sum = bias[o];
    for (var t = 0u; t < 4; t++) {
        let start = (corner + t / 2 * WIDTH + t % 2) * IN;
        for (var i = 0u; i < IN; i++) {
            sum += kernel[(o * 4 + t) * IN + i] * source[start + i];
        }
    }
    result[id.x] = sum;
}

@group(0) @binding(6) var<storage, read_write> row_sums: array<vec4f>;

@compute @workgroup_size(64)
fn sum_rows(@builtin(global_invocation_id) id: vec3u) {
    let start = id.x / IN * WIDTH;
    let i = id.x % IN;
    var sum = vec4f();
    for (var x = 0u; x < WIDTH; x++) {
        sum += vec4f(source[(start + x) * IN + i]);
    }
    row_sums[id.x] = sum;
}

@group(0) @binding(6) var<storage, read> sums: array<vec4f>;

// How much each channel matters, from the average of all channels.
@compute @workgroup_size(4)
fn attend(@builtin(global_invocation_id) id: vec3u) {
    var sum = bias[id.x];
    for (var i = 0u; i < IN; i++) {
        var total = vec4f();
        for (var y = 0u; y < WIDTH; y++) {
            total += sums[y * IN + i];
        }
        sum += kernel[id.x * IN + i] * vec4<F>(total / f32(WIDTH * WIDTH));
    }
    result[id.x] = sum;
}
