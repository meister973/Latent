//! Nikon raws with High Efficiency compression, which `rawler` refuses before it looks at anything else. This
//! finds the sensor data for `nikon-he`, and makes a file from which `rawler` reads the rest.

use crate::profile::Tags;

const SUB_IFDS: u16 = 330;
const STRIP_OFFSETS: u16 = 273;
const STRIP_BYTE_COUNTS: u16 = 279;
const EXIF: u16 = 34665;
const MAKER_NOTE: u16 = 37500;
/// Where newer cameras write how they compress, as the sixth of its 16 bit numbers.
const COMPRESSION: u16 = 0x51;
const LOSSLESS: u16 = 3;

/// Where things are in such a file.
pub struct HighEfficiency<'a> {
    file: &'a [u8],
    data: &'a [u8],
    start: usize,
    /// Where the file says where the sensor data starts and how long it is.
    strip: [usize; 2],
    compression: usize,
}

impl<'a> HighEfficiency<'a> {
    /// `None` for all other files.
    pub fn find(file: &'a [u8]) -> Option<Self> {
        let root = Tags::of_file(file)?;
        let below = root.integers(SUB_IFDS)?.into_iter().take(8).filter_map(|place| root.at(place));
        let (raw, start, data) = below.into_iter().find_map(|tags| {
            let (start, size) = (*tags.integers(STRIP_OFFSETS)?.first()?, *tags.integers(STRIP_BYTE_COUNTS)?.first()?);
            // If the file was cut off, the decoder says so.
            let data = file.get(start..start.saturating_add(size).min(file.len()))?;
            nikon_he::is_high_efficiency(data).then_some((tags, start, data))
        })?;
        let note = root.at(*root.integers(EXIF)?.first()?)?.place(MAKER_NOTE)?;
        // The places in it are relative to a header of its own.
        let note = file[note..].starts_with(b"Nikon\0").then_some(note + 10)?;
        let compression = note + Tags::of_file(&file[note..])?.place(COMPRESSION)? + 10;
        let strip = [raw.place(STRIP_OFFSETS)?, raw.place(STRIP_BYTE_COUNTS)?];
        let is_before = strip.iter().chain([&compression]).all(|place| place + 4 <= start);
        is_before.then_some(Self { file, data, start, strip, compression })
    }

    /// Everything before the sensor data, which cameras write last. It says that nothing follows, and that this
    /// is a kind of compression that `rawler` knows.
    pub fn head(&self) -> Vec<u8> {
        let mut head = self.file[..self.start].to_vec();
        for place in self.strip {
            head[place..place + 4].fill(0);
        }
        let kind = if head.starts_with(b"II") { LOSSLESS.to_le_bytes() } else { LOSSLESS.to_be_bytes() };
        head[self.compression..self.compression + 2].copy_from_slice(&kind);
        head
    }

