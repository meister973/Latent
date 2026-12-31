// The steps of SAM 3, in the order sam.rs calls them. neural.rs compiles this after putting `F` in
// front, the number type of weights and values, and repeats each line that has a `#` in it for 0 to 7.
//
// Everything is a list of tokens, with the channels of a token next to each other, four in a vec4.
// Images are tokens in reading order. Kernels are as they come in the file: a row of weights for each
// channel of the result. Sums are kept in 32 bits, because they are too long for 16.

// Vec4s per token of the source and of the result.
override IN: u32 = 1;
override OUT: u32 = 1;
// What follows a linear step: 0 nothing, 1 ReLU, 2 GELU.
override THEN: u32 = 0;
// Vec4s per head of an attention.
override HEAD: u32 = 1;
// Pixels per row and column of the result.
override SIDE: u32 = 1;
// Vec4s of the result whose weights fit into the cache of a graphics card together. All tokens are
// done for these before the next ones: that is up to four times as fast.
override BLOCK: u32 = 1;

struct Task {
    // Both are padded: to a multiple of 8, and of 4.
    queries: u32,
    keys: u32,
    // Keys from here on don't count.
    real_keys: u32,
    // This many queries in a row see the same keys, the next ones the keys after that.
    span: u32,
    first_head: u32,
    heads: u32,
}

@group(0) @binding(0) var<storage, read> kernel: array<vec4<F>>;
@group(0) @binding(1) var<storage, read> bias: array<vec4<F>>;
@group(0) @binding(2) var<storage, read> source: array<vec4<F>>;
@group(0) @binding(3) var<storage, read_write> result: array<vec4<F>>;
@group(0) @binding(4) var<storage, read> other: array<vec4<F>>;
@group(0) @binding(5) var<storage, read_write> scores: array<vec4<F>>;
@group(0) @binding(6) var<uniform> task: Task;
@group(0) @binding(7) var<storage, read> turns: array<vec4f>;
@group(0) @binding(8) var<storage, read> places: array<u32>;
@group(0) @binding(9) var<storage, read_write> sums: array<vec2f>;

fn gelu(x: vec4f) -> vec4f {
    // The error function, Abramowitz and Stegun 7.1.26: off by 1.5e-7 at most.
    let z = abs(x) * 0.70710678;
    let t = 1.0 / (1.0 + 0.3275911 * z);
    let p = ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t;
    let erf = sign(x) * (1.0 - p * exp(-z * z));
    return 0.5 * x * (1.0 + erf);
}

fn then(x: vec4f) -> vec4<F> {
    if THEN == 1 {
        return vec4<F>(max(x, vec4f()));
    }
    if THEN == 2 {
        return vec4<F>(gelu(x));
    }
    return vec4<F>(x);
}

