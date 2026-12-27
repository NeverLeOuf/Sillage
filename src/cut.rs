//! Lit une vidéo de Sillage image par image, et la coupe sans la réencoder.

use crate::bits::{Codec, Sample};
use crate::mp4::Mp4Writer;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom};
use std::path::Path;

struct Track {
    video: Option<Codec>,
    name: &'static str,
    size: (u32, u32),
    /// Configuration de l'encodeur : en-têtes vidéo, ou une seule pour le son.
    config: Vec<Vec<u8>>,
    scale: u32,
    delay_ms: u32,
    /// Position, taille, durée et image clé.
    samples: Vec<(u64, u32, u32, bool)>,
}

fn u32_at(d: &[u8], i: usize) -> u32 {
    d.get(i..i + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn boxes(mut d: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = vec![];
    while d.len() >= 8 {
        let n = u32_at(d, 0) as usize;
        if n < 8 || n > d.len() {
            break;
        }
        out.push((&d[4..8], &d[8..n]));
        d = &d[n..];
    }
    out
}

fn find<'a>(d: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(d, |d, k| boxes(d).into_iter().find(|b| b.0 == &k[..]).map(|b| b.1))
}

/// Unités d'en-tête rangées dans une boîte « avcC » ou « hvcC ».
fn headers(codec: Codec, d: &[u8]) -> Option<Vec<Vec<u8>>> {
    if codec == Codec::Av1 {
        return Some(vec![d.get(4..)?.to_vec()]);
    }
    let mut out = vec![];
    let mut i;
    let mut take = |i: &mut usize| -> Option<()> {
        let n = u16::from_be_bytes([*d.get(*i)?, *d.get(*i + 1)?]) as usize;
        out.push(d.get(*i + 2..*i + 2 + n)?.to_vec());
        *i += 2 + n;
        Some(())
    };
    if codec == Codec::H264 {
        i = 6;
        for _ in 0..d.get(5)? & 31 {
            take(&mut i)?;
        }
        i += 1;
        for _ in 0..*d.get(i - 1)? {
            take(&mut i)?;
        }
    } else {
        i = 23;
        for _ in 0..*d.get(22)? {
            let n = u16::from_be_bytes([*d.get(i + 1)?, *d.get(i + 2)?]);
            i += 3;
            for _ in 0..n {
                take(&mut i)?;
            }
        }
    }
    Some(out)
}

fn track(d: &[u8]) -> Option<Track> {
    let mdia = find(d, &[b"mdia"])?;
    let stbl = find(mdia, &[b"minf", b"stbl"])?;
    let entry = find(stbl, &[b"stsd"])?.get(8..)?;
    let (kind, body) = *boxes(entry).first()?;
    let video = match kind {
        b"avc1" => Some(Codec::H264),
        b"hvc1" => Some(Codec::Hevc),
        b"av01" => Some(Codec::Av1),
        _ => None,
    };
    let hdlr = find(mdia, &[b"hdlr"])?;
    let label = String::from_utf8_lossy(hdlr.get(24..)?).trim_end_matches('\0').to_string();
    let name = crate::engine::audio::NAMES.into_iter().find(|n| *n == label).unwrap_or("Son");
    let config = match video {
        Some(c) => {
            let key = match c {
                Codec::H264 => b"avcC",
                Codec::Hevc => b"hvcC",
                Codec::Av1 => b"av1C",
            };
            headers(c, find(body.get(78..)?, &[key])?)?
        }
        // La configuration AAC est rangée après l'étiquette 5 de la boîte « esds ».
        None => {
            let esds = find(body.get(28..)?, &[b"esds"])?;
            let at = esds.windows(2).skip(20).position(|w| w[0] == 5 && w[1] < 32)? + 20;
            vec![esds.get(at + 2..at + 2 + esds[at + 1] as usize)?.to_vec()]
        }
    };
    let tkhd = find(d, &[b"tkhd"])?;
    let size = (u32_at(tkhd, 76) >> 16, u32_at(tkhd, 80) >> 16);
    let elst = find(d, &[b"edts", b"elst"]);
    let table = |k: &[u8; 4]| find(stbl, &[k]);
    let keys: Vec<u32> = table(b"stss").map(|t| (0..u32_at(t, 4) as usize).map(|i| u32_at(t, 8 + i * 4)).collect()).unwrap_or_default();
    let (sizes, offsets, times) = (table(b"stsz")?, table(b"co64")?, table(b"stts")?);
    let lens = (0..u32_at(times, 4) as usize).flat_map(|i| std::iter::repeat_n(u32_at(times, 12 + i * 8), u32_at(times, 8 + i * 8) as usize));
    let samples = lens
        .take(u32_at(sizes, 8) as usize)
        .enumerate()
        .map(|(i, len)| {
            let at = (u32_at(offsets, 8 + i * 8) as u64) << 32 | u32_at(offsets, 12 + i * 8) as u64;
            (at, u32_at(sizes, 12 + i * 4), len, keys.binary_search(&(i as u32 + 1)).is_ok())
        })
        .collect();
    Some(Track {
        video,
        name,
        size,
        config,
        scale: u32_at(find(mdia, &[b"mdhd"])?, 20),
        delay_ms: elst.map_or(0, |e| u32_at(e, 8)),
        samples,
    })
}

/// Lit la table des matières, à la fin du fichier.
fn moov(f: &mut File) -> Option<Vec<u8>> {
    let end = f.metadata().ok()?.len();
    let mut at = 0u64;
    while at + 8 <= end {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut h = [0u8; 16];
        let got = f.read(&mut h).ok()?;
        let n = match u32_at(&h, 0) {
            1 if got == 16 => (u32_at(&h, 8) as u64) << 32 | u32_at(&h, 12) as u64,
            n => n as u64,
        };
        if &h[4..8] == b"moov" {
            let mut d = vec![0; (n.min(end - at) as usize).checked_sub(8)?];
            f.seek(SeekFrom::Start(at + 8)).ok()?;
            f.read_exact(&mut d).ok()?;
            return Some(d);
        }
        at += n.max(8);
    }
    None
}

/// Une image du fichier.
pub struct Shot {
    /// Début et durée, en secondes.
    pub at: f64,
    pub length: f64,
    /// Le décodeur peut commencer ici.
    pub key: bool,
    offset: u64,
    size: u32,
    /// Durée, en nombre d'images.
    frames: u32,
}

/// Une vidéo de Sillage ouverte en lecture. Les autres MP4 ne sont pas pris en charge.
pub struct Video {
    pub codec: Codec,
    pub size: (u32, u32),
    pub fps: u32,
    pub seconds: f64,
    pub shots: Vec<Shot>,
    headers: Vec<Vec<u8>>,
    sounds: Vec<Track>,
    file: File,
}

impl Video {
    pub fn open(path: &Path) -> Result<Video, String> {
        let bad = "cette vidéo ne vient pas de Sillage ou n'est pas complète";
        let mut file = File::open(path).map_err(|e| format!("vidéo illisible : {e}"))?;
        let head = moov(&mut file).ok_or(bad)?;
        let tracks = boxes(&head).into_iter().filter(|b| b.0 == b"trak").filter_map(|b| track(b.1));
        let (mut video, sounds): (Vec<Track>, Vec<Track>) = tracks.partition(|t| t.video.is_some());
        let v = video.drain(..).next().ok_or(bad)?;
        let codec = v.video.ok_or(bad)?;
        let step = v.samples.iter().map(|s| s.2).min().filter(|s| *s > 0).ok_or(bad)?;
        let scale = v.scale.max(1) as f64;
        let mut t = 0u64;
        let shots = v.samples.iter().map(|&(offset, size, len, key)| {
            let at = t as f64 / scale;
            t += len as u64;
            Shot { at, length: len as f64 / scale, key, offset, size, frames: (len + step / 2) / step }
        });
        let shots = shots.collect();
        Ok(Video { codec, size: v.size, fps: ((v.scale + step / 2) / step).max(1), seconds: t as f64 / scale, shots, headers: v.config, sounds, file })
    }

    /// Débit moyen de l'image.
    pub fn kbps(&self) -> u32 {
        (self.shots.iter().map(|s| s.size as f64).sum::<f64>() * 8.0 / 1000.0 / self.seconds.max(0.1)) as u32
    }

    /// Image clé à partir de laquelle décoder pour montrer l'instant `at`.
    pub fn key_before(&self, at: f64) -> usize {
        self.shots.iter().rposition(|s| s.key && s.at <= at + 0.001).unwrap_or(0)
    }

    /// Première image qui commence à `at` ou après.
    fn end(&self, at: f64) -> usize {
        self.shots.iter().position(|s| s.at >= at).unwrap_or(self.shots.len())
    }

    /// L'image telle qu'un décodeur l'attend : Annex B (H.264, HEVC) ou unité temporelle d'OBU (AV1).
    /// Les images clés portent leurs en-têtes.
    pub fn unit(&mut self, i: usize) -> std::io::Result<Vec<u8>> {
        let d = read(&mut self.file, self.shots[i].offset, self.shots[i].size)?;
        Ok(to_stream(self.codec, &d, if self.shots[i].key { &self.headers } else { &[] }))
    }

    fn sound_date(&self, track: usize, i: usize) -> f64 {
        let a = &self.sounds[track];
        a.delay_ms as f64 / 1000.0 + i as f64 * 1024.0 / a.scale.max(1) as f64
    }

    /// Blocs AAC d'une piste entre deux instants. La première piste mélange toutes les autres.
    pub fn sound(&self, track: usize, from: f64, to: f64) -> std::ops::Range<usize> {
        let n = self.sounds.get(track).map_or(0, |a| a.samples.len());
        let at = |t: f64| (0..n).find(|i| self.sound_date(track, *i) >= t - 0.0005).unwrap_or(n);
        at(from)..at(to)
    }

    /// Configuration AAC d'une piste, pour un décodeur.
    pub fn sound_config(&self, track: usize) -> Option<&[u8]> {
        self.sounds.get(track).map(|a| &a.config[0][..])
    }

    /// Un bloc AAC de 1024 échantillons, et son instant.
    pub fn sound_block(&mut self, track: usize, i: usize) -> std::io::Result<(f64, Vec<u8>)> {
        let b = self.sounds[track].samples[i];
        Ok((self.sound_date(track, i), read(&mut self.file, b.0, b.1)?))
    }

    pub fn sound_bytes(&self, track: usize, blocks: std::ops::Range<usize>) -> u64 {
        self.sounds.get(track).map_or(0, |a| a.samples[blocks].iter().map(|b| b.1 as u64).sum())
    }

    /// Ajoute les pistes son choisies au fichier. À appeler avant la première image.
    pub fn declare_sound<W: std::io::Write + Seek>(&self, w: &mut Mp4Writer<W>, tracks: usize) {
        self.sounds.iter().take(tracks).for_each(|a| w.add_audio(a.name, a.config[0].clone()));
    }

    /// Copie un bloc. `zero` : instant de la première image du nouveau fichier.
    pub fn copy_sound<W: std::io::Write + Seek>(&mut self, w: &mut Mp4Writer<W>, track: usize, i: usize, zero: f64) -> std::io::Result<()> {
        let b = self.sounds[track].samples[i];
        let delay = ((self.sound_date(track, i) - zero).max(0.0) * 1000.0).round() as u32;
        w.push_audio(track, read(&mut self.file, b.0, b.1)?, delay);
        Ok(())
    }
}

fn read(f: &mut File, at: u64, n: u32) -> std::io::Result<Vec<u8>> {
    let mut d = vec![0; n as usize];
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(&mut d)?;
    Ok(d)
}

/// L'inverse de `bits::to_sample`.
pub fn to_stream(codec: Codec, d: &[u8], headers: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len() + 256);
    if codec == Codec::Av1 {
        // Délimiteur temporel. L'en-tête de séquence est déjà dans les images clés.
        out.extend([0x12, 0]);
        out.extend_from_slice(d);
        return out;
    }
    let mut put = |nal: &[u8]| {
        out.extend([0, 0, 0, 1]);
        out.extend_from_slice(nal);
    };
    headers.iter().for_each(|h| put(h));
    let mut rest = d;
    while let Some(nal) = rest.get(4..4 + u32_at(rest, 0) as usize).filter(|n| !n.is_empty()) {
        put(nal);
        rest = &rest[4 + nal.len()..];
    }
    out
}

