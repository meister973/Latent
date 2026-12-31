//! Takes over what was done to a photo in Lightroom: its settings, crop, rating, flag and keywords.
//!
//! They come from an `.xmp` file next to the photo, the catalog of the cloud version of Lightroom on
//! this computer, or the photo itself. All of these are only read. `settings.rs` translates most of
//! the sliders.

use std::{
    collections::{BTreeSet, HashMap},
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::Result;
use serde_json::{Map, Value as Json};

use crate::{
    crop::Crop,
    edits::{Edits, Lens, Name},
    library::{Flag, Mark},
    lightroom_masks,
    profile::{self, description},
    raw::{self, Flips},
    settings, shelf, sidebar,
    sqlite::{Database, Value},
    system,
    xml::{Node, unescape},
    versions,
};

/// What was found for a photo.
#[derive(Clone, Debug, Default)]
pub struct Import {
    /// `None` if it was only rated.
    pub edits: Option<Edits>,
    pub mark: Mark,
    /// Only from `.xmp` files and photos, not from the catalog.
    pub keywords: BTreeSet<String>,
    /// What Latent can't do, and left out.
    pub missing: Vec<&'static str>,
}

/// What the file itself says about a photo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// As in EXIF, from 1 to 8.
    pub orientation: u16,
    /// Pixels of the photo as it is stored, before turning it upright.
    pub size: [f32; 2],
    /// Instead of a finished picture.
    pub is_raw: bool,
}

/// A photo in the catalog.
#[derive(Debug, Default)]
struct Image {
    size: u64,
    sha256: String,
    /// The file with its settings. `None` if they never were changed, or are only in the cloud.
    settings: Option<PathBuf>,
    orientation: Option<u16>,
    mark: Mark,
}

/// The catalogs of Lightroom on this computer.
#[derive(Debug, Default)]
pub struct Lightroom {
    /// Why a catalog couldn't be read.
    pub problem: Option<String>,
    images: Vec<Image>,
    by_size: HashMap<u64, Vec<usize>>,
}

const CATALOG: &str = "Managed Catalog.mcat";

impl Lightroom {
    /// Computers without Lightroom have empty catalogs, and that's fine.
    pub fn find() -> Self {
        let mut all = Self::default();
        // On a Mac the catalog is with the photos instead of with the program's data.
        let library = system::MAC.then(|| shelf::environment("HOME", "Pictures/Lightroom Library.lrlibrary"));
        let places = [shelf::lightroom_data(), library.flatten()].into_iter().flatten();
        let folders = places.filter_map(|place| std::fs::read_dir(place).ok());
        for folder in folders.flatten().flatten() {
            if !folder.path().join(CATALOG).is_file() {
                continue;
            }
            match read_catalog(&folder.path()) {
                Ok(images) => all.images.extend(images),
                Err(e) => all.problem = Some(format!("{e:#}")),
            }
        }
        for (i, image) in all.images.iter().enumerate() {
            all.by_size.entry(image.size).or_default().push(i);
        }
        all
    }

