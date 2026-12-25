//! Mélange des sources son et encodage AAC. Tout est en 48 kHz stéréo, en virgule flottante.
//!
//! Le temps vient de l'horloge du système : chaque bloc sorti porte la date de son premier
//! échantillon, ce qui garde le son calé sur l'image même si une source s'arrête ou dérive.

use super::api::{AudioTrack, Track};
use std::collections::VecDeque;
use std::sync::Arc;

pub const RATE: i64 = 48_000;
pub const BLOCK: usize = 1024;
/// Temps laissé aux sources pour livrer leurs échantillons.
const LATENCY: i64 = RATE * 120 / 1000;
/// Écart au-delà duquel une source est recalée au lieu d'être supposée continue.
const SLIP: i64 = RATE * 30 / 1000;

/// Un bloc AAC prêt à être écrit.
#[derive(Clone)]
pub struct Block {
    /// 0 : mélange ; ensuite, les pistes séparées dans l'ordre.
    pub track: usize,
    pub pts: i64,
    pub data: Arc<[u8]>,
}

#[derive(Default)]
struct Ring {
    /// Position, en échantillons, du premier élément.
    start: i64,
    data: VecDeque<[f32; 2]>,
}

impl Ring {
    fn push(&mut self, at: i64, samples: &[f32]) {
        let end = self.start + self.data.len() as i64;
        if self.data.is_empty() {
            self.start = at;
        } else if at - end > SLIP {
            self.data.extend(std::iter::repeat_n([0.0; 2], (at - end).min(RATE) as usize));
        } else if end - at > SLIP {
            // Source en avance sur l'horloge : on retire le trop-plein.
            let extra = (end - at).min(self.data.len() as i64) as usize;
            self.data.truncate(self.data.len() - extra);
        }
        self.data.extend(samples.chunks_exact(2).map(|s| [s[0], s[1]]));
        while self.data.len() as i64 > 2 * RATE {
            self.data.pop_front();
            self.start += 1;
        }
    }

    fn read(&mut self, at: i64, out: &mut [[f32; 2]; BLOCK]) {
        while self.start < at && self.data.pop_front().is_some() {
            self.start += 1;
        }
        for (i, o) in out.iter_mut().enumerate() {
            *o = if self.start == at + i as i64 {
                match self.data.pop_front() {
                    Some(s) => {
                        self.start += 1;
                        s
                    }
                    None => [0.0; 2],
                }
            } else {
                [0.0; 2]
            };
        }
    }
}

pub struct Mixer {
    origin: i64,
    next: i64,
    rings: [Ring; 3],
    pub tracks: [AudioTrack; 3],
    pub levels: [f32; 3],
}

impl Mixer {
    /// `now` : horloge monotone, en nanosecondes.
    pub fn new(now: i64, tracks: [AudioTrack; 3]) -> Mixer {
        Mixer { origin: now, next: 0, rings: Default::default(), tracks, levels: [0.0; 3] }
    }

    fn index(&self, ns: i64) -> i64 {
        (ns - self.origin) * RATE / 1_000_000_000
    }

    /// Ajoute des échantillons stéréo entrelacés, dont le premier date de `pts`.
    pub fn push(&mut self, track: Track, pts: i64, samples: &[f32]) {
        let at = self.index(pts);
        self.rings[track as usize].push(at, samples);
    }

    /// Rend le prochain bloc s'il est complet : sa date, le mélange, puis chaque piste.
    #[allow(clippy::type_complexity)]
    pub fn pull(&mut self, now: i64) -> Option<(i64, [[[f32; 2]; BLOCK]; 4])> {
        if self.index(now) < self.next + BLOCK as i64 + LATENCY {
            return None;
        }
        let mut out = [[[0.0; 2]; BLOCK]; 4];
        for i in 0..3 {
            let t = self.tracks[i];
            self.rings[i].read(self.next, &mut out[i + 1]);
            let gain = if t.enabled { t.volume } else { 0.0 };
            let mut peak = 0f32;
            for k in 0..BLOCK {
                for c in 0..2 {
                    let v = out[i + 1][k][c] * gain;
                    out[i + 1][k][c] = v;
                    out[0][k][c] += v;
                    peak = peak.max(v.abs());
                }
            }
            // Descente douce, pour un affichage lisible.
            self.levels[i] = peak.min(1.0).max(self.levels[i] * 0.85);
        }
        for s in &mut out[0] {
            *s = s.map(limit);
        }
        let pts = self.origin + self.next * 1_000_000_000 / RATE;
        self.next += BLOCK as i64;
        Some((pts, out))
    }
}

