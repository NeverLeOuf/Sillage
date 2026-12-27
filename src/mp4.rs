//! Écriture MP4. Pendant l'enregistrement, le fichier est fragmenté : il reste lisible après un
//! plantage. À la fin, il devient un MP4 classique, accepté par tous les logiciels de montage.

use crate::bits::{parse_av1_seq, unescape, Codec, Sample};
use std::io::{self, Seek, SeekFrom, Write};
use std::sync::Arc;

/// Durée d'une image, dans l'unité de la piste. L'unité vaut `fps` fois cela : la durée tombe toujours juste,
/// alors qu'une unité fixe (90 000) décalerait le son de trois secondes par heure à 165 images/s.
const FRAME: u32 = 1000;

struct Entry {
    size: u32,
    offset: u64,
    key: bool,
    /// Durée en images (vidéo) ou en blocs (son).
    len: u32,
}

/// Piste AAC-LC stéréo, 48 kHz, 1024 échantillons par bloc.
struct Audio {
    name: &'static str,
    /// AudioSpecificConfig fourni par l'encodeur.
    config: Vec<u8>,
    /// Retard du premier bloc sur la première image.
    delay_ms: u32,
    pending: Vec<Vec<u8>>,
    entries: Vec<Entry>,
}

const AUDIO_RATE: u32 = 48_000;
const AUDIO_BLOCK: u32 = 1024;

pub struct Mp4Writer<W: Write + Seek> {
    out: W,
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    pos: u64,
    placeholder: u64,
    headers: Vec<Vec<u8>>,
    started: bool,
    /// Images et leur durée. Partagées avec les clips : rien n'est copié.
    pending: Vec<(Arc<Sample>, u32)>,
    entries: Vec<Entry>,
    seq: u32,
    audio: Vec<Audio>,
    /// Chapitres, en secondes.
    pub marks: Vec<f32>,
}

fn bx(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let len = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&(len as u32).to_be_bytes());
    v.extend_from_slice(kind);
    parts.iter().for_each(|p| v.extend_from_slice(p));
    v
}