    pub fn len(&self) -> usize {
        self.images.len()
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// The same file under any name. Only its content can tell: cameras start counting again, and
    /// all raws from some of them have the same size.
    fn image(&self, photo: &Path) -> Result<Option<&Image>> {
        let size = std::fs::metadata(photo)?.len();
        let same_size = self.by_size.get(&size).into_iter().flatten().map(|i| &self.images[*i]);
        // Reading a whole file takes long, so only if there may be something to get.
        let is_useful = |image: &&Image| {
            image.settings.is_some() || image.mark != Mark::default() || image.orientation.is_some()
        };
        let mut useful: Vec<_> = same_size.filter(is_useful).collect();
        if useful.is_empty() {
            return Ok(None);
        }
        // Some catalogs have the same file twice.
        useful.sort_by_key(|image| image.settings.is_none());
        let hash = hash(photo)?;
        Ok(useful.into_iter().find(|image| image.sha256.eq_ignore_ascii_case(&hash)))
    }

    /// What was done to a photo. `None` if nothing is known about it.
    pub fn import(&self, photo: &Path) -> Result<Option<Import>> {
        if versions::number(photo).is_some() {
            return Ok(None); // what is there belongs to the photo itself
        }
        let mut shape = None;
        let mut import = |text: &str, orientation: Option<u16>, pictures: Option<&Path>| {
            let shape = match shape {
                Some(shape) => shape,
                None => *shape.insert(raw::shape(photo)?),
            };
            Ok::<_, anyhow::Error>(convert(text, orientation, shape, pictures))
        };
        let name = photo.file_name().unwrap_or_default().to_string_lossy();
        for sidecar in [photo.with_extension("xmp"), photo.with_file_name(format!("{name}.xmp"))] {
            if sidecar.is_file()
                && let Some(found) = import(&read(&sidecar)?, None, None)?
            {
                return Ok(Some(found));
            }
        }
        let image = self.image(photo)?;
        if let Some(image) = image
            && let Some(settings) = &image.settings
        {
            let pictures = pictures(settings);
            let found = import(&read(settings)?, image.orientation, pictures.as_deref())?;
            let mut found = found.unwrap_or_default();
            found.mark = image.mark;
            return Ok(Some(found));
        }
        let mut found = match raw::xmp(photo) {
            Some(text) => import(&text, None, None)?,
            None => None,
        };
        if let Some(image) = image {
            let mark = if image.mark == Mark::default() { None } else { Some(image.mark) };
            // Turning a photo isn't one of its settings.
            let shape = raw::shape(photo)?;
            let turns = turns(image.orientation.unwrap_or(shape.orientation), shape.orientation);
            if turns != 0 && found.as_ref().is_none_or(|found| found.edits.is_none()) {
                let crop = Crop { turns, ..Default::default() };
                let edits = Some(Edits { crop, ..Default::default() });
                found = Some(Import { edits, ..found.unwrap_or_default() });
            }
            if let Some(mark) = mark {
                found.get_or_insert_default().mark = mark;
            }
        }
        Ok(found)
    }
}

/// Where a catalog keeps what its AI selected in photos.
pub fn pictures(settings: &Path) -> Option<PathBuf> {
    Some(settings.parent()?.parent()?.join("auxiliary"))
}

fn read(path: &Path) -> Result<String> {
    Ok(String::from_utf8_lossy(&profile::read(path)?).into_owned())
}

fn hash(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(path)?;
    let mut buffer = vec![0; 1 << 20];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// All photos in a catalog of the cloud version.
fn read_catalog(folder: &Path) -> Result<Vec<Image>> {
    let mut database = Database::open(&folder.join(CATALOG))?;
    let docs = database.table("docs")?;
    let revisions = database.table("revs")?;
    let [kind, subtype, deleted, winner] =
        ["type", "subtype", "deleted", "winningRevSequence"].map(|name| docs.column(name));
    let (kind, subtype, deleted, winner) = (kind?, subtype?, deleted?, winner?);
    let content = revisions.column("content")?;
    let mut wanted = Vec::new();
    database.each(&docs, |(_, row)| {
        let text = |i: usize| row.get(i).map_or("", Value::text);
        let number = |i: usize| row.get(i).and_then(Value::integer);
        if text(kind) == "asset" && text(subtype) == "image" && number(deleted) != Some(1) {
            wanted.extend(number(winner));
        }
    })?;
    // Neighbors are often on the same page.
    wanted.sort_unstable();
    let mut images = Vec::new();
    for revision in wanted {
        let row = database.get(&revisions, revision)?;
        if let Some(value) = row.as_ref().and_then(|row| row.get(content))
            && let Some(json) = unpack(value.bytes())
        {
            images.extend(image(&json, &folder.join("settings")));
        }
    }
    Ok(images)
}

fn image(json: &Json, settings: &Path) -> Option<Image> {
    let text = |path: &str| json.pointer(path).and_then(Json::as_str);
    // Votes are by user, and there is one.
    let vote = |list: &str, name: &str| {
        json.get(list)?.as_object()?.values().find_map(|vote| vote.get(name))
    };
    let settings = text("/develop/xmpCameraRaw/sha256")
        // It becomes part of a path.
        .filter(|hash| !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        // Photos that nobody edited have the same settings as when they were imported.
        .filter(|_| json.pointer("/develop/fromDefaults") != Some(&Json::Bool(true)))
        .map(|hash| settings.join(hash))
        .filter(|path| path.is_file());
    Some(Image {
        size: json.pointer("/importSource/fileSize").and_then(Json::as_u64).unwrap_or(0),
        sha256: text("/importSource/sha256")?.to_owned(),
        settings,
        orientation: json
            .pointer("/develop/userOrientation")
            .and_then(Json::as_u64)
            .filter(|code| (1..=8).contains(code))
            .map(|code| code as u16),
        mark: Mark {
            rating: vote("ratings", "rating").and_then(Json::as_u64).unwrap_or(0).min(5) as u8,
            flag: match vote("reviews", "flag").and_then(Json::as_str) {
                Some("pick") => Flag::Pick,
                Some("reject") => Flag::Reject,
                _ => Flag::None,
            },
        },
    })
}

/// Reads MessagePack. What JSON doesn't have becomes null.
fn unpack(bytes: &[u8]) -> Option<Json> {
    fn take<'a>(from: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = from.split_at_checked(count)?;
        *from = rest;
        Some(taken)
    }
    fn number(from: &mut &[u8], size: usize) -> Option<u64> {
        Some(take(from, size)?.iter().fold(0, |all, byte| all << 8 | u64::from(*byte)))
    }
    fn text(from: &mut &[u8], size: usize) -> Option<Json> {
        Some(String::from_utf8_lossy(take(from, size)?).into())
    }
    fn list(from: &mut &[u8], count: usize, depth: usize) -> Option<Json> {
        (0..count).map(|_| value(from, depth)).collect()
    }
    fn map(from: &mut &[u8], count: usize, depth: usize) -> Option<Json> {
        let mut all = Map::new();
        for _ in 0..count {
            let key = value(from, depth)?;
            let value = value(from, depth)?;
            if let Json::String(key) = key {
                all.insert(key, value);
            }
        }
        Some(all.into())
    }
    fn value(from: &mut &[u8], depth: usize) -> Option<Json> {
        let depth = depth.checked_sub(1)?;
        let kind = number(from, 1)? as u8;
        let low = usize::from(kind & 15);
        Some(match kind {
            0..0x80 => kind.into(),
            0x80..0x90 => map(from, low, depth)?,
            0x90..0xa0 => list(from, low, depth)?,
            0xa0..0xc0 => text(from, usize::from(kind & 31))?,
            0xc2 => false.into(),
            0xc3 => true.into(),
            0xc4..=0xc6 => {
                let size = number(from, 1 << (kind - 0xc4))? as usize;
                take(from, size)?;
                Json::Null
            }
            0xca => f32::from_bits(number(from, 4)? as u32).into(),
            0xcb => f64::from_bits(number(from, 8)?).into(),
            0xcc..=0xcf => number(from, 1 << (kind - 0xcc))?.into(),
            0xd0..=0xd3 => {
                let size = 1 << (kind - 0xd0);
                let unused = 64 - 8 * size as u32;
                ((number(from, size)? << unused) as i64 >> unused).into()
            }
            0xd9..=0xdb => {
                let size = number(from, 1 << (kind - 0xd9))? as usize;
                text(from, size)?
            }
            0xdc | 0xdd => {
                let count = number(from, 2 << (kind - 0xdc))? as usize;
                list(from, count, depth)?
            }
            0xde | 0xdf => {
                let count = number(from, 2 << (kind - 0xde))? as usize;
                map(from, count, depth)?
            }
            0xe0.. => (kind as i8).into(),
            0xc7..=0xc9 | 0xd4..=0xd8 => {
                let size = match kind {
                    0xc7..=0xc9 => number(from, 1 << (kind - 0xc7))? as usize,
                    _ => 1 << (kind - 0xd4),
                };
                take(from, size.checked_add(1)?)?;
                Json::Null
            }
            _ => Json::Null,
        })
    }
    value(&mut &*bytes, 64)
}

/// Translates a settings file. `None` if it has no settings, no rating and no keywords, or if they are already
/// part of the picture. `orientation` is how the user turned the photo, if the file doesn't say it.
/// `pictures` is from [`pictures`].
pub fn convert(
    text: &str,
    orientation: Option<u16>,
    shape: Shape,
    pictures: Option<&Path>,
) -> Option<Import> {
    let root = Node::parse(text);
    let top = description(&root)?;
    let is = |name: &str| top.attribute(name).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let mut import = Import::default();
    // -1 is a rejected photo.
    match top.attribute("xmp:Rating").and_then(|v| v.parse::<f32>().ok()) {
        Some(rating) if rating < 0.0 => import.mark.flag = Flag::Reject,
        Some(rating) => import.mark.rating = rating.min(5.0) as u8,
        None => {}
    }
    if let Some(list) = top.child("dc:subject").and_then(|subject| subject.child("rdf:Bag")) {
        import.keywords = list.children.iter().filter_map(|word| sidebar::clean(&word.text())).take(MOST_KEYWORDS).collect();
    }
    let has_settings = is("crs:HasSettings") || top.attribute("crs:Exposure2012").is_some();
    // Exported pictures say how they were made. Doing it once more would be wrong.
    if has_settings && !is("crs:AlreadyApplied") {
        let mut edits = Edits::default();
        settings::apply(top, &mut edits);
        if !settings::apply_style(top, &mut edits) {
            import.missing.push("a profile that isn't on this computer");
        }
        edits.lens = lens(top);
        let own = top.attribute("tiff:Orientation").and_then(|v| v.parse().ok());
        let user = orientation.or(own).filter(|code| (1..=8).contains(code));
        edits.crop = crop(top, user.unwrap_or(shape.orientation), shape);
        let (masks, complete) = lightroom_masks::masks(top, shape, pictures);
        edits.masks = masks;
        let (spots, all_spots) = lightroom_masks::spots(top, shape);
        edits.spots = spots;
        if !all_spots {
            import.missing.push("some healing");
        }
        if !complete {
            import.missing.push("some masks");
        }
        import.edits = Some(edits.sanitized());
        import.missing.extend(missing(top));
    }
    (import.edits.is_some() || import.mark != Mark::default() || !import.keywords.is_empty()).then_some(import)
}

/// Files can say anything.
const MOST_KEYWORDS: usize = 500;

/// The same profile as in Lightroom, or none. It ignores what the camera wrote down.
fn lens(top: &Node) -> Lens {
    if top.attribute("crs:LensProfileEnable") != Some("1") {
        return Lens::OFF;
    }
    let file = top.attribute("crs:LensProfileFilename").unwrap_or_default();
    let share = |name: &str| number(top, name).unwrap_or(100.0);
    Lens {
        on: true,
        profile: Name::new(&unescape(file)),
        distortion: share("crs:LensProfileDistortionScale"),
        vignetting: share("crs:LensProfileVignettingScale"),
        fringes: top.attribute("crs:AutoLateralCA") == Some("1"),
    }
}

fn number(node: &Node, name: &str) -> Option<f32> {
    let value = node.attribute(name)?.parse().ok();
    value.filter(|v: &f32| v.is_finite())
}

/// Quarter turns clockwise that an EXIF orientation asks for.
fn quarters(orientation: u16) -> u8 {
    match orientation {
        3 | 4 => 2,
        5 | 6 => 1,
        7 | 8 => 3,
        _ => 0,
    }
}

fn turns(user: u16, own: u16) -> u8 {
    (4 + quarters(user) - quarters(own)) % 4
}

/// Lightroom's crop is in units of the stored photo: two opposite corners of a rectangle that is
/// turned around its middle.
fn crop(top: &Node, user: u16, shape: Shape) -> Crop {
    let turns = turns(user, shape.orientation);
    let whole = Crop { turns, ..Default::default() };
    if top.attribute("crs:HasCrop").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return whole;
    }
    let side = |name: &str, or: f32| number(top, name).unwrap_or(or);
    let [w, h] = shape.size;
    let (left, right) = (side("crs:CropLeft", 0.0) * w, side("crs:CropRight", 1.0) * w);
    let (top_, bottom) = (side("crs:CropTop", 0.0) * h, side("crs:CropBottom", 1.0) * h);
    let angle = side("crs:CropAngle", 0.0);
    let (sin, cos) = angle.to_radians().sin_cos();
    let (dx, dy) = (right - left, bottom - top_);
    let mut size = [dx * cos + dy * sin, dy * cos - dx * sin];
    if size[0] < 1.0 || size[1] < 1.0 {
        return whole;
    }
    // From here on as the user sees it.
    let flips = Flips::from_exif(user);
    let middle = [(left + right) / 2.0 / w, (top_ + bottom) / 2.0 / h];
    let [x, y] = flips.stored_to_upright(middle);
    let mut frame = [w, h];
    if flips.transpose {
        size.reverse();
        frame.reverse();
    }
    let angle = if flips.is_mirrored() { angle } else { -angle };
    // To the frame, which is turned with the crop.
    let (sin, cos) = angle.to_radians().sin_cos();
    let (x, y) = ((x - 0.5) * frame[0], (y - 0.5) * frame[1]);
    let middle = [
        (x * cos - y * sin) / frame[0] + 0.5,
        (x * sin + y * cos) / frame[1] + 0.5,
    ];
    let half = [size[0] / frame[0] / 2.0, size[1] / frame[1] / 2.0];
    let crop = Crop {
        turns,
        angle,
        perspective: Default::default(),
        rect: [middle[0] - half[0], middle[1] - half[1], middle[0] + half[0], middle[1] + half[1]],
    };
    // Rounding may have put it a hair over the edge.
    let own = if Flips::from_exif(shape.orientation).transpose { [h, w] } else { [w, h] };
    crop.sanitized().fitted(own)
}

/// Whether a point color does something: its numbers are a color, three changes and the range.
fn changes_color(text: &str) -> bool {
    let changes = text.split(',').skip(3).take(3);
    !text.starts_with('-')
        && changes.into_iter().any(|v| v.trim().parse().is_ok_and(|v: f32| v != 0.0))
}

/// What the photo has that Latent can't show.
fn missing(top: &Node) -> Vec<&'static str> {
    let set = |name: &str| number(top, name).is_some_and(|v| v != 0.0);
    let items = |name: &str| {
        let list = top.child(name).and_then(|node| node.child("rdf:Seq"));
        list.map_or(0, |list| list.children.len())
    };
    let is = |node: Option<&Node>, name: &str| {
        let value = node.and_then(|node| node.attribute(name));
        value.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    };
    let point_colors = top.child("crs:PointColors").and_then(|node| node.child("rdf:Seq"));
    let point_colors = point_colors.into_iter().flat_map(|list| &list.children);
    let perspective = ["Vertical", "Horizontal", "Rotate", "Aspect", "X", "Y", "Upright"];
    [
        // Old versions only wrote the second one, and new ones both.
        (items("crs:RetouchAreas") == 0 && items("crs:RetouchInfo") > 0, "healing"),
        (is(top.child("crs:LensBlur"), "crs:Active"), "lens blur"),
        (point_colors.into_iter().any(|c| changes_color(&c.text())), "point color"),
        (is(Some(top), "crs:HDREditMode"), "HDR"),
        (
            set("crs:LensManualDistortionAmount")
                || perspective.iter().any(|name| set(&format!("crs:Perspective{name}"))),
            "perspective",
        ),
    ]
    .into_iter()
    .filter_map(|(is_there, name)| is_there.then_some(name))
    .collect()
}

