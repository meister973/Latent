// The steps of a UtNet2 denoiser. unet.rs compiles this after putting `F` in front, the number type
// of weights and pixels. It repeats each line that has a `#` in it for pixels 0 to 7; `#1` and `#2`
// are the numbers of the next pixel and the one after that.
//
// Images are arrays of vec4, four channels each, with all channels of a pixel next to each other.
// Around each image is a border of one black pixel, so that convolutions needn't look out for the
// edge. Kernels are ordered like in nafnet.wgsl.

// Vec4s per pixel, and pixels per row without the border, of the source.
override IN: u32 = 1;
override OUT: u32 = 1;
override WIDTH: u32 = 1;

@group(0) @binding(0) var<storage, read> kernel: array<mat4x4<F>>;
@group(0) @binding(1) var<storage, read> bias: array<vec4<F>>;
@group(0) @binding(2) var<storage, read> source: array<vec4<F>>;
@group(0) @binding(3) var<storage, read_write> result: array<vec4<F>>;
// The image of the same size from the way down.
@group(0) @binding(4) var<storage, read> skipped: array<vec4<F>>;

// Where a pixel is in an image `width` wide.
fn inside(x: u32, y: u32, width: u32) -> u32 {
    return (y + 1) * (width + 2) + x + 1;
}

fn leaky(v: vec4<F>) -> vec4<F> {
    return max(v, v * F(0.2));
}

// Puts a border around the tile.
@compute @workgroup_size(64)
fn frame(@builtin(global_invocation_id) id: vec3u) {
    result[inside(id.x % WIDTH, id.x / WIDTH, WIDTH)] = source[id.x];
}

// 3x3 convolution.
@compute @workgroup_size(64)
fn convolve(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let to = inside(first % WIDTH, first / WIDTH, WIDTH);
    let b = bias[o];
    var sum# = b;
    for (var row = 0u; row < 3; row++) {
        let start = (to + row * (WIDTH + 2) - (WIDTH + 2) - 1) * IN;
        let taps = (o * 3 + row) * 3 * IN;
        for (var i = 0u; i < IN; i++) {
            let left = kernel[taps + i];
            let middle = kernel[taps + IN + i];
            let right = kernel[taps + 2 * IN + i];
            let v# = source[start + # * IN + i];
            let v8 = source[start + 8 * IN + i];
            let v9 = source[start + 9 * IN + i];
            sum# += left * v# + middle * v#1 + right * v#2;
        }
    }
    result[(to + #) * OUT + o] = leaky(sum#);
}

// The same with half of the channels from another image.
@compute @workgroup_size(64)
fn convolve_joined(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let to = inside(first % WIDTH, first / WIDTH, WIDTH);
    let each = IN / 2;
    let b = bias[o];
    var sum# = b;
    for (var row = 0u; row < 3; row++) {
        let start = (to + row * (WIDTH + 2) - (WIDTH + 2) - 1) * each;
        let taps = (o * 3 + row) * 3 * IN;
        for (var i = 0u; i < IN / 2; i++) {
            let left = kernel[taps + i];
            let middle = kernel[taps + IN + i];
            let right = kernel[taps + 2 * IN + i];
            let v# = source[start + # * each + i];
            let v8 = source[start + 8 * each + i];
            let v9 = source[start + 9 * each + i];
            sum# += left * v# + middle * v#1 + right * v#2;
        }
        for (var i = 0u; i < IN / 2; i++) {
            let left = kernel[taps + each + i];
            let middle = kernel[taps + IN + each + i];
            let right = kernel[taps + 2 * IN + each + i];
            let v# = skipped[start + # * each + i];
            let v8 = skipped[start + 8 * each + i];
            let v9 = skipped[start + 9 * each + i];
            sum# += left * v# + middle * v#1 + right * v#2;
        }
    }
    result[(to + #) * OUT + o] = leaky(sum#);
}

// The largest of 2x2 pixels each.
@compute @workgroup_size(64)
fn shrink(@builtin(global_invocation_id) id: vec3u) {
    let pixel = id.x / IN;
    let i = id.x % IN;
    let half_width = WIDTH / 2;
    let x = pixel % half_width;
    let y = pixel / half_width;
    let above = inside(x * 2, y * 2, WIDTH) * IN + i;
    let below = above + (WIDTH + 2) * IN;
    result[inside(x, y, half_width) * IN + i] = max(
        max(source[above], source[above + IN]),
        max(source[below], source[below + IN]),
    );
}

// Transposed 2x2 convolution to an image twice as big. OUT counts each of the 2x2 pixels, which is
// what the kernel is ordered by first.
@compute @workgroup_size(64)
fn grow(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let channels = OUT / 4;
    let corner = o / channels;
    let x = first % WIDTH;
    let y = first / WIDTH;
    let start = inside(x, y, WIDTH);
    let b = bias[o % channels];
    var sum# = b;
    for (var i = 0u; i < IN; i++) {
        let k = kernel[o * IN + i];
        sum# += k * source[(start + #) * IN + i];
    }
    let to = inside(x * 2 + corner % 2, y * 2 + corner / 2, WIDTH * 2) * channels + o % channels;
    result[to + # * 2 * channels] = sum#;
}

// 1x1 convolution to the finished tile, which has no border.
@compute @workgroup_size(64)
fn finish(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let start = inside(first % WIDTH, first / WIDTH, WIDTH);
    let b = bias[o];
    var sum# = b;
    for (var i = 0u; i < IN; i++) {
        let k = kernel[o * IN + i];
        sum# += k * source[(start + #) * IN + i];
    }
    result[(first + #) * OUT + o] = sum#;
}