fn be32(vals: &[u32]) -> Vec<u8> {
    vals.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// Durée totale, en images ou en blocs.
fn total(e: &[Entry]) -> u64 {
    e.iter().map(|x| x.len as u64).sum()
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

/// Boîte MP4 (8 octets d'en-tête, puis la configuration, la même que dans un flux RTMP).
pub fn codec_config(codec: Codec, headers: &[Vec<u8>]) -> Vec<u8> {
    let find = |f: &dyn Fn(u8) -> bool| -> Vec<&Vec<u8>> { headers.iter().filter(|h| f(h[0])).collect() };
    let list = |v: &mut Vec<u8>, nals: &[&Vec<u8>]| {
        for n in nals {
            v.extend((n.len() as u16).to_be_bytes());
            v.extend_from_slice(n);
        }
    };
    match codec {
        Codec::H264 => {
            let (sps, pps) = (find(&|b| b & 31 == 7), find(&|b| b & 31 == 8));
            let p = sps.first().map(|s| [s[1], s[2], s[3]]).unwrap_or([100, 0, 42]);
            let mut v = vec![1, p[0], p[1], p[2], 0xFF, 0xE0 | sps.len() as u8];
            list(&mut v, &sps);
            v.push(pps.len() as u8);
            list(&mut v, &pps);
            if p[0] >= 100 {
                v.extend([0xFC | 1, 0xF8, 0xF8, 0]); // 4:2:0, 8 bits
            }
            bx(b"avcC", &[&v])
        }
        Codec::Hevc => {
            let ty = |t: u8| find(&move |b| (b >> 1) & 63 == t);
            let sps = ty(33).first().map(|s| unescape(s)).unwrap_or_default();
            let mut v = vec![1];
            // profil, niveau et contraintes : 12 octets après l'en-tête de la SPS
            v.extend((3..15).map(|i| sps.get(i).copied().unwrap_or(0)));
            let layers = sps.get(2).map_or(1, |b| ((b >> 1) & 7) + 1);
            let nested = sps.get(2).map_or(1, |b| b & 1);
            v.extend([0xF0, 0, 0xFC, 0xFC | 1, 0xF8, 0xF8, 0, 0, (layers << 3) | (nested << 2) | 3, 3]);
            for t in [32, 33, 34] {
                let nals = ty(t);
                v.push(0x80 | t);
                v.extend((nals.len() as u16).to_be_bytes());
                list(&mut v, &nals);
            }
            bx(b"hvcC", &[&v])
        }
        Codec::Av1 => {
            let s = parse_av1_seq(&headers[0]).unwrap_or_default();
            // 8 bits, 4:2:0
            let v = [0x81, ((s.profile << 5) | s.level) as u8, ((s.tier << 7) | 0b0000_1100) as u8, 0];
            bx(b"av1C", &[&v, &headers[0]])
        }
    }
}

impl<W: Write + Seek> Mp4Writer<W> {
    pub fn new(out: W, codec: Codec, width: u32, height: u32, fps: u32) -> Self {
        Mp4Writer {
            out, codec, width, height, fps,
            pos: 0, placeholder: 0, headers: vec![], started: false,
            pending: vec![], entries: vec![], seq: 0, audio: vec![], marks: vec![],
        }
    }

    /// À appeler avant la première image. Les lecteurs jouent la première piste, les autres servent au montage.
    pub fn add_audio(&mut self, name: &'static str, config: Vec<u8>) {
        self.audio.push(Audio { name, config, delay_ms: 0, pending: vec![], entries: vec![] });
    }

    /// `delay_ms` ne compte que pour le premier bloc de la piste.
    pub fn push_audio(&mut self, track: usize, data: Vec<u8>, delay_ms: u32) {
        let Some(a) = self.audio.get_mut(track).filter(|_| self.started) else { return };
        if a.entries.is_empty() && a.pending.is_empty() {
            a.delay_ms = delay_ms;
        }
        a.pending.push(data);
    }

    pub fn set_headers(&mut self, h: Vec<Vec<u8>>) {
        if !h.is_empty() && !self.started {
            self.headers = h;
        }
    }

    pub fn started(&self) -> bool {
        self.started
    }

    pub fn bytes(&self) -> u64 {
        self.pos
    }

    /// Taille réellement codée, si l'encodeur AV1 a dû ajouter des lignes.
    pub fn coded_size(&self) -> (u32, u32) {
        if self.codec == Codec::Av1 {
            if let Some(s) = self.headers.first().and_then(|h| parse_av1_seq(h)) {
                return (s.width, s.height);
            }
        }
        (self.width, self.height)
    }

    fn put(&mut self, d: &[u8]) -> io::Result<()> {
        self.out.write_all(d)?;
        self.pos += d.len() as u64;
        Ok(())
    }

    pub fn push(&mut self, s: Sample) -> io::Result<()> {
        let frames = s.frames;
        self.push_shared(Arc::new(s), frames)
    }

    /// `frames` : durée, en nombre d'images.
    pub fn push_shared(&mut self, s: Arc<Sample>, frames: u32) -> io::Result<()> {
        if !self.started {
            if self.headers.is_empty() {
                self.headers.clone_from(&s.headers);
            }
            // Une vidéo commence forcément par une image clé et ses en-têtes.
            if !s.key || self.headers.is_empty() {
                return Ok(());
            }
            let ftyp = bx(b"ftyp", &[b"isom", &be32(&[0x200]), b"isomiso6mp41"]);
            self.put(&ftyp)?;
            self.placeholder = self.pos;
            self.put(&bx(b"free", &[&[0; 8]]))?;
            let moov = self.moov(true);
            self.put(&moov)?;
            self.started = true;
        }
        if s.key && !self.pending.is_empty() {
            self.flush()?;
        }
        self.pending.push((s, frames.max(1)));
        if self.pending.len() as u32 >= self.fps {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.pending.is_empty() && self.audio.iter().all(|a| a.pending.is_empty()) {
            return Ok(());
        }
        self.seq += 1;
        let samples = std::mem::take(&mut self.pending);
        let sounds: Vec<Vec<Vec<u8>>> = self.audio.iter_mut().map(|a| std::mem::take(&mut a.pending)).collect();
        let video_bytes: usize = samples.iter().map(|s| s.0.data.len()).sum();
        let traf = |id: u32, dur: u32, first: u64, trun: Vec<u8>| {
            let mut tfdt = be32(&[0x0100_0000]);
            tfdt.extend((first * dur as u64).to_be_bytes());
            bx(b"traf", &[&bx(b"tfhd", &[&be32(&[0x0002_0008, id, dur])]), &bx(b"tfdt", &[&tfdt]), &bx(b"trun", &[&trun])])
        };
        let moof = |data_offset: usize| {
            let mut parts = bx(b"mfhd", &[&be32(&[0, self.seq])]);
            if !samples.is_empty() {
                // durée, taille et drapeaux par image
                let mut trun = be32(&[0x0000_0701, samples.len() as u32, data_offset as u32]);
                for (s, frames) in &samples {
                    let flags = if s.key { 0x0200_0000 } else { 0x0101_0000 };
                    trun.extend(be32(&[frames * FRAME, s.data.len() as u32, flags]));
                }
                parts.extend(traf(1, FRAME, total(&self.entries), trun));
            }
            let mut offset = data_offset + video_bytes;
            for (i, blocks) in sounds.iter().enumerate().filter(|(_, b)| !b.is_empty()) {
                let mut trun = be32(&[0x0000_0201, blocks.len() as u32, offset as u32]);
                trun.extend(blocks.iter().flat_map(|b| (b.len() as u32).to_be_bytes()));
                parts.extend(traf(i as u32 + 2, AUDIO_BLOCK, total(&self.audio[i].entries), trun));
                offset += blocks.iter().map(Vec::len).sum::<usize>();
            }
            (bx(b"moof", &[&parts]), offset - data_offset)
        };
        let len = moof(0).0.len();
        let (head, total) = moof(len + 8);
        self.put(&head)?;
        self.put(&be32(&[total as u32 + 8]))?;
        self.put(b"mdat")?;
        for (s, frames) in &samples {
            self.entries.push(Entry { size: s.data.len() as u32, offset: self.pos, key: s.key, len: *frames });
            self.put(&s.data)?;
        }
        for (i, b) in sounds.iter().enumerate().flat_map(|(i, v)| v.iter().map(move |b| (i, b))) {
            let e = Entry { size: b.len() as u32, offset: self.pos, key: true, len: 1 };
            self.audio[i].entries.push(e);
            self.put(b)?;
        }
        self.out.flush()
    }

    /// Termine le fichier. Renvoie le nombre d'images écrites.
    pub fn finish(mut self) -> io::Result<(usize, W)> {
        self.flush()?;
        if self.started {
            let end = self.pos;
            let moov = self.moov(false);
            self.put(&moov)?;
            self.out.flush()?;
            // Les fragments deviennent le contenu d'un seul grand bloc « mdat ».
            self.out.seek(SeekFrom::Start(self.placeholder))?;
            self.out.write_all(&be32(&[1]))?;
            self.out.write_all(b"mdat")?;
            self.out.write_all(&(end - self.placeholder).to_be_bytes())?;
            self.out.seek(SeekFrom::End(0))?;
            self.out.flush()?;
        }
        Ok((self.entries.len(), self.out))
    }

    fn stsd(&self) -> Vec<u8> {
        let (cw, ch) = self.coded_size();
        let mut v = vec![0; 6];
        v.extend(1u16.to_be_bytes());
        v.extend([0; 16]);
        v.extend((cw as u16).to_be_bytes());
        v.extend((ch as u16).to_be_bytes());
        v.extend(be32(&[0x48_0000, 0x48_0000, 0]));
        v.extend(1u16.to_be_bytes());
        v.extend([0; 32]);
        v.extend([0, 24, 0xFF, 0xFF]);
        let mut parts = vec![codec_config(self.codec, &self.headers)];
        // BT.709, plage limitée
        parts.push(bx(b"colr", &[b"nclx", &[0, 1, 0, 1, 0, 1, 0]]));
        if (cw, ch) != (self.width, self.height) {
            // Recadrage : masque les lignes noires ajoutées par l'encodeur AV1 d'AMD.
            let off = |full: u32, want: u32| (want as i32 - full as i32) as u32;
            parts.push(bx(b"clap", &[&be32(&[
                self.width, 1, self.height, 1, off(cw, self.width), 2, off(ch, self.height), 2,
            ])]));
        }
        let kind = match self.codec {
            Codec::H264 => b"avc1",
            Codec::Hevc => b"hvc1",
            Codec::Av1 => b"av01",
        };
        let entry = bx(kind, &[&v, &parts.concat()]);
        bx(b"stsd", &[&be32(&[0, 1]), &entry])
    }

    fn audio_stsd(a: &Audio) -> Vec<u8> {
        let desc = |tag: u8, body: &[u8]| [&[tag, body.len() as u8], body].concat();
        // 0x40 : AAC ; 0x15 : flux audio
        let dec = desc(4, &[&[0x40, 0x15, 0, 0, 0], &be32(&[0, 0])[..], &desc(5, &a.config)].concat());
        let es = desc(3, &[&[0, 1, 0], &dec[..], &desc(6, &[2])].concat());
        let mut v = vec![0, 0, 0, 0, 0, 0, 0, 1];
        v.extend([0; 8]);
        v.extend([0, 2, 0, 16, 0, 0, 0, 0]);
        v.extend((AUDIO_RATE << 16).to_be_bytes());
        bx(b"stsd", &[&be32(&[0, 1]), &bx(b"mp4a", &[&v, &bx(b"esds", &[&be32(&[0]), &es])])])
    }

    fn moov(&self, fragmented: bool) -> Vec<u8> {
        let full = |kind, version_flags: u32, body: &[u32]| bx(kind, &[&be32(&[version_flags]), &be32(body)]);
        let ms = |e: &[Entry], dur: u32, scale: u32| if fragmented { 0 } else { (total(e) * dur as u64 * 1000 / scale as u64) as u32 };
        let video_ms = ms(&self.entries, FRAME, FRAME * self.fps);

        let mut mvhd = vec![0, 0, 1000, video_ms, 0x10000, 0x0100_0000, 0, 0];
        mvhd.extend(MATRIX);
        mvhd.extend([0, 0, 0, 0, 0, 0, self.audio.len() as u32 + 2]);

        // version et drapeaux, numéro, durée, groupe, volume, dimensions, tables
        let trak = |id: u32, enabled: bool, length: u32, dur: u32, scale: u32, stsd: Vec<u8>, entries: &[Entry], audio: Option<&Audio>| {
            let e = if fragmented { &[] } else { entries };
            let n = e.len();
            let delay = audio.filter(|_| !fragmented).map_or(0, |a| a.delay_ms);
            let mut tkhd = vec![0, 0, id, 0, length + delay, 0, 0];
            tkhd.extend(if audio.is_some() { [1, 0x0100_0000] } else { [0, 0] });
            tkhd.extend(MATRIX);
            tkhd.extend(if audio.is_some() { [0, 0] } else { [self.width << 16, self.height << 16] });
            // durée sur 64 bits
            let mut mdhd = be32(&[0x0100_0000, 0, 0, 0, 0, scale]);
            mdhd.extend((total(e) * dur as u64).to_be_bytes());
            mdhd.extend([0x55, 0xC4, 0, 0]);

            // Durées : les images de même durée qui se suivent forment une seule ligne.
            let mut runs: Vec<[u32; 2]> = vec![];
            for x in e {
                match runs.last_mut().filter(|r| r[1] == x.len * dur) {
                    Some(r) => r[0] += 1,
                    None => runs.push([1, x.len * dur]),
                }
            }
            let mut stts = vec![runs.len() as u32];
            stts.extend(runs.concat());
            let mut stsz = vec![0, n as u32];
            stsz.extend(e.iter().map(|x| x.size));
            let stsc = if n > 0 { vec![1, 1, 1, 1] } else { vec![0] };
            let mut co64 = be32(&[0, n as u32]);
            co64.extend(e.iter().flat_map(|x| x.offset.to_be_bytes()));

            let mut stbl = vec![stsd, full(b"stts", 0, &stts)];
            if !fragmented && audio.is_none() {
                let keys: Vec<u32> = e.iter().enumerate().filter(|(_, x)| x.key).map(|(i, _)| i as u32 + 1).collect();
                let mut stss = vec![keys.len() as u32];
                stss.extend(keys);
                stbl.push(full(b"stss", 0, &stss));
            }
            stbl.extend([full(b"stsc", 0, &stsc), full(b"stsz", 0, &stsz), bx(b"co64", &[&co64])]);
            let dinf = bx(b"dinf", &[&bx(b"dref", &[&be32(&[0, 1]), &full(b"url ", 1, &[])])]);
            let (kind, name, head) = match audio {
                Some(a) => (b"soun", a.name, full(b"smhd", 0, &[0])),
                None => (b"vide", "Video", full(b"vmhd", 1, &[0, 0])),
            };
            let minf = bx(b"minf", &[&head, &dinf, &bx(b"stbl", &[&stbl.concat()])]);
            let hdlr = bx(b"hdlr", &[&be32(&[0, 0]), kind, &[0; 12], name.as_bytes(), &[0]]);
            let mdia = bx(b"mdia", &[&bx(b"mdhd", &[&mdhd]), &hdlr, &minf]);
            // Le son commence quelques millisecondes après l'image : la liste de montage garde l'écart.
            let edts = if delay > 0 {
                bx(b"edts", &[&full(b"elst", 0, &[2, delay, u32::MAX, 0x10000, length, 0, 0x10000])])
            } else {
                vec![]
            };
            bx(b"trak", &[&full(b"tkhd", if enabled { 3 } else { 2 }, &tkhd), &edts, &mdia])
        };
        let mut traks = trak(1, true, video_ms, FRAME, FRAME * self.fps, self.stsd(), &self.entries, None);
        let mut trex = full(b"trex", 0, &[1, 1, FRAME, 0, 0]);
        for (i, a) in self.audio.iter().enumerate() {
            let id = i as u32 + 2;
            let length = ms(&a.entries, AUDIO_BLOCK, AUDIO_RATE);
            traks.extend(trak(id, i == 0, length, AUDIO_BLOCK, AUDIO_RATE, Self::audio_stsd(a), &a.entries, Some(a)));
            trex.extend(full(b"trex", 0, &[id, 1, AUDIO_BLOCK, 0, 0]));
        }
        let mvex = if fragmented { bx(b"mvex", &[&trex]) } else { vec![] };
        let udta = if fragmented || self.marks.is_empty() { vec![] } else { self.chapters() };
        bx(b"moov", &[&full(b"mvhd", 0, &mvhd), &traks, &mvex, &udta])
    }

    /// Chapitres au format « Nero », lus par VLC, mpv et ffmpeg. 255 au plus.
    fn chapters(&self) -> Vec<u8> {
        let mut all = vec![(0.0, "Début".to_string())];
        all.extend(self.marks.iter().take(254).enumerate().map(|(i, m)| (*m, format!("Repère {}", i + 1))));
        let mut v = be32(&[0x0100_0000, 0]);
        v.push(all.len() as u8);
        for (at, name) in all {
            v.extend(((at as f64 * 1e7) as u64).to_be_bytes());
            v.push(name.len() as u8);
            v.extend(name.as_bytes());
        }
        bx(b"udta", &[&bx(b"chpl", &[&v])])
    }
}
