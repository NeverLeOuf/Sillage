//! Écriture MP4. Pendant l'enregistrement, le fichier est fragmenté : il reste lisible après un
//! plantage. À la fin, il devient un MP4 classique, accepté par tous les logiciels de montage.

use crate::bits::{parse_av1_seq, unescape, Codec, Sample};
use std::io::{self, Seek, SeekFrom, Write};

const TIMESCALE: u32 = 90_000;

struct Entry {
    size: u32,
    offset: u64,
    key: bool,
}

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
    pending: Vec<Sample>,
    entries: Vec<Entry>,
    seq: u32,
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

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

impl<W: Write + Seek> Mp4Writer<W> {
    pub fn new(out: W, codec: Codec, width: u32, height: u32, fps: u32) -> Self {
        Mp4Writer {
            out, codec, width, height, fps,
            pos: 0, placeholder: 0, headers: vec![], started: false,
            pending: vec![], entries: vec![], seq: 0,
        }
    }

    pub fn set_headers(&mut self, h: Vec<Vec<u8>>) {
        if !h.is_empty() && !self.started {
            self.headers = h;
        }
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

    pub fn push(&mut self, mut s: Sample) -> io::Result<()> {
        if !self.started {
            if self.headers.is_empty() {
                self.headers = std::mem::take(&mut s.headers);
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
        self.pending.push(s);
        if self.pending.len() as u32 >= self.fps {
            self.flush()?;
        }
        Ok(())
    }

    fn dur(&self) -> u32 {
        TIMESCALE / self.fps
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.seq += 1;
        let samples = std::mem::take(&mut self.pending);
        let base = self.entries.len() as u64 * self.dur() as u64;
        let moof = |data_offset: u32| {
            // durée, taille et drapeaux par image
            let mut trun = be32(&[0x0000_0601, samples.len() as u32, data_offset]);
            for s in &samples {
                let flags = if s.key { 0x0200_0000 } else { 0x0101_0000 };
                trun.extend(be32(&[s.data.len() as u32, flags]));
            }
            let mut tfdt = be32(&[0x0100_0000]);
            tfdt.extend(base.to_be_bytes());
            let tfhd = be32(&[0x0002_0008, 1, self.dur()]);
            bx(b"moof", &[
                &bx(b"mfhd", &[&be32(&[0, self.seq])]),
                &bx(b"traf", &[&bx(b"tfhd", &[&tfhd]), &bx(b"tfdt", &[&tfdt]), &bx(b"trun", &[&trun])]),
            ])
        };
        let len = moof(0).len() as u32;
        let head = moof(len + 8);
        self.put(&head)?;
        let total: usize = samples.iter().map(|s| s.data.len()).sum();
        self.put(&be32(&[total as u32 + 8]))?;
        self.put(b"mdat")?;
        for s in &samples {
            self.entries.push(Entry { size: s.data.len() as u32, offset: self.pos, key: s.key });
            self.put(&s.data)?;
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

    fn codec_config(&self) -> Vec<u8> {
        let find = |f: &dyn Fn(u8) -> bool| -> Vec<&Vec<u8>> { self.headers.iter().filter(|h| f(h[0])).collect() };
        let list = |v: &mut Vec<u8>, nals: &[&Vec<u8>]| {
            for n in nals {
                v.extend((n.len() as u16).to_be_bytes());
                v.extend_from_slice(n);
            }
        };
        match self.codec {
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
                let s = parse_av1_seq(&self.headers[0]).unwrap_or_default();
                // 8 bits, 4:2:0
                let v = [0x81, ((s.profile << 5) | s.level) as u8, ((s.tier << 7) | 0b0000_1100) as u8, 0];
                bx(b"av1C", &[&v, &self.headers[0]])
            }
        }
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
        let mut parts = vec![self.codec_config()];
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

    fn moov(&self, fragmented: bool) -> Vec<u8> {
        let n = if fragmented { 0 } else { self.entries.len() };
        let e = &self.entries[..n];
        let dur = n as u64 * self.dur() as u64;
        let ms = (dur / (TIMESCALE as u64 / 1000)) as u32;
        let full = |kind, version_flags: u32, body: &[u32]| bx(kind, &[&be32(&[version_flags]), &be32(body)]);

        let mut mvhd = vec![0, 0, 1000, ms, 0x10000, 0x0100_0000, 0, 0];
        mvhd.extend(MATRIX);
        mvhd.extend([0, 0, 0, 0, 0, 0, 2]);
        let mut tkhd = vec![0, 0, 1, 0, ms, 0, 0, 0, 0];
        tkhd.extend(MATRIX);
        tkhd.extend([self.width << 16, self.height << 16]);
        // durée sur 64 bits
        let mut mdhd = be32(&[0x0100_0000, 0, 0, 0, 0, TIMESCALE]);
        mdhd.extend(dur.to_be_bytes());
        mdhd.extend([0x55, 0xC4, 0, 0]);

        let stts = if n > 0 { vec![1, n as u32, self.dur()] } else { vec![0] };
        let mut stsz = vec![0, n as u32];
        stsz.extend(e.iter().map(|x| x.size));
        let stsc = if n > 0 { vec![1, 1, 1, 1] } else { vec![0] };
        let mut co64 = be32(&[0, n as u32]);
        co64.extend(e.iter().flat_map(|x| x.offset.to_be_bytes()));
        let keys: Vec<u32> = e.iter().enumerate().filter(|(_, x)| x.key).map(|(i, _)| i as u32 + 1).collect();
        let mut stss = vec![keys.len() as u32];
        stss.extend(keys);

        let mut stbl = vec![self.stsd(), full(b"stts", 0, &stts)];
        if !fragmented {
            stbl.push(full(b"stss", 0, &stss));
        }
        stbl.extend([full(b"stsc", 0, &stsc), full(b"stsz", 0, &stsz), bx(b"co64", &[&co64])]);
        let dinf = bx(b"dinf", &[&bx(b"dref", &[&be32(&[0, 1]), &full(b"url ", 1, &[])])]);
        let minf = bx(b"minf", &[&full(b"vmhd", 1, &[0, 0]), &dinf, &bx(b"stbl", &[&stbl.concat()])]);
        let hdlr = bx(b"hdlr", &[&be32(&[0, 0]), b"vide", &[0; 12], b"Video\0"]);
        let mdia = bx(b"mdia", &[&bx(b"mdhd", &[&mdhd]), &hdlr, &minf]);
        let trak = bx(b"trak", &[&full(b"tkhd", 3, &tkhd), &mdia]);
        let mvex = if fragmented {
            bx(b"mvex", &[&full(b"trex", 0, &[1, 1, self.dur(), 0, 0])])
        } else {
            vec![]
        };
        bx(b"moov", &[&full(b"mvhd", 0, &mvhd), &trak, &mvex])
    }
}