/// A short text about what is missing, like "healing (3), masks (12)".
pub fn count_missing<'a>(all: impl IntoIterator<Item = &'a Import>) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in all.into_iter().flat_map(|import| &import.missing) {
        match counts.iter_mut().find(|(known, _)| known == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let parts: Vec<_> = counts.iter().map(|(name, count)| format!("{name} ({count})")).collect();
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: Shape = Shape { orientation: 1, size: [6000.0, 4000.0], is_raw: true };

    fn settings(attributes: &str, children: &str) -> String {
        format!(
            "<x:xmpmeta><rdf:RDF><rdf:Description crs:HasSettings=\"True\" {attributes}>{children}\
             </rdf:Description></rdf:RDF></x:xmpmeta>"
        )
    }

    fn edits(attributes: &str, orientation: Option<u16>, shape: Shape) -> Edits {
        convert(&settings(attributes, ""), orientation, shape, None).unwrap().edits.unwrap()
    }

    #[test]
    fn crops_are_the_same_piece_of_the_photo() {
        let crop = "crs:HasCrop=\"True\" crs:CropLeft=\"0.2\" crs:CropTop=\"0.3\" \
                    crs:CropRight=\"0.7\" crs:CropBottom=\"0.8\"";
        for angle in [0.0, 6.0, -6.0] {
            for user in [1, 3, 6, 8, 2, 5] {
                // The file itself may know how the camera was held, or not. Latent only turns.
                for own in [1, user] {
                    if own != user && matches!(user, 2 | 5) {
                        continue;
                    }
                    let shape = Shape { orientation: own, ..SHAPE };
                    let text = format!("{crop} crs:CropAngle=\"{angle}\"");
                    let crop = edits(&text, Some(user), shape).crop;
                    let flips = Flips::from_exif(own);
                    let (w, h) = flips.display_size(6000, 4000);
                    let corners = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|corner| {
                        flips.upright_to_stored(crop.to_photo([w as f32, h as f32], corner))
                    });
                    for wanted in [[0.2, 0.3], [0.7, 0.8]] {
                        let near = |c: &[f32; 2]| {
                            (c[0] - wanted[0]).abs() < 1e-3 && (c[1] - wanted[1]).abs() < 1e-3
                        };
                        assert!(corners.iter().any(near), "{angle} {user} {own}: {corners:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn settings_become_edits() {
        let all = "crs:Exposure2012=\"+0.50\" crs:WhiteBalance=\"Custom\" crs:Temperature=\"3400\" \
                   crs:Tint=\"-12\" xmp:Rating=\"3\" crs:LensProfileEnable=\"1\"";
        let import = convert(&settings(all, ""), None, SHAPE, None).unwrap();
        let edits = import.edits.unwrap();
        assert_eq!((edits.exposure, edits.light.kelvin, edits.light.tint), (0.5, 3400.0, -12.0));
        assert_eq!((import.mark.rating, import.missing.len()), (3, 0));
        assert!(edits.lens.on);
        let without = all.replace("LensProfileEnable=\"1\"", "LensProfileEnable=\"0\"");
        assert!(!self::edits(&without, None, SHAPE).lens.on);
        assert_eq!(edits.crop, Crop::default());
        let as_shot = all.replace("Custom", "As Shot");
        assert!(!self::edits(&as_shot, None, SHAPE).light.is_known());
    }

    #[test]
    fn finished_pictures_are_not_edited_again() {
        let all = "crs:Exposure2012=\"+0.50\" crs:AlreadyApplied=\"True\"";
        assert!(convert(&settings(all, ""), None, SHAPE, None).is_none());
        let rejected = format!("{all} xmp:Rating=\"-1\"");
        let import = convert(&settings(&rejected, ""), None, SHAPE, None).unwrap();
        assert!(import.edits.is_none() && import.mark.flag == Flag::Reject);
        assert!(convert("not settings", None, SHAPE, None).is_none());
    }

    #[test]
    fn keywords_are_read() {
        let list = "<dc:subject><rdf:Bag><rdf:li>witch  hat</rdf:li><rdf:li>Kaninchen &amp; Co</rdf:li><rdf:li> </rdf:li>\
                    <rdf:li>witch hat</rdf:li></rdf:Bag></dc:subject>";
        let import = convert(&settings("", list), None, SHAPE, None).unwrap();
        assert_eq!(import.keywords.iter().collect::<Vec<_>>(), ["Kaninchen & Co", "witch hat"]);
        // Also from a finished picture, where the settings don't count.
        let import = convert(&settings("crs:AlreadyApplied=\"True\"", list), None, SHAPE, None).unwrap();
        assert!(import.edits.is_none() && import.keywords.len() == 2);
        assert!(convert(&settings("crs:AlreadyApplied=\"True\"", "<dc:subject/>"), None, SHAPE, None).is_none());
    }

    #[test]
    fn reads_message_pack() {
        let bytes = [
            0x83, 0xa1, b'a', 0x93, 1, 0xff, 0xcd, 1, 0, 0xa1, b'b', 0xc3, 0xa1, b'c', 0xcb, 0x3f,
            0xf8, 0, 0, 0, 0, 0, 0,
        ];
        let json = unpack(&bytes).unwrap();
        assert_eq!(json, serde_json::json!({"a": [1, -1, 256], "b": true, "c": 1.5}));
        for end in 0..bytes.len() {
            assert!(unpack(&bytes[..end]).is_none());
        }
        assert!(unpack(&[0x91; 1000]).is_none(), "too deep");
        assert!(unpack(&[0xdd, 0xff, 0xff, 0xff, 0xff]).is_none());
    }

    #[test]
    fn point_colors_that_change_nothing_are_not_missing() {
        assert!(!changes_color(
            "1.331567, 0.787436, 0.296251, 0.000000, 0.000000, 0.000000, 0.500000"
        ));
        assert!(changes_color(
            "1.325997, 0.620042, 0.113482, 0.000000, 0.000000, 0.030000, 0.500000"
        ));
        assert!(!changes_color("-1.000000, 0.1, 0.1, 1, 1, 1") && !changes_color(""));
    }

    #[test]
    fn copies_of_a_photo_are_recognized() {
        let folder = std::env::temp_dir().join(format!("latent-copies-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let photo = |name: &str, content: &str| {
            let path = folder.join(name);
            std::fs::write(&path, content).unwrap();
            path
        };
        let edited = |settings: &str, content: &str| Image {
            size: content.len() as u64,
            sha256: hash(&photo("original", content)).unwrap(),
            settings: Some(settings.into()),
            ..Default::default()
        };
        let mut lightroom = Lightroom::default();
        lightroom.images = vec![edited("first", "one"), edited("second", "two")];
        lightroom.by_size.insert(3, vec![0, 1]);
        let found = |path: PathBuf| {
            let image = lightroom.image(&path).unwrap()?;
            image.settings.as_ref()?.to_str()
        };
        assert_eq!(found(photo("dsc1.arw", "one")), Some("first"));
        // Another photo with the same number and size.
        assert_eq!(found(photo("DSC1.ARW", "123")), None);
        assert_eq!(found(photo("DSC2.ARW", "two")), Some("second"));
        assert_eq!(found(photo("renamed.arw", "two")), Some("second"));
        assert_eq!(found(photo("renamed.arw", "123")), None);
        assert_eq!(found(photo("DSC2.ARW", "longer")), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn photos_in_the_catalog_are_recognized() {
        let json = serde_json::json!({
            "importSource": {"fileName": "DSC1.ARW", "fileSize": 9, "sha256": "ab"},
            "develop": {"userOrientation": 8, "xmpCameraRaw": {"sha256": "../secret"}},
            "ratings": {"me": {"rating": 9}},
            "reviews": {"me": {"flag": "pick"}},
        });
        let image = image(&json, Path::new("")).unwrap();
        assert_eq!((image.size, image.orientation), (9, Some(8)));
        assert_eq!(image.mark, Mark { rating: 5, flag: Flag::Pick });
        assert!(image.settings.is_none(), "not a hash");
    }
}