/// Garde de `start` à `end` secondes, sans réencoder. Le début recule jusqu'à l'image clé précédente (2 s au plus).
pub fn cut(from: &Path, to: &Path, start: f32, end: f32) -> Result<(), String> {
    let mut v = Video::open(from)?;
    let (first, last) = (v.key_before(start.max(0.0) as f64), v.end(end as f64));
    if last <= first {
        return Err("la fin de la coupe doit suivre le début".into());
    }
    let zero = v.shots[first].at;
    let mut run = || -> std::io::Result<()> {
        let out = BufWriter::with_capacity(1 << 20, File::create(to)?);
        let mut w = Mp4Writer::new(out, v.codec, v.size.0, v.size.1, v.fps);
        w.set_headers(v.headers.clone());
        let tracks = v.sounds.len();
        v.declare_sound(&mut w, tracks);
        let mut blocks: Vec<_> = (0..tracks).map(|n| v.sound(n, zero, f64::MAX)).collect();
        for i in first..last {
            let Shot { at, length, key, offset, size, frames } = v.shots[i];
            w.push(Sample { data: read(&mut v.file, offset, size)?, key, headers: vec![], frames })?;
            for (n, b) in blocks.iter_mut().enumerate() {
                while b.start < b.end && v.sound_date(n, b.start) < at + length {
                    v.copy_sound(&mut w, n, b.start, zero)?;
                    b.start += 1;
                }
            }
        }
        w.finish()?.1.into_inner().map_err(|e| e.into_error())?.sync_all()
    };
    run().map_err(|e| {
        let _ = std::fs::remove_file(to);
        format!("coupe impossible : {e}")
    })
}
