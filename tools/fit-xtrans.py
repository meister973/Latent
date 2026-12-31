"""Makes src/xtrans.bin, the weights with which src/xtrans.wgsl fills in the colors of X-Trans photos.

Needs Python with numpy, and photos from cameras with other sensors (about 10; each is made three
times smaller, so that every pixel has all its colors):

    mkdir out/fit
    LATENT_FIT=out/fit LATENT_PHOTOS="FILE|FILE|..." cargo test --release --lib on_photos -- --ignored
    python tools/fit-xtrans.py out/fit

Each photo is seen through the pattern, once as it is and once darker and with noise. Then the
weights are those with the smallest squared error on the scale that the shader uses. They have to
give plain areas back exactly. Pixels that see the same pattern around them, but turned, mirrored or
with red and blue exchanged, share weights.

What is in the repository was made from 10 of the sample photos: Canon 5D III, Google Pixel 6 Pro,
Nikon D750 and Z6, Pentax K-3 III, Phase One P25+, Sony A6400, A7C II, A7 II and A7 III.
"""

import glob
import sys

import numpy as np

ROOT = 0.004**0.5
PATTERN = np.array(["RGB".index(c) for c in "GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG"]).reshape(6, 6)
PLACES = [(0, 0), (2, 0), (2, 2)]
TURNS = [(1, 0, 0, 1), (-1, 0, 0, 1), (1, 0, 0, -1), (-1, 0, 0, -1), (0, 1, 1, 0), (0, -1, 1, 0), (0, 1, -1, 0), (0, -1, -1, 0)]
SETS = 6
SAMPLES = 3000  # for each photo and place in the pattern
NOISY = 0.3  # how much noisy photos count


def bend(v):
    return np.where(v > 0, np.sqrt(np.maximum(v, 0) + ROOT**2) - ROOT, v / (2 * ROOT)).astype(np.float32)


def color_at(x, y):
    return PATTERN[y % 6, x % 6]


def around(reach):
    return [(x, y) for y in range(-reach, reach + 1) for x in range(-reach, reach + 1)]


def matches(x, y):
    """All ways to see a place in the pattern as one of PLACES."""
    for which, (qx, qy) in enumerate(PLACES):
        found = []
        for a, b, c, d in TURNS:
            for swap in (False, True):
                seen = [color_at(x + a * dx + b * dy, y + c * dx + d * dy) for dx, dy in around(4)]
                wanted = [color_at(qx + dx, qy + dy) for dx, dy in around(4)]
                if seen == [2 - v if swap else v for v in wanted]:
                    found.append((which, (a, b, c, d), swap))
        if found:
            return found


MATCHES = {(x, y): matches(x, y) for y in range(6) for x in range(6)}


