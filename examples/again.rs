//! Finds in other photos what is selected in the first ones, and says how sure it is and how long it took.
//!
//! `cargo run --release --example again -- OUT EXAMPLE=SELECTION... PHOTO...`
//!
//! A selection is a gray picture of any size, white where the thing is. For each photo OUT gets a picture
//! with everything else dark and gray.

use std::{path::Path, time::Instant};

use anyhow::{Context, Result};
use latent::{
    again::{Examples, Eye},
    gpu::Gpu,
    look::Edits,
    open, select,
    select_ai::{EDGE, OBJECT_MASK},
};

fn photo(gpu: &Gpu, path: &Path) -> Result<image::RgbImage> {
    let (_, image) = open::develop(gpu, path, &|| true)?.context("nothing")?;
    let look = Edits::as_recorded();
    let exposure = gpu.proxy(&image)?.tone(&look).exposure;
    gpu.render_small(&image, &Edits { exposure, ..look }, EDGE)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (out, rest) = args.split_first().context("OUT EXAMPLE=SELECTION... PHOTO...")?;
    let (gpu, eye, mut examples) = (Gpu::headless()?, Eye::open()?, Examples::default());
    for (path, selection) in rest.iter().filter_map(|arg| arg.split_once('=')) {
        let selection = image::open(selection)?.to_luma8();
        let size = [selection.width() as usize, selection.height() as usize];
        examples.add(&eye.see(&photo(&gpu, Path::new(path))?)?, selection.as_raw(), size);
    }
    for path in rest.iter().filter(|arg| !arg.contains('=')).map(Path::new) {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut times = vec![Instant::now()];
        let mut photo = photo(&gpu, path)?;
        times.push(Instant::now());
        let sight = eye.see(&photo)?;
        times.push(Instant::now());
        let found = eye.find(&sight, &examples)?;
        times.push(Instant::now());
        let sure = found.as_ref().map(|found| found.sure);
        let weights = found.map(|found| select::refine(&photo, &found.weights, [OBJECT_MASK as u32; 2]));
        times.push(Instant::now());
        for (px, v) in photo.pixels_mut().zip(weights.unwrap_or_default()) {
            let (v, gray) = (f32::from(v) / 255.0, px.0.iter().map(|v| f32::from(*v)).sum::<f32>() / 3.0 * 0.35);
            px.0 = px.0.map(|c| (f32::from(c) * v + gray * (1.0 - v)) as u8);
        }
        image::imageops::thumbnail(&photo, photo.width() / 4, photo.height() / 4).save(Path::new(out).join(format!("{name}.jpg")))?;
        let ms: Vec<u128> = times.windows(2).map(|t| (t[1] - t[0]).as_millis()).collect();
        println!("{name} {} open, see, find, refine: {ms:?} ms", sure.map_or("-".into(), |v| format!("{v:.2}")));
    }
    Ok(())
}
