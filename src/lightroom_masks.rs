//! Translates Lightroom's masks to [`Masks`], and what was healed to [`Spots`].
//!
//! Its places are in units of the photo as the file stores it. What its AI selected is in files of
//! their own: a few bytes, then a TIFF with the pixels.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    edits::{Curves, Points},
    heal::{NEWEST, Repair, Spot, Spots},
    lightroom::Shape as Photo,
    look::{Edits, Look, luma},
    mask::{
        Adjust, Brightness, ColorRange, How, MAX_HUE, Mask, Masks, Part, Picture, Pixels, Radial, Shape,
        Stroke,
    },
    profile::{self, Tags},
    raw::{ColorParams, Flips},
    settings,
    xml::Node,
};

/// What its largest value for the exposure of a mask does here, in stops. This and the factors below
/// gave the smallest difference to how Lightroom shows 54 photos.
const EXPOSURE_STOPS: f32 = 5.0;
const FEATHER: f32 = 1.35;
/// How much of a photo a color sample covers, to each side.
const SAMPLE: f32 = 0.004;

/// The masks in `top`, and whether Latent can show all of them. `pictures` is the folder with what
/// the AI selected.
pub fn masks(top: &Node, photo: Photo, pictures: Option<&Path>) -> (Masks, bool) {
    let mut masks = Vec::new();
    let mut complete = true;
    for node in list(top, "crs:MaskGroupBasedCorrections") {
        let parts = parts(node, "crs:CorrectionMasks", photo, pictures);
        match parts {
            // Without one of its parts a mask could be anywhere.
            Err(_) => complete = false,
            Ok(parts) if parts.is_empty() => {}
            Ok(parts) => {
                let (adjust, all) = adjust(node);
                complete &= all;
                masks.push(Mask {
                    on: !is(node, "crs:CorrectionActive", false),
                    amount: number(node, "crs:CorrectionAmount").unwrap_or(1.0) * 100.0,
                    parts,
                    adjust,
                    ..Default::default()
                });
            }
        }
    }
    (Masks::new(masks), complete)
}

/// What was removed, healed or cloned, and whether Latent can show all of it. What Lightroom put
/// there is in files only it can read, so it is worked out again.
pub fn spots(top: &Node, photo: Photo) -> (Spots, bool) {
    let flips = Flips::from_exif(photo.orientation);
    let mut spots = Vec::new();
    let mut complete = true;
    for node in list(top, "crs:RetouchAreas") {
        let repair = match node.attribute("crs:SpotType") {
            Some("heal_patchmatch") => Repair::Remove,
            Some("heal") => Repair::Heal,
            Some("clone") => Repair::Clone,
            _ => {
                complete = false;
                continue;
            }
        };
        for mask in list(node, "crs:Masks").filter(|mask| !is(mask, "crs:MaskActive", false)) {
            let get = |name: &str| number(mask, &format!("crs:{name}"));
            // Round spots, or painted ones. Pressing harder makes a pen wider, but hardly.
            let (dabs, radius) = match (get("X"), get("Y"), get("SizeX")) {
                (Some(x), Some(y), Some(radius)) => (vec![[x, y]], radius),
                _ => {
                    let all = strokes(mask, Flips::default());
                    let radius = all.iter().map(|stroke| stroke.radius).fold(0.0, f32::max);
                    (all.iter().flat_map(|stroke| stroke.dabs.iter().copied()).collect(), radius)
                }
            };
            let Some(first) = dabs.first().copied() else {
                complete = false;
                continue;
            };
            // The place that the first dab is copied from.
            let from = number(node, "crs:SourceX").zip(number(node, "crs:OffsetY"));
            let upright = |at| flips.stored_to_upright(at);
            let source = from.map(|(x, y)| {
                let (from, to) = (upright([x, y]), upright(first));
                [from[0] - to[0], from[1] - to[1]]
            });
            let percent = |name: &str| number(node, name).map(|v| v * 100.0);
            spots.push(Spot {
                repair,
                dabs: Arc::new(dabs.into_iter().map(upright).collect()),
                radius,
                feather: percent("crs:Feather").unwrap_or(50.0),
                opacity: percent("crs:Opacity").unwrap_or(100.0),
                source,
                variant: 0,
                method: NEWEST,
            });
        }
    }
    (Spots::new(spots), complete)
}

