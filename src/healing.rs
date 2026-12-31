//! Replaces spots of a photo on the graphics card, and brings back what was there.
//!
//! The photo itself is changed, because everything else reads it: sharpening, noise reduction and
//! masks. What was under a spot is kept in memory, which is little compared with the photo.

use std::collections::HashSet;

use anyhow::Result;
use eframe::wgpu;
use half::f16;
use rayon::prelude::*;

use crate::{
    gpu::{Gpu, PICTURE_FORMAT},
    heal::{Area, Placed, Plan, Spot, Spots},
    inpaint::{Piece, Pixel},
    look::{decode, encode},
    raw::{ColorParams, Flips},
};

/// What a photo shows now.
#[derive(Clone, Default)]
pub struct Healed {
    pub spots: Spots,
    /// For each spot how far away it copies from, if that is a single place.
    pub sources: Vec<Option<[f32; 2]>>,
    /// How many of them found nothing to copy.
    pub failed: usize,
    /// Counts how often the pixels of the photo were changed.
    pub changes: u64,
}

pub struct Healing {
    /// The photo, and the same without noise. They always get the same spots.
    textures: Vec<wgpu::Texture>,
    color: ColorParams,
    flips: Flips,
    done: Vec<Done>,
}

struct Done {
    spot: Spot,
    /// Nothing if the spot isn't on the photo.
    place: Option<Place>,
}

struct Place {
    writes: Area,
    reads: Area,
    /// Nothing if there was nothing to copy.
    plan: Option<Plan>,
    /// What was there before, for each texture.
    before: Vec<Vec<u8>>,
}

impl Healing {
    pub fn new(texture: wgpu::Texture, color: ColorParams, flips: Flips) -> Self {
        Self { textures: vec![texture], color, flips, done: Vec::new() }
    }

    fn size(&self) -> [u32; 2] {
        [self.textures[0].width(), self.textures[0].height()]
    }

    pub fn healed(&self) -> Healed {
        let plan = |done: &Done| done.place.as_ref().map(|place| place.plan.is_some());
        Healed {
            spots: Spots::new(self.done.iter().map(|done| done.spot.clone()).collect()),
            sources: self
                .done
                .iter()
                .map(|done| done.place.as_ref()?.plan.as_ref()?.source(self.size(), self.flips))
                .collect(),
            failed: self.done.iter().filter(|done| plan(done) == Some(false)).count(),
            changes: 0,
        }
    }

    /// Another version of the same photo. It gets the spots that are done already.
    pub fn add(&mut self, gpu: &Gpu, texture: wgpu::Texture) -> Result<()> {
        // At most one, in case an earlier one was made for nothing.
        self.textures.truncate(1);
        for place in self.done.iter_mut().filter_map(|done| done.place.as_mut()) {
            place.before.truncate(1);
            if let Some(plan) = &place.plan {
                place.before.push(replace(gpu, &texture, self.color.wb, plan, place.writes, place.reads)?);
            }
        }
        if !self.done.is_empty() {
            gpu.fill_mips(&texture);
        }
        self.textures.push(texture);
        Ok(())
    }

    /// A copy of the version without noise, as it was before all spots. `None` if there is no such version.
    pub fn clean_copy(&self, gpu: &Gpu) -> Result<Option<wgpu::Texture>> {
        let Some(texture) = self.textures.get(1) else { return Ok(None) };
        let copy = gpu.texture(texture.width(), texture.height(), texture.format())?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let size = wgpu::Extent3d { width: texture.width(), height: texture.height(), depth_or_array_layers: 1 };
        encoder.copy_texture_to_texture(texture.as_image_copy(), copy.as_image_copy(), size);
        gpu.queue.submit([encoder.finish()]);
        // The last one first, because they can overlap.
        for place in self.done.iter().rev().filter_map(|done| done.place.as_ref()) {
            if let Some(before) = place.before.get(1) {
                write(gpu, &copy, place.writes, before);
            }
        }
        gpu.fill_mips(&copy);
        Ok(Some(copy))
    }

