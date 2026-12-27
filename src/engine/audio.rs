//! Mélange des sources son et encodage AAC. Tout est en 48 kHz stéréo, en virgule flottante.
//!
//! Le temps vient de l'horloge du système : chaque bloc sorti porte la date de son premier
//! échantillon, ce qui garde le son calé sur l'image même si une source s'arrête ou dérive.

use super::api::{AudioTrack, Track};
use super::platform::aac::Aac;
use nnnoiseless::DenoiseState;
use std::collections::VecDeque;
use std::sync::Arc;

/// Reçoit la piste, la date du premier échantillon et des échantillons stéréo entrelacés.
pub type Sink = Arc<dyn Fn(Track, i64, &[f32]) + Send + Sync>;

pub const RATE: i64 = 48_000;
pub const BLOCK: usize = 1024;
/// Temps laissé aux sources pour livrer leurs échantillons.
const LATENCY: i64 = RATE * 120 / 1000;
/// Après la touche « parler » relâchée : le son en attente, puis la fin du dernier mot.
pub const MIC_TAIL: i64 = 270_000_000;
/// Écart mesuré au-delà duquel une source est recalée d'un coup.
const SLIP: i64 = RATE * 30 / 1000;
/// Écart au-delà duquel la source s'est vraiment interrompue. En dessous, c'est une livraison en retard.
const JUMP: i64 = RATE * 100 / 1000;
/// Durée d'une mesure de l'écart.
const WINDOW: i64 = RATE;

/// Ce qu'il faut écouter. Mêmes sens que dans les réglages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listen {
    pub mic: Option<String>,
    pub voice: Option<String>,
}

const FRAME: usize = DenoiseState::FRAME_SIZE;

/// Réduction du bruit du micro (RNNoise). Rend le son avec [`Denoiser::DELAY`] échantillons de retard.
struct Denoiser {
    state: Box<DenoiseState<'static>>,
    input: Vec<f32>,
    output: VecDeque<f32>,
}

impl Denoiser {
    /// Une trame pour le calcul, une autre parce que nos blocs ne sont pas des multiples de 480.
    const DELAY: i64 = 2 * FRAME as i64;

    fn new() -> Denoiser {
        Denoiser { state: DenoiseState::new(), input: Vec::with_capacity(2 * BLOCK), output: vec![0.0; FRAME].into() }
    }

    fn run(&mut self, block: &mut [[f32; 2]; BLOCK]) {
        // RNNoise travaille en mono, avec des valeurs à l'échelle des entiers 16 bits.
        self.input.extend(block.iter().map(|s| (s[0] + s[1]) * 0.5 * 32768.0));
        let mut clean = [0.0; FRAME];
        while self.input.len() >= FRAME {
            self.state.process_frame(&mut clean, &self.input[..FRAME]);
            self.input.drain(..FRAME);
            self.output.extend(clean.iter().map(|v| v / 32768.0));
        }
        for s in block {
            *s = [self.output.pop_front().unwrap_or(0.0); 2];
        }
    }
}

/// Un bloc AAC prêt à être écrit.
#[derive(Clone)]
pub struct Block {
    /// 0 : mélange ; ensuite, les pistes séparées dans l'ordre.
    pub track: usize,
    pub pts: i64,
    pub data: Arc<[u8]>,
}

/// Échantillons d'une source, ramenés à l'horloge du système.
///
/// Une carte son n'avance jamais exactement comme cette horloge : au bout d'une heure, l'écart se compte en
/// centaines de millisecondes. Au lieu de couper ou d'ajouter du son de temps en temps, ce qui claque, on
/// étire la source en continu de quelques millionièmes, ce qui ne s'entend pas.
#[derive(Default)]
struct Ring {
    /// Position, en échantillons, du premier élément.
    start: i64,
    data: VecDeque<[f32; 2]>,
    /// Les trois derniers échantillons reçus, pour l'interpolation.
    past: [[f32; 2]; 3],
    /// Avancée entre deux échantillons reçus, de 0 à 1.
    phase: f64,
    /// Échantillons reçus pour chaque échantillon rendu, moins un.
    speed: f64,
    /// Part de `speed` qui compense la dérive constante de la carte.
    drift: f64,
    /// Plus petit retard vu depuis `since` : la livraison peut traîner, jamais arriver en avance.
    low: Option<i64>,
    since: i64,
    /// Faux tant que la première mesure n'a pas donné la vraie position de la source.
    placed: bool,
}