/// The members of a list. They are either the entries themselves or inside of them.
fn list<'a, 'b>(node: &'b Node<'a>, name: &str) -> impl Iterator<Item = &'b Node<'a>> {
    let entries = node.child(name).and_then(|node| node.child("rdf:Seq"));
    let entries = entries.into_iter().flat_map(|list| &list.children);
    entries.map(|entry| entry.child("rdf:Description").unwrap_or(entry))
}

fn number(node: &Node, name: &str) -> Option<f32> {
    node.attribute(name)?.parse().ok().filter(|v: &f32| v.is_finite())
}

fn is(node: &Node, name: &str, wanted: bool) -> bool {
    let wanted = if wanted { "true" } else { "false" };
    node.attribute(name).is_some_and(|v| v.eq_ignore_ascii_case(wanted))
}

fn curve(node: &Node, name: &str) -> Points {
    let list = node.child(name).and_then(|node| node.child("rdf:Seq"));
    let points = list.into_iter().flat_map(|list| &list.children).filter_map(settings::curve_point);
    Points::new(points)
}

/// The settings, and whether that is all of them.
fn adjust(node: &Node) -> (Adjust, bool) {
    let get = |name: &str| number(node, &format!("crs:Local{name}")).unwrap_or(0.0);
    let percent = |name: &str, factor: f32| (get(name) * factor * 100.0).round();
    let adjust = Adjust {
        exposure: (get("Exposure2012") * EXPOSURE_STOPS * 100.0).round() / 100.0,
        contrast: percent("Contrast2012", 1.0),
        highlights: percent("Highlights2012", 1.0),
        shadows: percent("Shadows2012", 0.85),
        whites: percent("Whites2012", 1.0),
        blacks: percent("Blacks2012", 1.0),
        temperature: percent("Temperature", 0.55),
        tint: percent("Tint", 1.0),
        saturation: percent("Saturation", 1.0),
        clarity: percent("Clarity2012", 1.0),
        texture: percent("Texture", 1.0),
        dehaze: percent("Dehaze", 1.0),
        sharpness: percent("Sharpness", 1.0 / 1.5),
        noise: percent("LuminanceNoise", 1.0),
        color_noise: 0.0,
        hue: (get("Hue") * MAX_HUE).round(),
        curves: Curves {
            all: curve(node, "crs:MainCurve"),
            red: curve(node, "crs:RedCurve"),
            green: curve(node, "crs:GreenCurve"),
            blue: curve(node, "crs:BlueCurve"),
        },
    };
    let others = ["ToningSaturation", "Moire", "Defringe", "Grain"];
    (adjust, others.iter().all(|name| get(name) == 0.0))
}

fn parts(node: &Node, name: &str, photo: Photo, pictures: Option<&Path>) -> Result<Vec<Part>> {
    let active = list(node, name).filter(|node| !is(node, "crs:MaskActive", false));
    let part = |node: &Node| {
        let value = number(node, "crs:MaskValue").unwrap_or(1.0);
        Ok(Part {
            how: match node.attribute("crs:MaskBlendMode") {
                Some("1") if value > 0.0 => How::Intersect,
                Some("1") => How::Subtract,
                _ => How::Add,
            },
            inverted: is(node, "crs:MaskInverted", true),
            shape: shape(node, photo, pictures)?,
        })
    };
    active.map(part).collect()
}

