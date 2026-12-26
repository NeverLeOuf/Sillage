//! Coupe une vidéo de Sillage sans la réencoder : la qualité ne change pas, et c'est immédiat.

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

/// Garde de `start` à `end` secondes. Le début recule jusqu'à l'image clé précédente (2 s au plus).
pub fn cut(from: &Path, to: &Path, start: f32, end: f32) -> Result<(), String> {
    let bad = "cette vidéo ne vient pas de Sillage ou n'est pas complète";
    let io = |e: std::io::Error| format!("coupe impossible : {e}");
    let mut f = File::open(from).map_err(io)?;
    let head = moov(&mut f).ok_or(bad)?;
    let tracks: Vec<Track> = boxes(&head).iter().filter(|b| b.0 == b"trak").filter_map(|b| track(b.1)).collect();
    let v = tracks.iter().find(|t| t.video.is_some()).ok_or(bad)?;
    let step = v.samples.iter().map(|s| s.2).min().filter(|s| *s > 0).ok_or(bad)?;
    let scale = v.scale as f64;

    // Date de chaque image, en unités de la piste.
    let mut t = 0u64;
    let mut dated = vec![];
    for s in &v.samples {
        dated.push((t, s));
        t += s.2 as u64;
    }
    let first = dated.iter().rposition(|(t, s)| s.3 && *t as f64 / scale <= start.max(0.0) as f64 + 0.001).unwrap_or(0);
    let last = dated.iter().position(|(t, _)| *t as f64 / scale >= end as f64).unwrap_or(dated.len());
    if last <= first {
        return Err("la fin de la coupe doit suivre le début".into());
    }
    let zero = dated[first].0 as f64 / scale;
    let stop = dated.get(last).map_or(t, |d| d.0) as f64 / scale;

    let run = |f: &mut File| -> std::io::Result<()> {
        let mut read = |at: u64, n: u32| -> std::io::Result<Vec<u8>> {
            let mut d = vec![0; n as usize];
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut d)?;
            Ok(d)
        };
        let out = BufWriter::with_capacity(1 << 20, File::create(to)?);
        let mut w = Mp4Writer::new(out, v.video.unwrap_or(Codec::H264), v.size.0, v.size.1, ((v.scale + step / 2) / step).max(1));
        w.set_headers(v.config.clone());
        let sounds: Vec<&Track> = tracks.iter().filter(|t| t.video.is_none()).collect();
        sounds.iter().for_each(|a| w.add_audio(a.name, a.config[0].clone()));
        // Prochain bloc de chaque piste son : le premier qui commence dans la coupe.
        let date = |a: &Track, i: usize| a.delay_ms as f64 / 1000.0 + i as f64 * 1024.0 / a.scale.max(1) as f64;
        let mut next: Vec<usize> = sounds.iter().map(|a| (0..a.samples.len()).find(|i| date(a, *i) >= zero - 0.0005).unwrap_or(a.samples.len())).collect();
        for (t, s) in &dated[first..last] {
            let frames = (s.2 + step / 2) / step;
            w.push(Sample { data: read(s.0, s.1)?, key: s.3, headers: vec![], frames })?;
            let until = ((t + s.2 as u64) as f64 / scale).min(stop);
            for (n, a) in sounds.iter().enumerate() {
                while next[n] < a.samples.len() && date(a, next[n]) < until {
                    let b = a.samples[next[n]];
                    w.push_audio(n, read(b.0, b.1)?, ((date(a, next[n]) - zero).max(0.0) * 1000.0).round() as u32);
                    next[n] += 1;
                }
            }
        }
        w.finish()?.1.into_inner().map_err(|e| e.into_error())?.sync_all()
    };
    run(&mut f).map_err(|e| {
        let _ = std::fs::remove_file(to);
        io(e)
    })
}
