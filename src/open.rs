//! Everything it takes to get from a raw file to a photo on the graphics card, as far as possible at
//! the same time.

use std::{path::Path, sync::Arc, thread};

use anyhow::{Context, Result};

use crate::{
    embedded,
    gpu::{Gpu, GpuImage},
    raw::{Negative, RawFile},
};

/// Shows the camera's picture until the photo is there, which takes a few hundredths of a second. The large one
/// that many cameras put into the file would take nearly as long as the photo, so it is only for files
/// without a smaller one.
pub fn preview(gpu: &Gpu, path: &Path, file: &RawFile, show: impl Fn(GpuImage)) {
    let small = embedded::small(path).map(|picture| (picture, file.flips()));
    if let Some((picture, flips)) = small.or_else(|| file.stored_preview())
        && let Ok(image) = gpu.upload_preview(picture, flips)
    {
        show(image);
    }
}

/// The best picture that the camera put into the file, for raws that can't be developed: it is all there is to see.
pub fn large_preview(gpu: &Gpu, path: &Path) -> Result<GpuImage> {
    let (picture, flips) = RawFile::open(path)?.stored_preview().context("There is no picture in this file")?;
    gpu.upload_preview(picture, flips)
}

/// Takes a fraction of a second. `None` as soon as it isn't `wanted` anymore.
pub fn develop(gpu: &Gpu, path: &Path, wanted: &(dyn Fn() -> bool + Sync)) -> Result<Option<(Negative, GpuImage)>> {
    thread::scope(|scope| {
        let lenses = scope.spawn(|| {
            let lenses = RawFile::open(path).map(|file| file.lenses()).unwrap_or_default();
            lenses.matching(); // so that nobody has to look for it later
            lenses
        });
        let negative = Negative::new(RawFile::open(path)?.decode()?)?;
        if !wanted() {
            return Ok(None);
        }
        let sensor = &negative;
        let (image, lenses) = thread::scope(|scope| {
            let lenses = scope.spawn(move || lenses.join().unwrap_or_default().measured(sensor));
            (gpu.upload_raw(sensor), lenses.join())
        });
        let mut image = image?;
        image.lenses = Arc::new(lenses.unwrap_or_default());
        Ok(Some((negative, image)))
    })
}
