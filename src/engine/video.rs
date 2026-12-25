//! Réglages d'encodage et petites images, communs aux deux systèmes.

use super::api::Thumbnail;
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
    pub fps: u32,
}

#[derive(Clone, Debug)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub max_fps: Option<f64>,
    pub direct: bool,
}

/// Réduit une image RGBA à 640 pixels de large au plus, en moyennant les pixels.
pub fn shrink(data: &[u8], w: usize, h: usize, stride: usize) -> Thumbnail {
    let tw = w.min(640);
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