// 8 tokens at a time, so that each weight is read once for 8 uses.
@compute @workgroup_size(64)
fn linear(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / BLOCK * 8;
    let o = id.y * BLOCK + id.x % BLOCK;
    if o >= OUT {
        return;
    }
    let b = vec4f(bias[o]);
    let row = o * 4 * IN;
    var sum# = b;
    for (var i = 0u; i < IN; i++) {
        let k = mat4x4<F>(kernel[row + i], kernel[row + IN + i], kernel[row + 2 * IN + i], kernel[row + 3 * IN + i]);
        sum# += vec4f(source[(first + #) * IN + i] * k);
    }
    result[(first + #) * OUT + o] = then(sum#);
}

// The same, added to what is there.
@compute @workgroup_size(64)
fn linear_add(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / BLOCK * 8;
    let o = id.y * BLOCK + id.x % BLOCK;
    if o >= OUT {
        return;
    }
    let b = vec4f(bias[o]);
    let row = o * 4 * IN;
    var sum# = b;
    for (var i = 0u; i < IN; i++) {
        let k = mat4x4<F>(kernel[row + i], kernel[row + IN + i], kernel[row + 2 * IN + i], kernel[row + 3 * IN + i]);
        sum# += vec4f(source[(first + #) * IN + i] * k);
    }
    result[(first + #) * OUT + o] += vec4<F>(sum#);
}

// `other` is repeated if it is shorter.
@compute @workgroup_size(256)
fn add(@builtin(global_invocation_id) id: vec3u) {
    result[id.x] = source[id.x] + other[id.x % arrayLength(&other)];
}

// Normalizes each token. `other` holds the scales, `bias` the offsets.
@compute @workgroup_size(64)
fn normalize_token(@builtin(global_invocation_id) id: vec3u) {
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
    let scale = inverseSqrt(squares / count + 1e-5);
    for (var i = 0u; i < IN; i++) {
        let v = (vec4f(source[first + i]) - mean) * scale;
        result[first + i] = vec4<F>(v * vec4f(other[i]) + vec4f(bias[i]));
    }
}

// Turns pairs of channels by angles that depend on where the token is.
@compute @workgroup_size(64)
fn turn(@builtin(global_invocation_id) id: vec3u) {
    let token = id.x / IN;
    let i = id.x % IN;
    let count = arrayLength(&turns) / HEAD;
    let t = turns[token % count * HEAD + i % HEAD];
    let v = vec4f(result[id.x]);
    result[id.x] = vec4<F>(v * t.xxzz + v.yxwz * vec4f(-1.0, 1.0, -1.0, 1.0) * t.yyww);
}

// How well each query (`source`) fits each key (`other`). `id.y` is the head.
@compute @workgroup_size(64)
fn compare(@builtin(global_invocation_id) id: vec3u) {
    let keys = task.keys / 4;
    let first = id.x / keys * 8;
    if first >= task.queries {
        return; // Steps are called in groups, so there can be a few too many.
    }
    let k = id.x % keys;
    let head = (task.first_head + id.y) * HEAD;
    let key = (first / task.span * task.keys + k * 4) * IN + head;
    var sum# = vec4f();
    for (var i = 0u; i < HEAD; i++) {
        let m = mat4x4<F>(other[key + i], other[key + IN + i], other[key + 2 * IN + i], other[key + 3 * IN + i]);
        sum# += vec4f(source[(first + #) * IN + head + i] * m);
    }
    let scale = inverseSqrt(f32(HEAD * 4));
    let to = (id.y * task.queries + first) * keys + k;
    scores[to + # * keys] = vec4<F>(sum# * scale);
}

// Probabilities are kept 64 times as large, or the many small ones would be lost in 16 bits.
const MORE: f32 = 64.0;

fn soften(row: u32) {
    let keys = task.keys / 4;
    var highest = vec4f(-1e30);
    for (var k = 0u; k < keys; k++) {
        let real = k * 4 + vec4u(0, 1, 2, 3) < vec4u(task.real_keys);
        highest = max(highest, select(vec4f(-1e30), vec4f(scores[row + k]), real));
    }
    let most = max(max(highest.x, highest.y), max(highest.z, highest.w));
    var total = vec4f();
    for (var k = 0u; k < keys; k++) {
        let real = k * 4 + vec4u(0, 1, 2, 3) < vec4u(task.real_keys);
        total += select(vec4f(), exp(vec4f(scores[row + k]) - most), real);
    }
    let scale = MORE / dot(total, vec4f(1.0));
    for (var k = 0u; k < keys; k++) {
        let real = k * 4 + vec4u(0, 1, 2, 3) < vec4u(task.real_keys);
        scores[row + k] = vec4<F>(select(vec4f(), exp(vec4f(scores[row + k]) - most) * scale, real));
    }
}

@compute @workgroup_size(64)
fn softmax(@builtin(global_invocation_id) id: vec3u) {
    if id.x < task.queries {
        soften((id.y * task.queries + id.x) * (task.keys / 4));
    }
}

// The same for keys that are the pixels of an image: how far each column and row is from the box
// that belongs to the query counts, too. `turns` has the columns for all heads and queries, then the
// rows.
@compute @workgroup_size(64)
fn softmax_boxes(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= task.queries {
        return;
    }
    let keys = task.keys / 4;
    let query = id.y * task.queries + id.x;
    let columns = query * (SIDE / 4);
    let rows = (task.heads * task.queries + query) * (SIDE / 4);
    for (var k = 0u; k < keys; k++) {
        let y = k / (SIDE / 4);
        let more = turns[columns + k % (SIDE / 4)] + turns[rows + y / 4][y % 4];
        scores[query * keys + k] += vec4<F>(more);
    }
    soften(query * keys);
}

// The values (`source`) that belong to the keys, mixed as the scores say.
@compute @workgroup_size(64)
fn gather(@builtin(global_invocation_id) id: vec3u) {
    let keys = task.keys / 4;
    let first = id.x / HEAD * 8;
    if first >= task.queries {
        return;
    }
    let i = (task.first_head + id.y) * HEAD + id.x % HEAD;
    let value = first / task.span * task.keys * IN + i;
    let row = (id.y * task.queries + first) * keys;
    var sum# = vec4f();
    for (var k = 0u; k < keys; k++) {
        let at = value + k * 4 * IN;
        let m = mat4x4<F>(source[at], source[at + IN], source[at + 2 * IN], source[at + 3 * IN]);
        sum# += vec4f(m * scores[row + # * keys + k]);
    }
    result[(first + #) * IN + i] = vec4<F>(sum# / MORE);
}

// Tokens in another order.
@compute @workgroup_size(256)
fn arrange(@builtin(global_invocation_id) id: vec3u) {
    result[id.x] = source[places[id.x / IN] * IN + id.x % IN];
}

fn pixel(x: u32, y: u32, i: u32) -> vec4<F> {
    // Left of 0 is a huge number.
    if x >= SIDE || y >= SIDE {
        return vec4<F>();
    }
    return source[(y * SIDE + x) * IN + i];
}

// 3x3 convolution with black around the image. The kernel is ordered by output, tap, input.
@compute @workgroup_size(64)
fn convolve(@builtin(global_invocation_id) id: vec3u) {
    let first = id.x / OUT * 8;
    let o = id.x % OUT;
    let x = first % SIDE;
    let y = first / SIDE;
    let b = vec4f(bias[o]);
    let next = 9 * IN;
    var sum# = b;
    for (var tap = 0u; tap < 9; tap++) {
        let row = o * 4 * next + tap * IN;
        let from_y = y + tap / 3 - 1;
        let from_x = x + tap % 3 - 1;
        for (var i = 0u; i < IN; i++) {
            let k = mat4x4<F>(kernel[row + i], kernel[row + next + i], kernel[row + 2 * next + i], kernel[row + 3 * next + i]);
            sum# += vec4f(pixel(from_x + #, from_y, i) * k);
        }
    }
    result[(first + #) * OUT + o] = vec4<F>(sum#);
}

// An image added to one of half its size.
@compute @workgroup_size(256)
fn enlarge(@builtin(global_invocation_id) id: vec3u) {
    let x = id.x / IN % SIDE;
    let y = id.x / IN / SIDE;
    let before = y / 2 * (SIDE / 2) + x / 2;
    result[id.x] = source[id.x] + other[before * IN + id.x % IN];
}

// Normalizes 8 groups of channels over the whole image, in three steps: for each row, together, and
// then each pixel. ReLU follows.
@compute @workgroup_size(64)
fn sum_rows(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= SIDE * 8 {
        return;
    }
    let y = id.x / 8;
    let group = id.x % 8 * (IN / 8);
    var total = vec2f();
    for (var x = 0u; x < SIDE; x++) {
        for (var i = 0u; i < IN / 8; i++) {
            let v = vec4f(source[(y * SIDE + x) * IN + group + i]);
            total += vec2f(dot(v, vec4f(1.0)), dot(v, v));
        }
    }
    sums[8 + id.x] = total;
}

@compute @workgroup_size(8)
fn sum_all(@builtin(global_invocation_id) id: vec3u) {
    var total = vec2f();
    for (var y = 0u; y < SIDE; y++) {
        total += sums[8 + y * 8 + id.x];
    }
    total /= f32(SIDE * SIDE * IN / 2);
    sums[id.x] = vec2f(total.x, inverseSqrt(total.y - total.x * total.x + 1e-5));
}

@compute @workgroup_size(256)
fn normalize_groups(@builtin(global_invocation_id) id: vec3u) {
    let i = id.x % IN;
    let group = sums[i / (IN / 8)];
    let v = (vec4f(source[id.x]) - group.x) * group.y;
    result[id.x] = vec4<F>(max(v * vec4f(other[i]) + vec4f(bias[i]), vec4f()));
}
