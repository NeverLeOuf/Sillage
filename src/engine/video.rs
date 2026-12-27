//! Réglages d'encodage et petites images, communs aux deux systèmes.

use super::api::Thumbnail;
use super::scene::Stage;
use crate::bits::Codec;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rate {
    /// Qualité constante (0 à 51, plus bas = plus fidèle).
    Quality(u32),
    /// Débit constant, en kbit/s, pour le stream.
    Constant(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EncoderSpec {
    pub codec: Codec,
    pub rate: Rate,
    /// Au plus celles de la capture : le surplus est retiré avant l'encodeur.
    pub fps: u32,
    /// Hauteur voulue si elle est plus petite que celle de la capture.
    pub max_height: Option<u32>,
    /// Écart entre deux images clés.
    pub key_seconds: u32,
}

#[derive(Clone, Debug)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    /// Avant réduction.
    pub source_height: u32,
    pub max_fps: Option<f64>,
    pub direct: bool,
}

/// Temps que la carte a passé pour nous, en secondes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuTime {
    /// Circuits de dessin et de calcul, partagés avec le jeu.
    pub draw: f64,
    /// Circuit vidéo.
    pub video: f64,
}

/// Images de l'essai de vitesse : un dégradé et du grain, différents d'une image à l'autre, comme dans un jeu.
pub fn bench_picture(n: u32, w: u32, h: u32) -> Vec<u8> {
    let mut seed = n.wrapping_mul(0x9E37_79B9) | 1;
    let mut d = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let grain = (seed & 15) as u8;
            let block = (((x + n * 8) / 32 + y / 32) % 4 * 40) as u8;
            d.extend([(x * 200 / w) as u8 + grain, (y * 200 / h) as u8 + grain, block + grain, 255]);
        }
    }
    d
}

/// Durée de l'essai de vitesse d'un format.
pub const BENCH: std::time::Duration = std::time::Duration::from_millis(1500);

/// Taille de la vidéo : celle de la source, ou réduite à `max` lignes. Dimensions paires.
pub fn output_size(w: u32, h: u32, max: Option<u32>) -> (u32, u32) {
    match max {
        Some(m) if m < h => (((w * m + h / 2) / h).max(2) & !1, m.max(2) & !1),
        _ => (w & !1, h & !1),
    }
}

/// Cadence maximale de l'aperçu.
pub const PREVIEW_FPS: u32 = 30;

/// Ce que la capture doit produire.
#[derive(Clone, Default)]
pub struct Shape {
    pub fps: u32,
    pub max_height: Option<u32>,
    /// Calques à assembler. `None` : la capture va directement à l'encodeur.
    pub stage: Option<Stage>,
}

/// Écrit une image PNG.
pub fn write_png(path: &std::path::Path, t: &Thumbnail) -> Result<(), String> {
    let r = image::save_buffer_with_format(path, &t.rgba, t.width, t.height, image::ColorType::Rgba8, image::ImageFormat::Png);
    r.map_err(|e| format!("image non écrite : {e}"))
}

/// Taille de l'aperçu : 960 pixels de large au plus, dimensions paires.
pub fn preview_size(w: u32, h: u32) -> (u32, u32) {
    let pw = w.min(960).max(2) & !1;
    (pw, (h * pw / w.max(1)).max(2) & !1)
}

/// Copie une image RGBA en retirant l'espace en fin de ligne.
pub fn copy(data: &[u8], w: usize, h: usize, stride: usize) -> Thumbnail {
    let mut rgba = Vec::with_capacity(w * h * 4);
    (0..h).for_each(|y| rgba.extend_from_slice(&data[y * stride..y * stride + w * 4]));
    Thumbnail { width: w as u32, height: h as u32, rgba }
}

/// Réduit une image RGBA à 640 pixels de large au plus, en moyennant les pixels.
pub fn shrink(data: &[u8], w: usize, h: usize, stride: usize) -> Thumbnail {
    let tw = w.min(640);
    if tw == w {
        return copy(data, w, h, stride);
    }
    let th = (h * tw / w).max(1);
    let mut rgba = Vec::with_capacity(tw * th * 4);
    for y in 0..th {
        let rows = y * h / th..((y + 1) * h / th).max(y * h / th + 1);
        for x in 0..tw {
            let cols = x * w / tw..((x + 1) * w / tw).max(x * w / tw + 1);
            let mut sum = [0u32; 4];
            for r in rows.clone() {
                for c in cols.clone() {
                    let i = r * stride + c * 4;
                    (0..4).for_each(|k| sum[k] += data[i + k] as u32);
                }
            }
            let n = (rows.len() * cols.len()) as u32;
            rgba.extend(sum.map(|v| (v / n) as u8));
        }
    }
    Thumbnail { width: tw as u32, height: th as u32, rgba }
}