    /// Changes the photo so that it has these spots. Leaves those alone that stay the same and have
    /// nothing to do with the others. The result is the same as doing all of them from the start.
    pub fn update(&mut self, gpu: &Gpu, wanted: &Spots) -> Result<()> {
        // Which of the old ones are still there, in the same order.
        let mut kept = Vec::new();
        let mut next = 0;
        for spot in wanted.iter() {
            let found = self.done[next..].iter().position(|done| done.spot == *spot);
            kept.push(found.map(|i| next + i));
            next = found.map_or(next, |i| next + i + 1);
        }
        let places: Vec<Option<Placed>> =
            wanted.iter().map(|spot| Placed::new(spot, self.size(), self.flips)).collect();

        // From first to last: what changes, and what that depends on.
        let (mut writes, mut reads): (Vec<Area>, Vec<Area>) = (Vec::new(), Vec::new());
        let mut redo = HashSet::new();
        let mut old = 0;
        for (i, kept) in kept.iter_mut().enumerate() {
            let until = kept.unwrap_or(old);
            writes.extend(self.done[old..until].iter().filter_map(|done| Some(done.place.as_ref()?.writes)));
            old = until + usize::from(kept.is_some());
            let Some(place) = &places[i] else { continue };
            let is_affected = writes.iter().any(|area| area.touches(&place.reads))
                || reads.iter().any(|area| area.touches(&place.writes));
            if kept.is_none() || is_affected {
                *kept = None;
                redo.insert(i);
                writes.push(place.writes);
                reads.push(place.reads);
            }
        }

        let still: HashSet<usize> = kept.iter().flatten().copied().collect();
        let mut done: Vec<Option<Done>> = std::mem::take(&mut self.done).into_iter().map(Some).collect();
        for (i, old) in done.iter_mut().enumerate().rev().filter(|(i, _)| !still.contains(i)) {
            let Some(Done { place: Some(place), .. }) = old.take() else { continue };
            debug_assert!(!still.contains(&i));
            for (texture, before) in self.textures.iter().zip(&place.before) {
                write(gpu, texture, place.writes, before);
            }
        }
        let mut result = Ok(());
        for ((i, spot), place) in wanted.iter().enumerate().zip(places) {
            if let Some(old) = kept[i].and_then(|i| done[i].take()) {
                self.done.push(old);
                continue;
            }
            if result.is_err() {
                continue; // the rest can still be put in order
            }
            let place = place.map(|place| self.replace_all(gpu, &place)).transpose();
            match place {
                Ok(place) => self.done.push(Done { spot: spot.clone(), place }),
                Err(e) => result = Err(e),
            }
        }
        self.textures.iter().for_each(|texture| gpu.fill_mips(texture));
        result
    }

    fn replace_all(&self, gpu: &Gpu, placed: &Placed) -> Result<Place> {
        let (writes, reads) = (placed.writes, placed.reads);
        let mut place = Place { writes, reads, plan: None, before: Vec::new() };
        let plan = placed.plan(&piece(gpu, &self.textures[0], self.color.wb, reads)?, shown(&self.color));
        if let Some(plan) = plan {
            for texture in &self.textures {
                place.before.push(replace(gpu, texture, self.color.wb, &plan, writes, reads)?);
            }
            place.plan = Some(plan);
        }
        Ok(place)
    }
}

/// Carries out a plan. Returns what was there before.
fn replace(
    gpu: &Gpu,
    texture: &wgpu::Texture,
    wb: [f32; 4],
    plan: &Plan,
    writes: Area,
    reads: Area,
) -> Result<Vec<u8>> {
    let pixels = plan.apply(&piece(gpu, texture, wb, reads)?);
    let before = read(gpu, texture, writes)?;
    // Pixels that stay the same must not be rounded.
    let mut after = before.clone();
    let size = before.len() / pixels.len();
    after.par_chunks_mut(size).zip(&pixels).for_each(|(bytes, px)| pack(bytes, *px, wb));
    let same = plan.untouched();
    for (i, _) in same.iter().enumerate().filter(|(_, same)| **same) {
        after[i * size..(i + 1) * size].copy_from_slice(&before[i * size..(i + 1) * size]);
    }
    write(gpu, texture, writes, &after);
    Ok(before)
}

/// Work is done in square roots of white balanced colors: differences look about as large as they
/// are, and noise is equally strong everywhere. The shader does the same (`stable`).
const DARK: f32 = 0.004;

pub(crate) fn piece(gpu: &Gpu, texture: &wgpu::Texture, wb: [f32; 4], area: Area) -> Result<Piece> {
    let bytes = read(gpu, texture, area)?;
    let root = |v: f32, c: usize| (v * wb[c] + DARK).max(0.0).sqrt();
    let pixels = if texture.format() == PICTURE_FORMAT {
        let linear: Vec<f32> = (0..=255).map(|v| root(decode(v as f32 / 255.0), 0)).collect();
        let pixel = |px: &[u8]| [linear[px[0] as usize], linear[px[1] as usize], linear[px[2] as usize], 0.0];
        bytes.par_chunks(4).map(pixel).collect()
    } else {
        let pixel = |px: &[u8]| std::array::from_fn(|c| root(f16::from_le_bytes([px[c * 2], px[c * 2 + 1]]).to_f32(), c));
        bytes.par_chunks(8).map(pixel).collect()
    };
    Ok(Piece { width: area.width() as usize, height: area.height() as usize, pixels })
}