    pub fn decode(&self, width: usize, height: usize) -> Result<Vec<u16>, nikon_he::Error> {
        nikon_he::decode(self.data, width, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::RawFile;

    const LONG: u16 = 4;
    const SHORT: u16 = 3;

    /// Adds a directory to `file` and then the values that are too long to be in it. Returns where it is.
    fn directory(file: &mut Vec<u8>, from: usize, entries: &[(u16, u16, u32, &[u8])]) -> u32 {
        let start = file.len() - from;
        let mut bytes = (entries.len() as u16).to_le_bytes().to_vec();
        let mut values = Vec::new();
        for (tag, kind, count, value) in entries {
            bytes.extend([tag.to_le_bytes(), kind.to_le_bytes()].concat());
            bytes.extend(count.to_le_bytes());
            let mut place = value.to_vec();
            if value.len() > 4 {
                place = ((start + 2 + entries.len() * 12 + 4 + values.len()) as u32).to_le_bytes().to_vec();
                values.extend(*value);
            }
            place.resize(4, 0);
            bytes.extend(place);
        }
        bytes.extend([0; 4]);
        file.extend([bytes, values].concat());
        start as u32
    }

    /// What a Zf writes, but only the beginning of the sensor data.
    fn photo() -> Vec<u8> {
        let mut note = b"Nikon\0\x02\x11\0\0II*\0\x08\0\0\0".to_vec();
        let mut compression = b"0100Z001".to_vec();
        compression.extend([0, 0, 14, 0, 0, 0]);
        let black: Vec<u8> = [1008u16; 4].iter().flat_map(|level| level.to_le_bytes()).collect();
        let tags: [(u16, u16, u32, &[u8]); 3] =
            [(0x3d, SHORT, 4, &black), (COMPRESSION, 7, 14, &compression), (0x8c, 7, 8, b"I0\0\0\0\0\0\0")];
        assert_eq!(directory(&mut note, 10, &tags), 8, "rawler looks nowhere else");

        let mut file = b"II*\0\0\0\0\0".to_vec();
        let exif = directory(&mut file, 0, &[(MAKER_NOTE, 7, note.len() as u32, &note)]).to_le_bytes();
        let number = |value: u32| value.to_le_bytes();
        let data = b"\xff\x10\xff\x50\0\x22CONTACT_INTOPIX_";
        let make = |file: &mut Vec<u8>, strip: u32| {
            directory(
                file,
                0,
                &[
                    (254, LONG, 1, &number(0)),
                    (256, LONG, 1, &number(6064)),
                    (257, LONG, 1, &number(4040)),
                    (258, SHORT, 1, &[14, 0]),
                    (259, SHORT, 1, &34713u16.to_le_bytes()),
                    (262, SHORT, 1, &32803u16.to_le_bytes()),
                    (STRIP_OFFSETS, LONG, 1, &number(strip)),
                    (277, SHORT, 1, &[1, 0]),
                    (278, LONG, 1, &number(4040)),
                    (STRIP_BYTE_COUNTS, LONG, 1, &number(data.len() as u32)),
                ],
            )
        };
        const START: usize = 2000;
        let raw = make(&mut file, START as u32).to_le_bytes();
        let root = directory(
            &mut file,
            0,
            &[
                (271, 2, 18, b"NIKON CORPORATION\0"),
                (272, 2, 10, b"NIKON Z f\0"),
                (274, SHORT, 1, &[8, 0]),
                (SUB_IFDS, LONG, 1, &raw),
                (EXIF, LONG, 1, &exif),
            ],
        );
        file[4..8].copy_from_slice(&root.to_le_bytes());
        assert!(file.len() <= START, "{}", file.len());
        file.resize(START, 0);
        file.extend(data);
        file
    }

    #[test]
    fn everything_but_the_sensor_data_comes_from_rawler() {
        let file = photo();
        let found = HighEfficiency::find(&file).unwrap();
        assert_eq!(found.head().len(), found.start);
        let path = std::env::temp_dir().join(format!("latent-high-efficiency-{}.nef", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        let shape = crate::raw::shape(&path);
        let decoded = RawFile::open(&path).unwrap().decode();
        std::fs::remove_file(&path).unwrap();
        let shape = shape.unwrap();
        assert_eq!((shape.size, shape.orientation), ([6048.0, 4032.0], 8));
        let error = format!("{:#}", decoded.err().unwrap());
        assert!(error.contains("High Efficiency data is damaged"), "{error}");
    }

    #[test]
    fn other_and_damaged_files_are_left_to_rawler() {
        let file = photo();
        assert!(HighEfficiency::find(b"II*\0").is_none());
        let mut lossless = file.clone();
        lossless[2000] = 0;
        assert!(HighEfficiency::find(&lossless).is_none());
        for end in 0..file.len() {
            if let Some(found) = HighEfficiency::find(&file[..end]) {
                found.head();
            }
        }
        for at in 0..2000 {
            let mut damaged = file.clone();
            damaged[at] ^= 0xff;
            if let Some(found) = HighEfficiency::find(&damaged) {
                found.head();
            }
        }
    }
}