def fit(photos, reach, sets, outputs, rng):
    """`photos` are values, wanted results, directions and how much they count."""
    taps = around(reach)
    size = len(taps) * sets
    squares = np.zeros((3, size, size))
    products = np.zeros((3, size, outputs))
    for values, wanted, (along, across), counts in photos:
        height, width = values.shape
        padded = np.pad(values, reach, mode="reflect")
        for (px, py), ways in MATCHES.items():
            for which, (a, b, c, d), swap in ways:
                n = SAMPLES // len(ways) // (1 if sets > 1 else 2)
                x = rng.integers(1, (width - 6) // 6, n) * 6 + px
                y = rng.integers(1, (height - 6) // 6, n) * 6 + py
                seen = np.stack([padded[y + reach + c * dx + d * dy, x + reach + a * dx + b * dy] for dx, dy in taps], 1)
                u = along[y, x] * (1 if a else -1)
                v = across[y, x] * (a * d + b * c)
                length = np.sqrt(u * u + v * v) + 1e-9
                factors = [np.ones_like(u), u, v, (u * u - v * v) / length, 2 * u * v / length, length][:sets]
                inputs = (np.stack(factors, 1)[:, :, None] * seen[:, None, :]).reshape(n, -1).astype(np.float32)
                result = wanted[y, x]
                if swap and outputs == 3:
                    result = result[:, ::-1]
                squares[which] += counts * (inputs.T @ inputs)
                products[which] += counts * (inputs.T @ result)
    fitted = []
    for which, (qx, qy) in enumerate(PLACES):
        matrix = squares[which] + np.eye(size) * np.trace(squares[which]) / size * 1e-5
        # In the first set, the weights of the pixels of one color add up to what makes plain areas
        # plain. In the others they add up to nothing.
        colors = np.array([color_at(qx + dx, qy + dy) for dx, dy in taps])
        sums = np.zeros((3 * sets, size))
        for i in range(3 * sets):
            sums[i, i // 3 * len(taps) : (i // 3 + 1) * len(taps)] = colors == i % 3
        totals = np.zeros((3 * sets, outputs))
        totals[:3] = np.eye(3) if outputs == 3 else [[0.25], [0.5], [0.25]]
        system = np.block([[matrix, sums.T], [sums, np.zeros((3 * sets, 3 * sets))]])
        fitted.append(np.linalg.solve(system, np.vstack([products[which], totals]))[:size])
    return fitted


def light(values, fitted):
    """Brightness as in the shader."""
    height, width = values.shape
    padded = np.pad(values, 2, mode="reflect")
    result = np.zeros_like(values)
    for (px, py), ways in MATCHES.items():
        which, (a, b, c, d), _ = ways[0]
        y, x = np.mgrid[py:height:6, px:width:6]
        for (dx, dy), weight in zip(around(2), fitted[which][:, 0]):
            result[y, x] += np.float32(weight) * padded[y + 2 + c * dx + d * dy, x + 2 + a * dx + b * dy]
    return result


def smooth(v):
    factors = np.array([1, 3, 6, 7, 6, 3, 1], np.float32) / 27
    for axis in (0, 1):
        padded = np.pad(v, [(3, 3) if i == axis else (0, 0) for i in (0, 1)], mode="reflect")
        size = v.shape[axis]
        v = sum(f * padded.take(range(i, i + size), axis) for i, f in enumerate(factors))
    return v


def direction(v):
    p = np.pad(v, 1, mode="reflect")
    nw, n, ne = p[:-2, :-2], p[:-2, 1:-1], p[:-2, 2:]
    w, e = p[1:-1, :-2], p[1:-1, 2:]
    sw, s, se = p[2:, :-2], p[2:, 1:-1], p[2:, 2:]
    x = (e - w) / 4 + (ne - nw + se - sw) / 8
    y = (s - n) / 4 + (sw - nw + se - ne) / 8
    xx, yy, xy = smooth(x * x), smooth(y * y), smooth(x * y)
    return (xx - yy) / (xx + yy + 1e-5), 2 * xy / (xx + yy + 1e-5)


def main():
    rng = np.random.default_rng(0)
    photos = []
    for path in sorted(glob.glob(sys.argv[1] + "/*.f32")):
        numbers = np.fromfile(path, np.float32)
        width, height = int(numbers[0]), int(numbers[1])
        photo = numbers[2:].reshape(height, width, 3)
        photo = photo[max(height // 2 - 480, 0) : height // 2 + 480, max(width // 2 - 700, 0) : width // 2 + 700]
        height, width = photo.shape[:2]
        colors = np.tile(PATTERN, (height // 6 + 1, width // 6 + 1))[:height, :width]
        for noise, counts in ((0, 1), (rng.uniform(0.0001, 0.001), NOISY)):
            truth = photo * (rng.uniform(0.4, 1) if noise else 1)
            values = np.take_along_axis(truth, colors[..., None], 2)[..., 0]
            spread = np.sqrt(noise * np.maximum(values, 0) + 4 * noise**2)
            values = bend(values + rng.standard_normal(values.shape) * spread)
            photos.append((values, bend(truth), counts))
    assert photos, "no photos there"
    nowhere = [(np.zeros_like(v), np.zeros_like(v)) for v, _, _ in photos]
    brightness = np.array([0.25, 0.5, 0.25], np.float32)
    first = [(v, (t @ brightness)[..., None], d, n) for (v, t, n), d in zip(photos, nowhere)]
    for_light = fit(first, 2, 1, 1, rng)
    second = [(v, t, direction(light(v, for_light)), n) for v, t, n in photos]
    for_colors = fit(second, 3, SETS, 3, rng)
    # By place, set, pixel around it and color.
    all_weights = np.concatenate([w.ravel() for w in for_light + for_colors])
    all_weights.astype("<f4").tofile("src/xtrans.bin")
    print(f"{len(all_weights)} weights from {len(photos) // 2} photos")


main()