impl Ring {
    fn push(&mut self, at: i64, samples: &[f32]) {
        let end = self.start + self.data.len() as i64;
        let late = at - end;
        if self.data.is_empty() || late.abs() > JUMP {
            // Début, ou vraie coupure de la source.
            if self.data.is_empty() {
                self.start = at;
            } else {
                self.shift(late);
            }
            (self.phase, self.speed, self.low, self.since, self.placed) = (0.0, self.drift, None, at, false);
        } else {
            self.low = Some(self.low.map_or(late, |l| l.min(late)));
            if at - self.since >= if self.placed { WINDOW } else { WINDOW / 4 } {
                self.steer(at);
            }
        }
        for s in samples.as_chunks::<2>().0.iter() {
            self.add([s[0], s[1]]);
        }
        while self.data.len() as i64 > 2 * RATE {
            self.data.pop_front();
            self.start += 1;
        }
    }

    /// Une fois par seconde, corrige la vitesse d'après le retard mesuré.
    fn steer(&mut self, at: i64) {
        let Some(late) = self.low.take() else { return };
        self.since = at;
        if late.abs() > if self.placed { SLIP } else { RATE / 1000 } {
            // Trop loin pour être rattrapé en douceur.
            self.shift(late);
        } else {
            // En retard, il faut rendre plus d'échantillons qu'on en reçoit, donc avancer moins vite.
            self.drift = (self.drift - late as f64 * 3e-3 / RATE as f64).clamp(-1e-3, 1e-3);
            self.speed = (self.drift - late as f64 * 0.1 / RATE as f64).clamp(-3e-3, 3e-3);
        }
        self.placed = true;
    }

    /// Ajoute du silence, ou retire les derniers échantillons.
    fn shift(&mut self, by: i64) {
        if by > 0 {
            self.data.extend(std::iter::repeat_n([0.0; 2], by.min(RATE) as usize));
        } else {
            self.data.truncate((self.data.len() as i64 + by).max(0) as usize);
        }
    }

    fn add(&mut self, s: [f32; 2]) {
        let [a, b, c] = self.past;
        self.past = [b, c, s];
        while self.phase < 1.0 {
            let t = self.phase as f32;
            // Courbe passant par les échantillons (Catmull-Rom). À phase nulle, le son est rendu tel quel.
            self.data.push_back(std::array::from_fn(|i| {
                let (a, b, c, d) = (a[i], b[i], c[i], s[i]);
                b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)))
            }));
            self.phase += 1.0 + self.speed;
        }
        self.phase -= 1.0;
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
    denoiser: Option<Denoiser>,
    /// Le micro s'entend jusqu'à cette date : toujours, jamais, ou un peu après la touche relâchée.
    pub mic_until: i64,
}

impl Mixer {
    /// `now` : horloge monotone, en nanosecondes.
    pub fn new(now: i64, tracks: [AudioTrack; 3]) -> Mixer {
        Mixer { origin: now, next: 0, rings: Default::default(), tracks, levels: [0.0; 3], denoiser: None, mic_until: i64::MAX }
    }

    pub fn denoise(&mut self, on: bool) {
        if on != self.denoiser.is_some() {
            self.denoiser = on.then(Denoiser::new);
        }
    }

    fn index(&self, ns: i64) -> i64 {
        (ns - self.origin) * RATE / 1_000_000_000
    }

    /// Ajoute des échantillons stéréo entrelacés, dont le premier date de `pts`.
    pub fn push(&mut self, track: Track, pts: i64, samples: &[f32]) {
        let at = self.index(pts);
        self.rings[track as usize].push(at, samples);
    }

    /// Temps avant le prochain bloc.
    pub fn wait(&self, now: i64) -> std::time::Duration {
        let left = self.next + BLOCK as i64 + LATENCY - self.index(now);
        std::time::Duration::from_micros((left.max(0) * 1_000_000 / RATE) as u64 + 500)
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
            match self.denoiser.as_mut().filter(|_| i == Track::Mic as usize) {
                // Lu en avance d'autant que le filtre retarde : la voix reste calée sur l'image.
                Some(d) => {
                    self.rings[i].read(self.next + Denoiser::DELAY, &mut out[i + 1]);
                    d.run(&mut out[i + 1]);
                }
                None => self.rings[i].read(self.next, &mut out[i + 1]),
            }
            let open = i != Track::Mic as usize || now < self.mic_until;
            let gain = if t.enabled && open { t.volume } else { 0.0 };
            let mut peak = 0f32;
            let (mix, own) = out.split_at_mut(i + 1);
            for (m, o) in mix[0].iter_mut().zip(own[0].iter_mut()) {
                for (m, o) in m.iter_mut().zip(o) {
                    *o *= gain;
                    *m += *o;
                    peak = peak.max(o.abs());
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
