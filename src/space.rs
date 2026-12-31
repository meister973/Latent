//! The color spaces that exports can be in. All except sRGB also have the colors that sRGB doesn't, as far as
//! the sensor saw them (see [`crate::look::Look::open`]). Everything else looks the same in all of them.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{
    display::{Display, STEPS},
    look::decode,
    table::Matrix,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Space {
    #[default]
    Srgb,
    P3,
    Adobe,
    ProPhoto,
}

/// Red, green and blue in XYZ, in the light D50 like all ICC profiles.
const P3: Matrix = [[0.515_12, 0.291_98, 0.157_1], [0.241_2, 0.692_25, 0.066_57], [-0.001_05, 0.041_89, 0.784_07]];
const ADOBE: Matrix = [[0.609_74, 0.205_28, 0.149_19], [0.311_11, 0.625_67, 0.063_22], [0.019_47, 0.060_87, 0.744_57]];
/// Its white is D50, unlike that of the others.
const PROPHOTO: Matrix = [[0.797_67, 0.135_19, 0.031_35], [0.288_04, 0.711_87, 0.000_09], [0.0, 0.0, 0.825_1]];
const PROPHOTO_POWER: f32 = 1.8;
/// Adobe RGB has a plain power instead of the curve of sRGB.
const ADOBE_POWER: f32 = 563.0 / 256.0;

impl Space {
    pub const ALL: [Self; 4] = [Self::Srgb, Self::P3, Self::Adobe, Self::ProPhoto];

    pub fn name(self) -> &'static str {
        match self {
            Self::Srgb => "sRGB",
            Self::P3 => "Display P3",
            Self::Adobe => "Adobe RGB",
            Self::ProPhoto => "ProPhoto RGB",
        }
    }

    /// How to get there from sRGB, for the shader.
    pub fn display(self) -> Option<Arc<Display>> {
        let (colors, power) = match self {
            Self::Srgb => return None,
            Self::P3 => (P3, None),
            Self::Adobe => (ADOBE, Some(ADOBE_POWER)),
            Self::ProPhoto => (PROPHOTO, Some(PROPHOTO_POWER)),
        };
        let matrix = Display::from_srgb(&colors)?;
        let curve = std::array::from_fn(|i| {
            let v = i as f32 / (STEPS - 1) as f32;
            let v = power.map_or(v, |power| decode(v).powf(1.0 / power));
            [v, v, v, 0.0]
        });
        Some(Arc::new(Display { matrix, curve, power }))
    }

    /// The profile that tells other programs. None for sRGB, which is what they expect without one.
    pub fn icc(self) -> Option<Vec<u8>> {
        /// For white in the light D65, as all but ProPhoto have it.
        const TO_D50: [f32; 9] =
            [1.047_88, 0.022_92, -0.050_22, 0.029_59, 0.990_48, -0.017_07, -0.009_25, 0.015_08, 0.751_68];
        const SAME: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        const D50: [f32; 3] = [0.964_2, 1.0, 0.824_9];
        let numbers = |kind: &[u8; 4], all: &[f32]| {
            let mut tag = [&kind[..], &[0; 4]].concat();
            all.iter().for_each(|v| tag.extend(((v * 65536.0).round() as i32).to_be_bytes()));
            tag
        };
        let formula = |kind: u8, all: &[f32]| {
            let mut tag = numbers(b"para", all);
            tag.splice(8..8, [0, kind, 0, 0]);
            tag
        };
        let (colors, tone) = match self {
            Self::Srgb => return None,
            Self::P3 => (P3, formula(3, &[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045])),
            Self::Adobe => (ADOBE, formula(0, &[ADOBE_POWER])),
            Self::ProPhoto => (PROPHOTO, formula(0, &[PROPHOTO_POWER])),
        };
        let text = |text: &str| {
            let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let mut tag = b"mluc\0\0\0\0\0\0\0\x01\0\0\0\x0cenUS".to_vec();
            tag.extend((text.len() as u32).to_be_bytes());
            tag.extend(28u32.to_be_bytes());
            tag.extend(text);
            tag
        };
        let color = |i: usize| numbers(b"XYZ ", &colors.map(|row| row[i]));
        let tags: [(&[u8; 4], Vec<u8>); 10] = [
            (b"desc", text(match self {
                Self::Adobe => "Compatible with Adobe RGB (1998)",
                Self::ProPhoto => "Compatible with ProPhoto RGB",
                _ => self.name(),
            })),
            (b"cprt", text("Public domain")),
            (b"wtpt", numbers(b"XYZ ", &D50)),
            (b"chad", numbers(b"sf32", if self == Self::ProPhoto { &SAME } else { &TO_D50 })),
            (b"rXYZ", color(0)),
            (b"gXYZ", color(1)),
            (b"bXYZ", color(2)),
            (b"rTRC", tone.clone()),
            (b"gTRC", tone.clone()),
            (b"bTRC", tone),
        ];
        let mut list = (tags.len() as u32).to_be_bytes().to_vec();
        let start = 128 + 4 + tags.len() * 12;
        let mut data = Vec::new();
        for (name, tag) in &tags {
            list.extend(*name);
            list.extend(((start + data.len()) as u32).to_be_bytes());
            list.extend((tag.len() as u32).to_be_bytes());
            data.extend(tag);
            data.resize(data.len().next_multiple_of(4), 0);
        }
        let mut head = [0; 128];
        head[..4].copy_from_slice(&((start + data.len()) as u32).to_be_bytes());
        head[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
        head[12..24].copy_from_slice(b"mntrRGB XYZ ");
        for (i, v) in [2026u16, 1, 1].into_iter().enumerate() {
            head[24 + i * 2..26 + i * 2].copy_from_slice(&v.to_be_bytes());
        }
        head[36..40].copy_from_slice(b"acsp");
        head[68..80].copy_from_slice(&numbers(b"XYZ ", &D50)[8..]);
        Some([&head[..], &list, &data].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_say_what_the_shader_does() {
        assert!(Space::Srgb.icc().is_none() && Space::Srgb.display().is_none());
        for space in [Space::P3, Space::Adobe, Space::ProPhoto] {
            let icc = space.icc().unwrap();
            assert_eq!(u32::from_be_bytes(icc[..4].try_into().unwrap()) as usize, icc.len());
            // The reader for monitors understands it, and comes to the same numbers.
            let (read, own) = (Display::from_icc(&icc).unwrap(), space.display().unwrap());
            for rgb in [[1.0, 0.0, 0.0], [0.2, 0.7, 0.4], [0.5; 3], [0.9, 0.8, 0.1], [1.0; 3], [0.0; 3]] {
                let (a, b) = (read.show(rgb), own.show(rgb));
                assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.004), "{space:?} {rgb:?} {a:?} {b:?}");
            }
        }
        // Known values of pure sRGB red.
        let red = Space::P3.display().unwrap().show([1.0, 0.0, 0.0]).map(|v| (v * 255.0).round());
        assert_eq!(red, [234.0, 51.0, 35.0]);
        let red = Space::Adobe.display().unwrap().show([1.0, 0.0, 0.0]).map(|v| (v * 255.0).round());
        assert_eq!(red, [219.0, 0.0, 0.0]);
        // Dark tones are exact, not on a line between points of a curve.
        let dark = Space::Adobe.display().unwrap().show([0.01; 3])[0];
        assert!((dark - encode_power(0.01)).abs() < 1e-4, "{dark}");
    }

    fn encode_power(v: f32) -> f32 {
        decode(v).powf(256.0 / 563.0)
    }
}