fn shape(node: &Node, photo: Photo, pictures: Option<&Path>) -> Result<Shape> {
    let get = |name: &str| number(node, &format!("crs:{name}")).context("incomplete");
    let flips = Flips::from_exif(photo.orientation);
    let [w, h] = photo.size;
    Ok(match node.attribute("crs:What").unwrap_or_default() {
        "Mask/Gradient" => Shape::Linear {
            full: flips.stored_to_upright([get("FullX")?, get("FullY")?]),
            none: flips.stored_to_upright([get("ZeroX")?, get("ZeroY")?]),
        },
        "Mask/CircularGradient" => {
            let (left, right) = (get("Left")?, get("Right")?);
            let (top, bottom) = (get("Top")?, get("Bottom")?);
            let (width, height) = flips.display_size(1, 0);
            let [across, down] = if width > height { [w, h] } else { [h, w] };
            // Where the ellipse's own right is, once the photo is upright.
            let (sin, cos) = get("Angle").unwrap_or(0.0).to_radians().sin_cos();
            let x = if flips.horizontal { -cos } else { cos };
            let y = if flips.vertical { -sin } else { sin };
            let angle = if flips.transpose { x.atan2(y) } else { y.atan2(x) };
            Shape::Radial(Radial {
                center: flips.stored_to_upright([(left + right) / 2.0, (top + bottom) / 2.0]),
                radii: [(right - left) / 2.0 * w / across, (bottom - top) / 2.0 * h / down],
                angle: angle.to_degrees(),
                feather: (get("Feather").unwrap_or(50.0) * FEATHER).min(100.0),
            })
        }
        "Mask/Paint" => Shape::Brush(strokes(node, flips)),
        "Mask/Aggregate" => {
            let mut all = Vec::new();
            for node in list(node, "crs:Masks").filter(|node| !is(node, "crs:MaskActive", false)) {
                let is_plain = is(node, "crs:MaskInverted", false);
                ensure!(is_plain && node.attribute("crs:What") == Some("Mask/Paint"), "not paint");
                all.extend(strokes(node, flips));
            }
            Shape::Brush(all)
        }
        "Mask/Image" => {
            let digest = node.attribute("crs:MaskDigest").unwrap_or_default();
            let is_name = digest.len() > 3 && digest.bytes().all(|b| b.is_ascii_hexdigit());
            let folder = pictures.filter(|_| is_name).context("not on this computer")?;
            let path = folder.join(&digest[..3]).join(&digest[3..]);
            let (size, pixels) = picture(&profile::read(&path)?)?;
            let numbers = |name: &str| -> Vec<f32> {
                let text = node.attribute(name).unwrap_or_default();
                // Some are fractions, always of 1.
                let one = |part: &str| part.trim().trim_end_matches("/1").parse().ok();
                text.split(',').filter_map(one).collect()
            };
            let whole = match (&*numbers("crs:FullMaskSize"), &*numbers("crs:WholeImageArea")) {
                ([w, h], _) => [*w, *h],
                (_, [top, left, bottom, right]) => [right - left, bottom - top],
                _ => bail!("a mask of unknown size"),
            };
            let origin = numbers("crs:Origin");
            let [x, y] = origin.try_into().ok().context("a mask of unknown place")?;
            let end = [x + size[0] as f32, y + size[1] as f32];
            ensure!(whole.iter().all(|v| *v > 0.0), "a mask of unknown size");
            let [a, b] = [[x, y], end]
                .map(|p| flips.stored_to_upright([p[0] / whole[0], p[1] / whole[1]]));
            let (size, pixels) = upright(size, pixels, flips);
            let name = match node.attribute("crs:MaskSubType") {
                Some("1") => "Subject",
                Some("2") => "Sky",
                Some("3") => "Person",
                _ => "Object",
            };
            Shape::Picture(Picture {
                name: name.to_owned(),
                place: [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])],
                pixels: Arc::new(Pixels::new(size, &pixels)?),
            })
        }
        "Mask/RangeMask" => range(node, photo, flips)?,
        other => bail!("unknown mask {other}"),
    })
}