/// Évite la saturation du mélange : rien ne change jusqu'à 0,8, puis le signal s'arrondit vers 1.
fn limit(v: f32) -> f32 {
    let a = v.abs();
    if a <= 0.8 {
        v
    } else {
        (0.8 + 0.2 * ((a - 0.8) / 0.2).tanh()).copysign(v)
    }
}

pub fn to_i16(b: &[[f32; 2]; BLOCK]) -> Vec<i16> {
    b.iter().flatten().map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16).collect()
}

/// Encodeur AAC-LC stéréo.
#[cfg(target_os = "linux")]
pub struct Aac {
    enc: fdk_aac::enc::Encoder,
    /// AudioSpecificConfig, à mettre dans le MP4 et le flux RTMP.
    pub config: Vec<u8>,
    /// Retard propre à l'encodeur, en échantillons.
    pub delay: i64,
}

#[cfg(target_os = "linux")]
impl Aac {
    pub fn new(bits_per_second: u32) -> Result<Aac, String> {
        use fdk_aac::enc::*;
        let enc = Encoder::new(EncoderParams {
            bit_rate: BitRate::Cbr(bits_per_second),
            sample_rate: RATE as u32,
            transport: Transport::Raw,
            channels: ChannelMode::Stereo,
            audio_object_type: AudioObjectType::Mpeg4LowComplexity,
        })
        .map_err(|e| format!("encodeur son : {e}"))?;
        let i = enc.info().map_err(|e| format!("encodeur son : {e}"))?;
        Ok(Aac { config: i.confBuf[..i.confSize as usize].to_vec(), delay: i.nDelay as i64, enc })
    }

    pub fn encode(&mut self, pcm: &[i16]) -> Option<Vec<u8>> {
        let mut out = vec![0; 2048];
        let n = self.enc.encode(pcm, &mut out).ok()?.output_size;
        out.truncate(n);
        (n > 0).then_some(out)
    }
}

/// Encode les pistes demandées et date chaque bloc.
pub struct Tracks {
    /// Indices dans la sortie du mélangeur : 0 pour le mélange, puis 1 + piste.
    which: Vec<usize>,
    encoders: Vec<Aac>,
}

pub const NAMES: [&str; 4] = ["Mélange", "Jeu", "Micro", "Discord"];

impl Tracks {
    pub fn new(audio: &[AudioTrack; 3], separate: bool) -> Result<Tracks, String> {
        let mut which = vec![0];
        let on: Vec<usize> = (0..3).filter(|&i| audio[i].enabled).map(|i| i + 1).collect();
        if separate && on.len() > 1 {
            which.extend(on);
        }
        let encoders = which.iter().map(|_| Aac::new(192_000)).collect::<Result<_, _>>()?;
        Ok(Tracks { which, encoders })
    }

    /// Nom et configuration de chaque piste.
    pub fn describe(&self) -> Vec<(&'static str, Vec<u8>)> {
        self.which.iter().zip(&self.encoders).map(|(&i, e)| (NAMES[i], e.config.clone())).collect()
    }

    pub fn encode(&mut self, pts: i64, mixed: &[[[f32; 2]; BLOCK]; 4]) -> Vec<Block> {
        let (which, encoders) = (&self.which, &mut self.encoders);
        which
            .iter()
            .zip(encoders)
            .enumerate()
            .filter_map(|(track, (&i, e))| {
                let data = e.encode(&to_i16(&mixed[i]))?;
                Some(Block { track, pts: pts - e.delay * 1_000_000_000 / RATE, data: data.into() })
            })
            .collect()
    }
}
