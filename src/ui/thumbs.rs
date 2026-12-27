//! Vignettes des vidéos : une petite image JPEG par vidéo, dans le dossier des réglages.

use crate::engine::api::Thumbnail;
use eframe::egui::ColorImage;
use image::codecs::jpeg::JpegEncoder;
use image::{imageops, ImageFormat, RgbImage};
use std::path::{Path, PathBuf};

fn file(video: &Path) -> Option<PathBuf> {
    let mut name = video.file_name()?.to_os_string();
    name.push(".jpg");
    Some(crate::home().join("vignettes").join(name))
}

/// Une vignette manquante n'est pas grave : la vidéo s'affiche sans image.
pub fn save(video: &Path, t: &Thumbnail) {
    let Some(path) = file(video) else { return };
    let rgb = t.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let Some(full) = RgbImage::from_raw(t.width, t.height, rgb) else { return };
    let height = (t.height * 480 / t.width.max(1)).max(1);
    let small = imageops::resize(&full, 480, height, imageops::FilterType::Triangle);
    let write = || -> Option<()> {
        std::fs::create_dir_all(path.parent()?).ok()?;
        let out = std::io::BufWriter::new(std::fs::File::create(&path).ok()?);
        small.write_with_encoder(JpegEncoder::new_with_quality(out, 82)).ok()
    };
    if write().is_none() {
        crate::log!("vignette non enregistrée : {}", path.display());
    }
}

pub fn exists(video: &Path) -> bool {
    file(video).is_some_and(|f| f.exists())
}

pub fn load(video: &Path) -> Option<ColorImage> {
    let data = std::fs::read(file(video)?).ok()?;
    let i = image::load_from_memory_with_format(&data, ImageFormat::Jpeg).ok()?.to_rgb8();
    Some(ColorImage::from_rgb([i.width() as usize, i.height() as usize], &i))
}

pub fn rename(old: &Path, new: &Path) {
    if let (Some(a), Some(b)) = (file(old), file(new)) {
        let _ = std::fs::rename(a, b);
    }
}

pub fn remove(video: &Path) {
    if let Some(f) = file(video) {
        let _ = std::fs::remove_file(f);
    }
}
