//! How the camera was held, and when, for two older formats in which `rawler` doesn't look for that:
//! Canon's CRW and Phase One's IIQ.

/// What is known about a shot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shot {
    /// Like in EXIF, from 1 to 8.
    pub orientation: Option<u16>,
    /// Seconds since the start of 1970, by the camera's clock.
    pub taken: Option<i64>,
}

/// Nothing for all other files.
pub fn read(file: &[u8]) -> Shot {
    if file.get(6..14) == Some(b"HEAPCCDR") {
        let mut shot = Shot::default();
        if let Some(start) = long(file, 2) {
            crw(file, start as usize..file.len(), 0, &mut { MOST_ENTRIES }, &mut shot);
        }
        shot
    } else if file.get(8..12) == Some(b"IIII") {
        Shot { orientation: iiq(file), taken: None }
    } else {
        Shot::default()
    }
}

fn short(file: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(file.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn long(file: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(file.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// In all lists of a file together. Real ones have about a hundred, but a damaged one can lead around in
/// circles.
const MOST_ENTRIES: u32 = 10_000;

/// A CRW is made of heaps in heaps. Each ends with a list of what is in it. `None` where one is cut off.
fn crw(file: &[u8], heap: std::ops::Range<usize>, depth: u32, left: &mut u32, shot: &mut Shot) -> Option<()> {
    const TIME: u16 = 0x180e;
    const SIZE_AND_TURN: u16 = 0x1810;
    if depth > 4 {
        return None;
    }
    let list = heap.start + long(file, heap.end.checked_sub(4)?)? as usize;
    let file = file.get(..heap.end)?;
    for i in 0..usize::from(short(file, list)?) {
        *left = left.checked_sub(1)?;
        let entry = list + 2 + i * 10;
        let kind = short(file, entry)?;
        if kind & 0xc000 != 0 {
            continue; // the value is in the list itself, and none of these is wanted
        }
        let start = heap.start + long(file, entry + 6)? as usize;
        let end = start + long(file, entry + 2)? as usize;
        match kind {
            TIME => shot.taken = long(file, start).filter(|time| *time > 0).map(i64::from),
            SIZE_AND_TURN => {
                shot.orientation = match long(file, start + 12)? {
                    0 => Some(1),
                    90 => Some(6),
                    180 => Some(3),
                    270 => Some(8),
                    _ => None,
                }
            }
            // Smaller than this one, or it could go on forever.
            _ if matches!(kind & 0x3800, 0x2800 | 0x3000) && end <= heap.end && end - start < heap.len() => {
                crw(file, start..end, depth + 1, left, shot);
            }
            _ => {}
        }
    }
    Some(())
}

/// An IIQ has a list of its own after the head of a TIFF.
fn iiq(file: &[u8]) -> Option<u16> {
    const TURN: u32 = 0x100;
    const START: usize = 8;
    let list = START + long(file, START + 8)? as usize;
    let count = long(file, list)?.min(10_000) as usize;
    let entry = (0..count).map(|i| list + 8 + i * 16).find(|entry| long(file, *entry) == Some(TURN))?;
    Some([1, 6, 8, 3][long(file, entry + 12)? as usize & 3])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heap(entries: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut all = Vec::new();
        let mut list = (entries.len() as u16).to_le_bytes().to_vec();
        for (kind, data) in entries {
            list.extend(kind.to_le_bytes());
            list.extend((data.len() as u32).to_le_bytes());
            list.extend((all.len() as u32).to_le_bytes());
            all.extend(data);
        }
        let at = all.len() as u32;
        [all, list, at.to_le_bytes().to_vec()].concat()
    }

    fn longs(all: &[u32]) -> Vec<u8> {
        all.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn canon_files_say_how_and_when() {
        let file = |turn| {
            let inner = heap(&[(0x1810, longs(&[3072, 2048, 0, turn])), (0x180e, longs(&[1_083_408_238, 0, 0]))]);
            let whole = heap(&[(0x2005, vec![7; 9]), (0x300a, inner)]);
            [&b"II\x1a\0\0\0HEAPCCDR"[..], &[0; 12], &whole].concat()
        };
        for (turn, orientation) in [(0, Some(1)), (90, Some(6)), (180, Some(3)), (270, Some(8)), (45, None)] {
            assert_eq!(read(&file(turn)), Shot { orientation, taken: Some(1_083_408_238) });
        }
        // Damaged files are no reason to panic.
        let whole = file(90);
        for end in 0..whole.len() {
            read(&whole[..end]);
        }
        for at in 0..whole.len() {
            let mut broken = whole.clone();
            broken[at] = 0xff;
            read(&broken);
        }
    }

    #[test]
    fn a_file_that_leads_around_in_circles_ends() {
        // Each heap has 5000 entries, and all of them are the next one.
        let mut inner = heap(&[]);
        for _ in 0..4 {
            let mut list = 5000u16.to_le_bytes().to_vec();
            for _ in 0..5000 {
                list.extend(0x2800u16.to_le_bytes());
                list.extend(longs(&[inner.len() as u32, 0]));
            }
            let at = (inner.len() as u32).to_le_bytes();
            inner = [inner, list, at.to_vec()].concat();
        }
        let start = std::time::Instant::now();
        assert_eq!(read(&[&b"II\x1a\0\0\0HEAPCCDR"[..], &[0; 12], &inner].concat()), Shot::default());
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn phase_one_files_say_how() {
        for (turn, orientation) in [(0, 1), (1, 6), (2, 8), (3, 3)] {
            let list = longs(&[2, 0, 0x101, 4, 4, 9, 0x100, 4, 4, turn]);
            let file = [&b"II*\0\0\0\0\0IIIICwaR"[..], &longs(&[12]), &list].concat();
            assert_eq!(read(&file).orientation, Some(orientation));
            for end in 0..file.len() {
                read(&file[..end]);
            }
        }
        assert_eq!(read(b"II*\0\x08\0\0\0"), Shot::default());
    }
}
