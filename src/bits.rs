//! Lecture minimale des flux H.264, HEVC et AV1 : juste ce qu'il faut pour écrire un MP4.

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub const ALL: [Codec; 3] = [Codec::Av1, Codec::Hevc, Codec::H264];

    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        }
    }

    pub fn parse(s: &str) -> Option<Codec> {
        match s.to_ascii_lowercase().as_str() {
            "h264" | "avc" => Some(Codec::H264),
            "hevc" | "h265" => Some(Codec::Hevc),
            "av1" => Some(Codec::Av1),
            _ => None,
        }
    }
}

/// Une image encodée, prête à entrer dans un MP4.
#[derive(Default, Debug)]
pub struct Sample {
    pub data: Vec<u8>,
    pub key: bool,
    /// Jeux de paramètres (SPS, PPS, VPS) ou en-tête de séquence AV1 trouvés dans l'image.
    pub headers: Vec<Vec<u8>>,
    /// Durée, en nombre d'images. 0 vaut 1 ; plus s'il manque des images après celle-ci.
    pub frames: u32,
}

/// Découpe un flux Annex B (00 00 01 ou 00 00 00 01) en unités NAL.
pub fn split_annexb(d: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i + 2] > 1 {
            i += 3;
        } else if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).copied().unwrap_or(d.len());
        // Les zéros avant le prochain code de départ n'appartiennent pas à la NAL.
        while end > s + 3 && d[end - 1] == 0 {
            end -= 1;
        }
        if end > s + 3 {
            out.push(&d[s + 3..end]);
        }
    }
    out
}

fn leb128(d: &[u8]) -> Option<(usize, usize)> {
    let mut v = 0usize;
    for i in 0..8 {
        let b = *d.get(i)?;
        v |= ((b & 0x7f) as usize) << (i * 7);
        if b & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// (type, OBU entière, contenu)
fn split_obus(mut d: &[u8]) -> Vec<(u8, &[u8], &[u8])> {
    let mut out = Vec::new();
    while !d.is_empty() {
        let head = 1 + ((d[0] >> 2) & 1) as usize;
        let has_size = d[0] & 2 != 0;
        let (size, n) = if has_size {
            match d.get(head..).and_then(leb128) {
                Some(x) => x,
                None => break,
            }
        } else {
            (d.len().saturating_sub(head), 0)
        };
        let Some(end) = (head + n).checked_add(size).filter(|e| *e <= d.len()) else { break };
        out.push(((d[0] >> 3) & 15, &d[..end], &d[head + n..end]));
        d = &d[end..];
    }
    out
}

pub fn to_sample(codec: Codec, d: &[u8]) -> Sample {
    let mut s = Sample::default();
    if codec == Codec::Av1 {
        s.data.reserve(d.len());
        for (ty, whole, payload) in split_obus(d) {
            match ty {
                2 | 15 => continue, // délimiteur temporel, bourrage : interdits en MP4
                1 => s.headers.push(whole.to_vec()),
                // en-tête d'image : show_existing_frame(1) = 0, frame_type(2) = 0 (clé)
                3 | 6 if payload.first().is_some_and(|b| b & 0xE0 == 0) => s.key = true,
                _ => {}
            }
            s.data.extend_from_slice(whole);
        }
        return s;
    }
    s.data.reserve(d.len() + 16);
    for nal in split_annexb(d) {
        let ty = if codec == Codec::H264 { nal[0] & 0x1f } else { (nal[0] >> 1) & 0x3f };
        let (param, aud, key) = match codec {
            Codec::H264 => (ty == 7 || ty == 8, ty == 9, ty == 5),
            _ => ((32..=34).contains(&ty), ty == 35, (16..=21).contains(&ty)),
        };
        s.key |= key;
        if param {
            s.headers.push(nal.to_vec());
        } else if !aud {
            s.data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            s.data.extend_from_slice(nal);
        }
    }
    s
}

/// En-têtes livrés à part par l'encodeur (« extradata »).
#[cfg(windows)]
pub fn headers_from_extradata(codec: Codec, d: &[u8]) -> Vec<Vec<u8>> {
    to_sample(codec, d).headers
}

struct BitReader<'a> {
    d: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn u(&mut self, n: usize) -> u32 {
        (0..n).fold(0, |v, _| {
            let bit = self.d.get(self.pos / 8).map_or(0, |b| (b >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
            (v << 1) | bit as u32
        })
    }
    fn uvlc(&mut self) {
        let mut z = 0;
        while self.pos < self.d.len() * 8 && self.u(1) == 0 {
            z += 1;
        }
        self.u(z.min(32));
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Av1Seq {
    pub profile: u32,
    pub level: u32,
    pub tier: u32,
    pub width: u32,
    pub height: u32,
}

/// Lit le début de l'en-tête de séquence AV1 (spécification AV1, §5.5.1).
pub fn parse_av1_seq(obu: &[u8]) -> Option<Av1Seq> {
    let (_, _, payload) = split_obus(obu).into_iter().find(|o| o.0 == 1)?;
    let mut r = BitReader { d: payload, pos: 0 };
    let mut s = Av1Seq { profile: r.u(3), ..Default::default() };
    r.u(1);
    if r.u(1) == 1 {
        s.level = r.u(5);
    } else {
        let mut model = false;
        let mut delay_len = 0;
        if r.u(1) == 1 {
            r.u(32);
            r.u(32);
            if r.u(1) == 1 {
                r.uvlc();
            }
            model = r.u(1) == 1;
            if model {
                delay_len = r.u(5) as usize + 1;
                r.u(32);
                r.u(10);
            }
        }
        let initial_delay = r.u(1) == 1;
        for i in 0..=r.u(5) {
            r.u(12);
            let level = r.u(5);
            let tier = if level > 7 { r.u(1) } else { 0 };
            if i == 0 {
                (s.level, s.tier) = (level, tier);
            }
            if model && r.u(1) == 1 {
                r.u(delay_len);
                r.u(delay_len);
                r.u(1);
            }
            if initial_delay && r.u(1) == 1 {
                r.u(4);
            }
        }
    }
    let (wb, hb) = (r.u(4) as usize + 1, r.u(4) as usize + 1);
    s.width = r.u(wb) + 1;
    s.height = r.u(hb) + 1;
    Some(s)
}

/// Retire les octets d'échappement 00 00 03.
pub fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if b == 3 && zeros >= 2 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}