/// A range of brightnesses or colors. Its own `Invert` only repeats that of the mask.
fn range(node: &Node, photo: Photo, flips: Flips) -> Result<Shape> {
    let range = node.child("crs:CorrectionRangeMask").context("incomplete")?;
    let range = range.child("rdf:Description").unwrap_or(range);
    let numbers = |text: &str| -> Vec<f32> {
        let numbers = text.split_whitespace().filter_map(|v| v.parse().ok());
        numbers.filter(|v: &f32| v.is_finite()).collect()
    };
    Ok(match range.attribute("crs:Type") {
        Some("1") => {
            let points = range.child("crs:PointModels").and_then(|node| node.child("rdf:Seq"));
            let points = points.context("a color range without points")?;
            // The first three numbers are the color, but in units that depend on what else is in the
            // photo (`RangeMaskMapInfo`). The next two are where it was picked.
            let sample = |point: &Node| {
                let [_, _, _, x, y, ..] = numbers(&point.text())[..] else { return None };
                let [x, y] = flips.stored_to_upright([x, y]);
                Some([x - SAMPLE, y - SAMPLE, x + SAMPLE, y + SAMPLE])
            };
            let samples: Option<Vec<_>> = points.children.iter().map(sample).collect();
            let samples = samples.filter(|all| !all.is_empty()).context("a damaged color range")?;
            let amount = number(range, "crs:ColorAmount").unwrap_or(0.5);
            Shape::Color(ColorRange { samples, range: (amount * 100.0).round() })
        }
        Some("2") => {
            // It fades in from the first to the second, and out from the third to the last.
            let numbers = numbers(range.attribute("crs:LumRange").unwrap_or_default());
            let [none, from, to, end] = numbers[..] else { bail!("a damaged brightness range") };
            let in_order = [0.0, none, from, to, end, 1.0].is_sorted();
            ensure!(in_order, "a damaged brightness range");
            let [none, from, to, end] = [none, from, to, end].map(|v| brightness(v, photo.is_raw));
            Shape::Brightness(Brightness { from, to, soft_below: from - none, soft_above: end - to })
        }
        _ => bail!("unknown range"),
    })
}

/// From Lightroom's brightness, from 0 to 1, to that of [`Brightness`]. For raws, Lightroom looks at
/// the light before any tone curve. Its data for one photo showed that: the share of pixels that are
/// darker than each brightness (`LumEq`) fits this to 0.02. No photo with such a mask was there to
/// check that its numbers are on the same scale.
fn brightness(v: f32, is_raw: bool) -> f32 {
    /// Also from that photo.
    const STOPS: f32 = 0.25;
    if !is_raw {
        return v * 100.0;
    }
    let light = if v > 0.08 { ((v + 0.16) / 1.16).powi(3) } else { v / 9.033 };
    let sensor = ColorParams { scene_linear: true, ..ColorParams::PICTURE };
    let light = (light * STOPS.exp2()).min(1.0);
    let shown = Look::new(&sensor, &Edits::default()).to_srgb([light, light, light, 0.0]);
    let light = luma(shown.map(crate::look::decode));
    let v = if light > 0.008856 { 1.16 * light.cbrt() - 0.16 } else { 9.033 * light };
    (v * 1000.0).round() / 10.0
}

/// What was painted without changing the brush. Lightroom lists places and changes in one.
fn strokes(node: &Node, flips: Flips) -> Vec<Stroke> {
    let get = |name: &str| number(node, &format!("crs:{name}"));
    let mut brush = Stroke {
        radius: get("Radius").unwrap_or(0.0),
        feather: 100.0 - get("CenterWeight").unwrap_or(0.0) * 100.0,
        flow: get("Flow").unwrap_or(1.0) * 100.0,
        erase: get("MaskValue") == Some(0.0),
        dabs: Arc::default(),
    };
    let (mut all, mut dabs) = (Vec::new(), Vec::new());
    let entries = node.child("crs:Dabs").and_then(|node| node.child("rdf:Seq"));
    for entry in entries.into_iter().flat_map(|list| &list.children) {
        let text = entry.text();
        let mut words = text.split_whitespace();
        let kind = words.next().unwrap_or_default();
        let numbers: Vec<f32> = words.filter_map(|word| word.parse().ok()).collect();
        let mut next = brush.clone();
        match (kind, &*numbers) {
            ("d", [x, y, ..]) => dabs.push(flips.stored_to_upright([*x, *y])),
            ("r", [radius, ..]) => next.radius = *radius,
            ("f", [flow, ..]) => next.flow = flow * 100.0,
            _ => {}
        }
        if next != brush {
            if !dabs.is_empty() {
                let dabs = Arc::new(std::mem::take(&mut dabs));
                all.push(Stroke { dabs, ..brush });
            }
            brush = next;
        }
    }
    if !dabs.is_empty() {
        all.push(Stroke { dabs: Arc::new(dabs), ..brush });
    }
    all.retain(|stroke| stroke.radius > 0.0);
    all
}

