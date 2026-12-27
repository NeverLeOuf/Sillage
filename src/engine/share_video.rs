//! Version légère d'un passage, pour Discord : réencodée par la carte, sous une taille donnée.

use super::platform;
use super::video::{output_size, EncoderSpec, Rate};
use crate::bits::Codec;
use crate::cut::Video;
use crate::mp4::Mp4Writer;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

/// Ce que la carte doit décoder puis réencoder.
pub struct Job {
    pub codec: Codec,
    pub size: (u32, u32),
    /// Linux seulement : le décodeur AMD de Windows s'en passe.
    #[cfg_attr(windows, allow(dead_code))]
    pub fps: u32,
    /// Les images datées d'avant servent au décodeur, mais ne sont pas gardées. En nanosecondes.
    pub from: i64,
    pub spec: EncoderSpec,
}

/// Débit, hauteur et cadence qui tiennent dans la taille.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub kbps: u32,
    pub height: u32,
    pub fps: u32,
}

/// Hauteur, images par seconde, et débit H.264 à partir duquel cette taille reste propre dans un jeu.
const LADDER: [(u32, u32, u32); 6] = [(1080, 60, 5000), (720, 60, 2400), (540, 60, 1500), (480, 30, 750), (360, 30, 350), (240, 30, 0)];

/// `room` : octets disponibles pour l'image.
pub fn plan(seconds: f64, room: f64, height: u32, fps: u32) -> Result<Plan, String> {
    // Au-delà, l'œil ne gagne plus rien et l'envoi dure plus longtemps.
    let kbps = (room * 8.0 / 1000.0 / seconds.max(0.1)).min(12_000.0) as u32;
    if kbps < 150 {
        return Err("ce passage est trop long pour cette taille : raccourcissez-le".into());
    }
    let step = LADDER.iter().find(|l| kbps >= l.2).unwrap_or(&LADDER[5]);
    Ok(Plan { kbps, height: step.0.min(height), fps: step.1.min(fps) })
}

/// Ce que donnerait l'export d'un passage en `max` octets.
pub fn forecast(v: &Video, start: f64, end: f64, max: f64) -> Result<Plan, String> {
    let sound = v.sound(0, start, end);
    // Le reste : tables du MP4, une vingtaine d'octets par image et par bloc de son.
    let fixed = v.sound_bytes(0, sound.clone()) as f64 + sound.len() as f64 * 20.0 + (end - start) * 60.0 * 24.0 + 4000.0;
    let mut p = plan(end - start, max - fixed, v.size.1, v.fps)?;
    // Réencoder avec beaucoup plus de débit que l'original n'ajoute que du poids.
    p.kbps = p.kbps.min((v.kbps() * 2).max(1500));
    Ok(p)
}

/// `max_mb` : millions d'octets. `progress` reçoit l'avancement, de 0 à 1.
pub fn run(from: &Path, to: &Path, start: f32, end: f32, max_mb: u32, progress: impl Fn(f32)) -> Result<(), String> {
    let part = to.with_extension("part");
    let r = attempts(from, &part, start, end, max_mb as f64 * 1e6, progress).and_then(|_| std::fs::rename(&part, to).map_err(io));
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r
}

fn io(e: std::io::Error) -> String {
    format!("export impossible : {e}")
}

fn attempts(from: &Path, to: &Path, start: f32, end: f32, max: f64, progress: impl Fn(f32)) -> Result<(), String> {
    let mut v = Video::open(from)?;
    let (start, end) = (start.max(0.0) as f64, (end as f64).min(v.seconds));
    if end - start < 0.1 {
        return Err("la fin du passage doit suivre le début".into());
    }
    let sound = v.sound(0, start, end);
    let mut share = 0.96;
    for _ in 0..3 {
        let p = forecast(&v, start, end, max * share)?;
        crate::log_line(&format!("export : {p:?}"));
        write(&mut v, to, (start, end), sound.clone(), &p, &progress)?;
        let size = std::fs::metadata(to).map_err(io)?.len() as f64;
        if size <= max {
            return Ok(());
        }
        // L'encodeur a dépassé son débit : on vise plus bas d'autant.
        crate::log_line(&format!("export : {:.1} Mo, trop gros", size / 1e6));
        share *= max / size * 0.95;
    }
    Err("la carte n'a pas réussi à tenir dans cette taille : raccourcissez le passage".into())
}

fn write(v: &mut Video, to: &Path, (start, end): (f64, f64), sound: std::ops::Range<usize>, p: &Plan, progress: &impl Fn(f32)) -> Result<(), String> {
    let (w, h) = output_size(v.size.0, v.size.1, Some(p.height));
    let mut out = Mp4Writer::new(BufWriter::with_capacity(1 << 20, File::create(to).map_err(io)?), Codec::H264, w, h, p.fps);
    v.declare_sound(&mut out, 1);
    let spec = EncoderSpec { codec: Codec::H264, rate: Rate::Constant(p.kbps), fps: p.fps, max_height: Some(p.height), key_seconds: 2 };
    let job = Job { codec: v.codec, size: v.size, fps: v.fps, from: (start * 1e9) as i64, spec };
    let mut shots = v.key_before(start)..v.shots.iter().position(|s| s.at >= end).unwrap_or(v.shots.len());
    let total = ((end - start) * p.fps as f64).max(1.0);
    let (mut sound, mut done, mut broken) = (sound, 0u32, None);
    // Lire et écrire se suivent sur le même fil : chaque emprunt est court.
    let v = std::cell::RefCell::new(v);
    let next = || {
        let i = shots.next()?;
        let mut v = v.borrow_mut();
        let at = (v.shots[i].at * 1e9).round() as i64;
        v.unit(i).ok().map(|d| (at, d))
    };
    let picture = |s| {
        let put = || -> std::io::Result<()> {
            out.push(s)?;
            done += 1;
            let until = start + done as f64 / p.fps as f64;
            let mut v = v.borrow_mut();
            while sound.start < sound.end && v.sound(0, start, until).end > sound.start {
                v.copy_sound(&mut out, 0, sound.start, start)?;
                sound.start += 1;
            }
            Ok(())
        };
        if let Err(e) = put() {
            broken.get_or_insert(e);
        }
        progress((done as f64 / total).min(1.0) as f32);
    };
    platform::video::transcode(&job, next, picture)?;
    if let Some(e) = broken {
        return Err(io(e));
    }
    if done == 0 {
        return Err("aucune image lisible dans ce passage".into());
    }
    let (_, file) = out.finish().map_err(io)?;
    file.into_inner().map_err(|e| io(e.into_error()))?.sync_all().map_err(io)
}