/// Colors of a [`Piece`] roughly as the photo shows them without any settings, also as square roots. Nothing here may
/// depend on settings or on what is on the computer, and none of it may change, or spots would. So it doesn't ask
/// `look.rs`. A fourth color of a sensor is left out.
pub(crate) fn shown(color: &ColorParams) -> impl Fn([f32; 3]) -> [f32; 3] + Sync + use<> {
    /// How much brighter than the sensor saw it a photo is shown, and what its file usually asks for, in stops.
    const GAIN: f32 = 2.05;
    const USUAL: f32 = 0.35;
    let gain = match color.scene_linear {
        true => GAIN * (color.headroom + color.baseline.map_or(0.0, |stops| stops - USUAL)).exp2(),
        false => 1.0,
    };
    let from_camera = color.cam_to_srgb;
    move |px| {
        // What is clipped in one color would get a tint.
        let light = px.map(|v| (v * v - DARK).min(1.0));
        from_camera.map(|row| {
            let v = (0..3).map(|c| row[c] * light[c]).sum::<f32>() * gain;
            (v.clamp(0.0, 1.0) + DARK).sqrt()
        })
    }
}

/// The opposite of [`piece`], for one pixel.
fn pack(bytes: &mut [u8], px: Pixel, wb: [f32; 4]) {
    let linear = |c: usize| (px[c].max(0.0) * px[c].max(0.0) - DARK) / wb[c];
    if bytes.len() == 4 {
        for (c, byte) in bytes.iter_mut().enumerate().take(3) {
            *byte = (encode(linear(c).clamp(0.0, 1.0)) * 255.0).round() as u8;
        }
    } else {
        for (c, two) in bytes.chunks_exact_mut(2).enumerate() {
            if wb[c] > 0.0 {
                two.copy_from_slice(&f16::from_f32(linear(c)).to_le_bytes());
            }
        }
    }
}

fn read(gpu: &Gpu, texture: &wgpu::Texture, area: Area) -> Result<Vec<u8>> {
    let pixel = texture.format().block_copy_size(None).unwrap_or(4);
    let tight = area.width() * pixel;
    let row = tight.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("spot"),
        size: u64::from(row) * u64::from(area.height()),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let layout = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(row),
        rows_per_image: None,
    };
    encoder.copy_texture_to_buffer(
        corner(texture, area),
        wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
        extent(area),
    );
    gpu.queue.submit([encoder.finish()]);
    let mut bytes = gpu.read(&buffer)?;
    if row != tight {
        for y in 1..area.height() as usize {
            let from = y * row as usize;
            bytes.copy_within(from..from + tight as usize, y * tight as usize);
        }
        bytes.truncate(tight as usize * area.height() as usize);
    }
    Ok(bytes)
}

fn write(gpu: &Gpu, texture: &wgpu::Texture, area: Area, bytes: &[u8]) {
    let layout = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(bytes.len() as u32 / area.height()),
        rows_per_image: None,
    };
    gpu.queue.write_texture(corner(texture, area), bytes, layout, extent(area));
}

fn corner(texture: &wgpu::Texture, area: Area) -> wgpu::TexelCopyTextureInfo<'_> {
    wgpu::TexelCopyTextureInfo {
        texture,
        mip_level: 0,
        origin: wgpu::Origin3d { x: area.left, y: area.top, z: 0 },
        aspect: wgpu::TextureAspect::All,
    }
}

fn extent(area: Area) -> wgpu::Extent3d {
    wgpu::Extent3d { width: area.width(), height: area.height(), depth_or_array_layers: 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_colors_are_further_apart_than_those_of_the_camera() {
        let cam_to_srgb = [[1.8, -0.7, -0.1, 0.0], [-0.2, 1.6, -0.4, 0.0], [0.0, -0.6, 1.6, 0.0]];
        let raw = ColorParams { cam_to_srgb, scene_linear: true, ..ColorParams::PICTURE };
        let root = |light: [f32; 3]| light.map(|v| (v + DARK).sqrt());
        let far = |a: [f32; 3], b: [f32; 3]| (0..3).map(|c| (a[c] - b[c]).powi(2)).sum::<f32>().sqrt();
        let (brick, slate) = (root([0.14, 0.10, 0.09]), root([0.11, 0.11, 0.11]));
        assert!(far(shown(&raw)(brick), shown(&raw)(slate)) > 2.0 * far(brick, slate));
        // Whatever is clipped is the same white, and pictures stay as they are.
        assert!(far(shown(&raw)(root([1.0, 3.0, 2.0])), root([1.0; 3])) < 1e-3);
        assert!(far(shown(&ColorParams::PICTURE)(brick), brick) < 1e-3);
    }
}