/// Turns the pixels upright.
fn upright(size: [u32; 2], pixels: Vec<u8>, flips: Flips) -> ([u32; 2], Vec<u8>) {
    if flips == Flips::default() {
        return (size, pixels);
    }
    let (width, height) = flips.display_size(size[0], size[1]);
    let turned = (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| {
        let (x, y) = if flips.transpose { (y, x) } else { (x, y) };
        let x = if flips.horizontal { size[0] - 1 - x } else { x };
        let y = if flips.vertical { size[1] - 1 - y } else { y };
        pixels[(y * size[0] + x) as usize]
    });
    ([width, height], turned.collect())
}

/// The size and pixels of a file with a selection.
fn picture(bytes: &[u8]) -> Result<([u32; 2], Vec<u8>)> {
    const HEAD: usize = 16;
    const DEFLATE: usize = 8;
    const JPEG_XL: usize = 52546;
    let bytes = bytes.get(HEAD..).context("The mask is empty")?;
    let tags = Tags::parse(bytes)?;
    let all = |tag| tags.integers(tag).unwrap_or_default();
    let one = |tag, usual| all(tag).first().copied().unwrap_or(usual);
    let (width, height) = (one(256, 0), one(257, 0));
    let (bits, samples) = (one(258, 1), one(277, 1));
    ensure!((bits, samples) == (8, 1), "a mask with {bits} bits of {samples} colors");
    ensure!(width.max(height) <= 1 << 14 && width * height > 0, "a mask of {width}x{height}");
    // In pieces, which are either tiles or as wide as the picture.
    let is_tiled = !all(322).is_empty();
    let piece = if is_tiled { (one(322, 0), one(323, 0)) } else { (width, one(278, height)) };
    let (starts, sizes) = if is_tiled { (all(324), all(325)) } else { (all(273), all(279)) };
    ensure!(piece.0.min(piece.1) > 0 && piece.0.max(piece.1) <= 1 << 14, "a damaged mask");
    let mut pixels = vec![0; width * height];
    let across = width.div_ceil(piece.0);
    for (i, (start, size)) in starts.into_iter().zip(sizes).enumerate() {
        let packed = start.checked_add(size).and_then(|end| bytes.get(start..end));
        let packed = packed.context("a damaged mask")?;
        let (left, top) = (i % across * piece.0, i / across * piece.1);
        if top >= height {
            break;
        }
        let rows = if is_tiled { piece.1 } else { piece.1.min(height - top) };
        let mut part = match one(259, 1) {
            JPEG_XL => jpeg_xl(packed, [piece.0, rows])?,
            DEFLATE => {
                let limit = piece.0 * rows;
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(packed, limit)
                    .map_err(|e| anyhow::anyhow!("a damaged mask: {e:?}"))?
            }
            other => bail!("a mask with compression {other}"),
        };
        for (y, row) in part.chunks_exact_mut(piece.0).enumerate().take(height - top) {
            if one(317, 1) == 2 {
                // Each pixel is the difference to the one before.
                let mut value = 0u8;
                for v in &mut *row {
                    value = value.wrapping_add(*v);
                    *v = value;
                }
            }
            let count = piece.0.min(width - left);
            let at = (top + y) * width + left;
            pixels[at..at + count].copy_from_slice(&row[..count]);
        }
    }
    Ok(([width as u32, height as u32], pixels))
}

