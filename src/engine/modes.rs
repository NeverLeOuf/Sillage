//! Choisit les réglages à la place du joueur, d'après la carte, l'écran et la connexion.

use super::api::*;
use crate::bits::Codec;

/// Ce que l'on sait du PC.
#[derive(Clone, Debug, PartialEq)]
pub struct Pc {
    /// Formats encodés par la carte, du meilleur au plus compatible.
    pub codecs: Vec<Codec>,
    /// Hauteur de la source, ou de l'écran tant que rien n'est choisi.
    pub height: u32,
    /// Débit d'envoi mesuré, en kbit/s.
    pub upload: Option<u32>,
}

/// Format, qualité, hauteur et cadence d'un mode. `None` : ce mode ne décide rien.
fn choice(mode: Mode, pc: &Pc) -> Option<(Codec, Quality, u32, u32)> {
    // À qualité égale, le format le plus récent écrit moins sur le disque, sans coûter plus au jeu.
    let codec = pc.codecs.first().copied().unwrap_or(Codec::H264);
    let (quality, max) = match mode {
        // Le coût de la copie et de l'encodage suit le nombre de pixels.
        Mode::Competitive => (Quality::Medium, 1080),
        Mode::Balanced => (Quality::High, 1440),
        Mode::Quality => (Quality::VeryHigh, 2160),
        Mode::Custom => return None,
    };
    // Au-delà de 60 images/s, YouTube et les logiciels de montage n'en font rien, et tout coûte le double.
    Some((codec, quality, pc.height.min(max), 60))
}

/// Applique le mode de `new`, ou passe en `Custom` si un réglage d'image vient d'être changé à la main.
pub fn apply(old: Option<&Settings>, new: &mut Settings, pc: &Pc) {
    let image = |s: &Settings| (s.codec, s.quality, s.max_height, s.fps);
    if old.is_some_and(|o| o.mode == new.mode && image(o) != image(new)) {
        new.mode = Mode::Custom;
    }
    if let Some((codec, quality, height, fps)) = choice(new.mode, pc) {
        (new.codec, new.quality, new.fps) = (codec, quality, fps);
        // Pas de limite quand la source est déjà assez petite : une autre source peut suivre.
        new.max_height = (height < pc.height).then_some(height);
    }
}

pub fn list(pc: &Pc) -> Vec<ModeInfo> {
    let info = |mode| {
        let (codec, quality, height, fps) = choice(mode, pc)?;
        Some(ModeInfo { mode, codec, height, fps, mb_per_hour: weight(codec, quality, height, fps) })
    };
    Mode::ALL.into_iter().filter_map(info).collect()
}

/// Mo par heure, à la louche : à qualité constante, le débit dépend du jeu.
fn weight(codec: Codec, quality: Quality, height: u32, fps: u32) -> u32 {
    let mbps = match quality {
        Quality::Low => 10.0,
        Quality::Medium => 20.0,
        Quality::High | Quality::Custom => 35.0,
        Quality::VeryHigh => 60.0,
    };
    let codec = if codec == Codec::H264 { 1.4 } else { 1.0 };
    // Une image deux fois plus grande a moins de détails par pixel.
    let size = (height as f64 / 1080.0).powf(1.5);
    let rate = (fps as f64 / 60.0).powf(0.6);
    (mbps * codec * size * rate * 3600.0 / 8.0) as u32
}

/// Part du débit d'envoi laissée au stream : le jeu et Discord ont besoin du reste.
const SHARE: f64 = 0.7;

/// Taille, cadence et débit du stream.
pub fn stream(s: &Settings, pc: &Pc) -> StreamPlan {
    let height = pc.height.min(s.max_height.unwrap_or(u32::MAX));
    let best = pc.codecs.first().copied().unwrap_or(Codec::H264);
    // Twitch et Kick n'acceptent que le H.264 pour tout le monde ; YouTube prend aussi HEVC et AV1.
    let codec = if s.service == Service::YouTube { best } else { Codec::H264 };
    // Les services refusent ou ralentissent plus de 60 images/s.
    let fps = s.fps.min(60);
    if !s.stream_auto {
        let codec = if s.service == Service::YouTube { s.codec } else { codec };
        return StreamPlan { codec, height, fps, kbps: s.stream_kbps };
    }
    // (hauteur, débit minimal pour une image nette en jeu, débit utile), à 60 images/s.
    let steps: &[(u32, u32, u32)] = match (s.service, codec) {
        (Service::YouTube, Codec::H264) => &[(2160, 35_000, 45_000), (1440, 16_000, 24_000), (1080, 7_000, 12_000), (720, 3_500, 7_000)],
        (Service::YouTube, _) => &[(2160, 25_000, 35_000), (1440, 12_000, 18_000), (1080, 5_500, 10_000), (720, 2_800, 5_000)],
        (Service::Kick, _) => &[(1080, 5_500, 8_000), (720, 3_000, 4_500)],
        _ => &[(1080, 5_000, 6_000), (720, 3_000, 4_500)],
    };
    let budget = pc.upload.map_or(u32::MAX, |k| (k as f64 * SHARE) as u32);
    for &(h, min, max) in steps {
        // Une source plus petite que ce palier n'a pas à être agrandie.
        if h <= height.max(720) && budget >= min {
            return StreamPlan { codec, height: h.min(height), fps, kbps: budget.min(max) };
        }
    }
    // Connexion lente : mieux vaut une petite image fluide qu'un stream qui coupe.
    let (h, min) = if budget >= 1_800 { (720, 1_800) } else { (480, 600) };
    StreamPlan { codec, height: h.min(height), fps: fps.min(30), kbps: budget.clamp(min, 3_000) }
}