fn jpeg_xl(bytes: &[u8], [width, height]: [usize; 2]) -> Result<Vec<u8>> {
    let damaged = |e| anyhow::anyhow!("a damaged mask: {e}");
    let image = jxl_oxide::JxlImage::builder().read(bytes).map_err(damaged)?;
    let fits = (image.width() as usize, image.height() as usize) == (width, height);
    ensure!(fits, "a mask of the wrong size");
    let frame = image.render_frame(0).map_err(damaged)?;
    let mut stream = frame.stream_no_alpha();
    let channels = stream.channels() as usize;
    ensure!(channels > 0, "an empty mask");
    let mut pixels = vec![0u8; width * height * channels];
    stream.write_to_buffer(&mut pixels);
    Ok(pixels.into_iter().step_by(channels).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mask::draw;

    const SIZE: [u32; 2] = [90, 60];

    fn convert(shapes: &str, orientation: u16, pictures: Option<&Path>) -> (Masks, bool) {
        let text = format!(
            "<rdf:Description><crs:MaskGroupBasedCorrections><rdf:Seq><rdf:li><rdf:Description \
             crs:CorrectionAmount='0.5' crs:LocalExposure2012='0.2' crs:LocalContrast2012='-0.3'>\
             <crs:CorrectionMasks><rdf:Seq>{shapes}</rdf:Seq></crs:CorrectionMasks>\
             </rdf:Description></rdf:li></rdf:Seq></crs:MaskGroupBasedCorrections></rdf:Description>"
        );
        let text = text.replace('\'', "\"");
        let root = Node::parse(&text);
        let photo = Photo { orientation, size: SIZE.map(|v| v as f32), is_raw: true };
        masks(root.child("rdf:Description").unwrap(), photo, pictures)
    }

    const LINEAR: &str = "<rdf:li crs:What='Mask/Gradient' crs:MaskBlendMode='0' crs:MaskValue='1' \
        crs:ZeroX='0.8' crs:ZeroY='0.3' crs:FullX='0.2' crs:FullY='0.1'/>";
    const RADIAL: &str = "<rdf:li><rdf:Description crs:What='Mask/CircularGradient' \
        crs:MaskBlendMode='1' crs:MaskValue='0' crs:MaskInverted='false' crs:Top='0.2' \
        crs:Left='0.1' crs:Bottom='0.7' crs:Right='0.6' crs:Angle='25' crs:Feather='40'/></rdf:li>";
    const PAINT: &str = "<rdf:li crs:What='Mask/Aggregate' crs:MaskInverted='false'><crs:Masks>\
        <rdf:Seq><rdf:li crs:What='Mask/Paint' crs:MaskInverted='false' crs:MaskValue='1' \
        crs:Radius='0.1' crs:Flow='1' crs:CenterWeight='0.5'><crs:Dabs><rdf:Seq>\
        <rdf:li>d 0.7 0.8</rdf:li><rdf:li>r 0.05</rdf:li><rdf:li>d 0.9 0.2</rdf:li></rdf:Seq>\
        </crs:Dabs></rdf:li></rdf:Seq></crs:Masks></rdf:li>";

    #[test]
    fn healing_is_translated() {
        let text = "<rdf:Description><crs:RetouchAreas><rdf:Seq>\
            <rdf:li><rdf:Description crs:SpotType='heal_patchmatch' crs:Opacity='0.8'><crs:Masks><rdf:Seq>\
              <rdf:li crs:What='Mask/Ellipse' crs:X='0.2' crs:Y='0.3' crs:SizeX='0.01' crs:SizeY='0.01'/>\
            </rdf:Seq></crs:Masks></rdf:Description></rdf:li>\
            <rdf:li><rdf:Description crs:SpotType='heal' crs:SourceX='0.5' crs:OffsetY='0.6' crs:Feather='0.75'>\
              <crs:Masks><rdf:Seq><rdf:li><rdf:Description crs:What='Mask/Paint' crs:Radius='0.02'>\
                <crs:Dabs><rdf:Seq><rdf:li>d 0.4 0.4</rdf:li><rdf:li>r 0.021</rdf:li><rdf:li>d 0.41 0.4</rdf:li>\
              </rdf:Seq></crs:Dabs></rdf:Description></rdf:li></rdf:Seq></crs:Masks></rdf:Description></rdf:li>\
            </rdf:Seq></crs:RetouchAreas></rdf:Description>";
        let root = Node::parse(text);
        let top = root.child("rdf:Description").unwrap_or(&root);
        let shape = |orientation| Photo { orientation, size: [6000.0, 4000.0], is_raw: true };
        let (spots, complete) = spots(top, shape(1));
        assert!(complete);
        assert_eq!((spots.len(), spots[0].repair, spots[1].repair), (2, Repair::Remove, Repair::Heal));
        assert_eq!((spots[0].dabs[0], spots[0].radius, spots[0].opacity), ([0.2, 0.3], 0.01, 80.0));
        assert_eq!((spots[1].dabs.len(), spots[1].radius, spots[1].feather), (2, 0.021, 75.0));
        let by = spots[1].source.unwrap();
        assert!((by[0] - 0.1).abs() < 1e-5 && (by[1] - 0.2).abs() < 1e-5);
        // On its side.
        let (turned, _) = super::spots(top, shape(6));
        let at = turned[0].dabs[0];
        assert!((at[0] - 0.7).abs() < 1e-5 && (at[1] - 0.2).abs() < 1e-5, "{at:?}");
        let by = turned[1].source.unwrap();
        assert!((by[0] + 0.2).abs() < 1e-5 && (by[1] - 0.1).abs() < 1e-5, "{by:?}");
    }

    #[test]
    fn curves_hue_and_noise_of_a_mask_are_translated() {
        // As Lightroom 9 writes it.
        let text = r#"<rdf:li crs:LocalHue="-0.5" crs:LocalLuminanceNoise="0.4"><crs:MainCurve><rdf:Seq>
            <rdf:li>0,0</rdf:li><rdf:li>51,102</rdf:li><rdf:li>255,255</rdf:li></rdf:Seq></crs:MainCurve>
            <crs:BlueCurve><rdf:Seq><rdf:li>0,0</rdf:li><rdf:li>255,255</rdf:li></rdf:Seq></crs:BlueCurve></rdf:li>"#;
        let root = Node::parse(text);
        let (adjust, complete) = adjust(root.child("rdf:li").unwrap());
        assert!(complete);
        assert_eq!((adjust.hue, adjust.noise), (-90.0, 40.0));
        assert_eq!(adjust.curves.all.get(), [[0.0, 0.0], [0.2, 0.4], [1.0, 1.0]]);
        assert!(adjust.curves.blue.get().is_empty());
    }

    #[test]
    fn settings_and_shapes_are_translated() {
        let (masks, complete) = convert(&[LINEAR, RADIAL, PAINT].concat(), 1, None);
        assert!(complete && masks.len() == 1);
        let Mask { on, amount, parts, adjust, .. } = &masks[0];
        assert_eq!((*on, *amount, adjust.exposure, adjust.contrast), (true, 50.0, 1.0, -30.0));
        assert_eq!([0, 1, 2].map(|i| parts[i].how), [How::Add, How::Subtract, How::Add]);
        let Shape::Brush(strokes) = &parts[2].shape else { panic!() };
        assert_eq!(strokes.iter().map(|s| (s.radius, s.feather)).collect::<Vec<_>>(), [(0.1, 50.0), (0.05, 50.0)]);
        // A mask of an unknown kind is left out as a whole, or its settings would be everywhere.
        let unknown = "<rdf:li crs:What='Mask/RangeMask'/>";
        let (masks, complete) = convert(&[LINEAR, unknown].concat(), 1, None);
        assert!(masks.is_empty() && !complete);
    }

    fn range(attributes: &str, points: &str) -> String {
        format!(
            "<rdf:li><rdf:Description crs:What='Mask/RangeMask' crs:MaskInverted='false' \
             crs:MaskValue='1' crs:MaskBlendMode='0'><crs:CorrectionRangeMask><rdf:Description \
             crs:Version='3' crs:SampleType='0' {attributes}>{points}</rdf:Description>\
             </crs:CorrectionRangeMask></rdf:Description></rdf:li>"
        )
    }

    fn color(points: &[&str]) -> String {
        let points: String = points.iter().map(|p| format!("<rdf:li>{p}</rdf:li>")).collect();
        let points = format!("<crs:PointModels><rdf:Seq>{points}</rdf:Seq></crs:PointModels>");
        range("crs:Type='1' crs:ColorAmount='0.3'", &points)
    }

    #[test]
    fn ranges_are_translated() {
        let bright = |text: &str| range(&format!("crs:Type='2' crs:LumRange='{text}'"), "");
        // The same without an element in between, as some files have it.
        let short = "<rdf:li crs:What='Mask/RangeMask' crs:MaskInverted='true' crs:MaskValue='0' \
            crs:MaskBlendMode='1'><crs:CorrectionRangeMask crs:Type='2' crs:Invert='true' \
            crs:LumRange='0.603921 0.843137 1.000000 1.000000' crs:Version='3'/></rdf:li>";
        let all = [&color(&["0.7 0.7 0.8 0.6 0.2 0"]), &bright("0 0 0.25 0.5"), short];
        let (masks, complete) = convert(&all.concat(), 1, None);
        assert!(complete);
        let [color_part, dark, light] = &masks[0].parts[..] else { panic!("{masks:?}") };
        let Shape::Color(found) = &color_part.shape else { panic!() };
        assert_eq!((found.samples.len(), found.range), (1, 30.0));
        let [l, t, r, b] = found.samples[0];
        assert!(((l + r) / 2.0 - 0.6).abs() < 1e-5 && ((t + b) / 2.0 - 0.2).abs() < 1e-5);
        let Shape::Brightness(dark) = dark.shape else { panic!() };
        assert_eq!((dark.from, dark.soft_below), (0.0, 0.0));
        // Lightroom's scale is before the tone curve, so the same light has a higher number here.
        assert!((30.0..45.0).contains(&dark.to) && dark.soft_above > 20.0, "{dark:?}");
        assert_eq!((light.how, light.inverted), (How::Subtract, true));
        let Shape::Brightness(light) = light.shape else { panic!() };
        assert!(light.from > 90.0 && light.to == 100.0 && light.soft_above == 0.0, "{light:?}");
        // Finished pictures have one scale.
        assert!((brightness(0.6, false) - 60.0).abs() < 1e-3);

        let depth = range("crs:Type='3' crs:DepthRange='0 0.2 0.8 1'", "");
        for damaged in [&bright("0.5 0.2 0.8 1"), &bright("0 0.2"), &bright("NaN 0 1 1"), &color(&[]), &color(&["0.1 0.2 0.3"]), &depth] {
            let (masks, complete) = convert(damaged, 1, None);
            assert!(masks.is_empty() && !complete, "{damaged}");
        }
    }

    #[test]
    fn masks_stay_in_place_however_the_camera_was_held() {
        // 3 x 2 pixels, packed like Lightroom's: a TIFF after 16 bytes.
        let folder = std::env::temp_dir().join(format!("latent-masks-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("ABC")).unwrap();
        // Each row starts with a value and goes on with differences.
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&[0, 255, 0, 255, 1, 0], 6);
        let tags = [(256, 3), (257, 2), (258, 8), (259, 8), (273, 8 + 2 + 9 * 12), (277, 1), (278, 2), (279, packed.len()), (317, 2)];
        let mut file = vec![0; 16];
        file.extend(b"II\x2a\0\x08\0\0\0\x09\0");
        for (tag, value) in tags {
            file.extend((tag as u16).to_le_bytes());
            file.extend([4, 0, 1, 0, 0, 0]);
            file.extend((value as u32).to_le_bytes());
        }
        file.extend(packed);
        std::fs::write(folder.join("ABC").join("DEF"), file).unwrap();
        let image = "<rdf:li crs:What='Mask/Image' crs:MaskSubType='2' crs:MaskDigest='ABCDEF' \
                     crs:Origin='3,1' crs:WholeImageArea='0/1,0/1,6/1,9/1'/>";

        for shapes in [LINEAR, RADIAL, PAINT, image] {
            let expected = convert(shapes, 1, Some(&folder)).0;
            let expected = draw(&expected[0].parts, SIZE, Flips::default(), None);
            assert!(expected.contains(&0) && expected.iter().any(|v| *v > 200));
            for orientation in 2..=8 {
                let (masks, _) = convert(shapes, orientation, Some(&folder));
                let drawn = draw(&masks[0].parts, SIZE, Flips::from_exif(orientation), None);
                let most = drawn.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                assert!(most <= 2, "{orientation}: {most} {shapes}");
            }
            if shapes == image {
                assert!(expected[15 * 90 + 45] > 230); // the middle of the first row is full
                assert_eq!(expected[2 * 90 + 45], 0); // above it
            }
        }
        // Where a color was picked.
        let place = |orientation| {
            let (masks, _) = convert(&color(&["0 0 0 0.8 0.3 0"]), orientation, None);
            let Shape::Color(color) = &masks[0].parts[0].shape else { panic!() };
            let [l, t, r, b] = color.samples[0];
            Flips::from_exif(orientation).upright_to_stored([(l + r) / 2.0, (t + b) / 2.0])
        };
        for orientation in 1..=8 {
            let [x, y] = place(orientation);
            assert!((x - 0.8).abs() < 1e-5 && (y - 0.3).abs() < 1e-5, "{orientation}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
