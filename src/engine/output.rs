//! Sorties communes à Windows et à Linux : fichier vidéo et mémoire des clips.
//! Elles reçoivent des images et des blocs déjà encodés ; rien n'est encodé deux fois.

use crate::hold::Hold;
use super::audio::Block;
use super::platform::disk;
use crate::bits::{Codec, Sample};
use crate::mp4::Mp4Writer;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Image encodée et datée (horloge monotone, en nanosecondes).
#[derive(Clone)]
pub struct Picture {
    pub pts: i64,
    pub sample: Arc<Sample>,
}

#[derive(Clone)]
pub enum Packet {
    Video(Picture),
    Audio(Block),
}

/// Ce qu'il faut savoir pour écrire les en-têtes.
#[derive(Clone, Debug)]
pub struct Format {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub audio: Vec<(&'static str, Vec<u8>)>,
}

/// Fichier écrit par petits morceaux réguliers. Sans cela, le système accumule tout en mémoire puis le vide
/// d'un coup, et le jeu, qui lit le même disque, s'arrête un instant.
pub struct Quiet {
    file: File,
    pos: u64,
    /// Début du morceau en cours.
    from: u64,
    /// Débit maximal, en octets par seconde.
    limit: Option<u64>,
    start: Instant,
    written: u64,
}

/// Taille d'un morceau.
const PIECE: u64 = 1 << 20;
/// Un clip s'écrit plus lentement que le disque ne le pourrait : 30 secondes en prennent une ou deux.
const CLIP_SPEED: u64 = 100_000_000;

impl Quiet {
    fn new(file: File, limit: Option<u64>) -> Quiet {
        Quiet { file, pos: 0, from: 0, limit, start: Instant::now(), written: 0 }
    }
}

impl Write for Quiet {
    fn write(&mut self, d: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(&d[..d.len().min(PIECE as usize)])?;
        self.pos += n as u64;
        self.written += n as u64;
        if self.pos >= self.from + PIECE {
            disk::settle(&self.file, self.from, self.pos - self.from);
            self.from = self.pos;
        }
        if let Some(l) = self.limit {
            let due = Duration::from_secs_f64(self.written as f64 / l as f64);
            std::thread::sleep(due.saturating_sub(self.start.elapsed()));
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl Seek for Quiet {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.pos = self.file.seek(to)?;
        self.from = self.pos;
        Ok(self.pos)
    }
}

/// Écrit un MP4 à partir de paquets datés.
pub struct Muxer {
    out: Mp4Writer<BufWriter<Quiet>>,
    fps: i64,
    first: Option<i64>,
    /// Dernière image, gardée jusqu'à la suivante pour connaître sa durée.
    held: Option<(i64, Arc<Sample>)>,
    early: Vec<Block>,
    heard: Vec<bool>,
}

impl Muxer {
    pub fn create(path: &Path, f: &Format, limit: Option<u64>) -> std::io::Result<Muxer> {
        let file = BufWriter::with_capacity(1 << 20, Quiet::new(File::create(path)?, limit));
        let mut out = Mp4Writer::new(file, f.codec, f.width, f.height, f.fps);
        for (name, config) in &f.audio {
            out.add_audio(name, config.clone());
        }
        Ok(Muxer { out, fps: f.fps as i64, first: None, held: None, early: vec![], heard: vec![false; f.audio.len()] })
    }

    pub fn write(&mut self, p: &Packet) -> std::io::Result<()> {
        match p {
            Packet::Video(v) => {
                if self.first.is_none() {
                    if !v.sample.key {
                        return Ok(());
                    }
                    self.first = Some(v.pts);
                }
                let first = self.first.unwrap_or(v.pts);
                let n = ((v.pts - first) * self.fps + 500_000_000) / 1_000_000_000;
                match self.held.take() {
                    // Deux images au même instant : la suivante prend la place d'après.
                    Some((m, s)) => {
                        let n = n.max(m + 1);
                        self.put(&s, (n - m) as u32)?;
                        self.held = Some((n, v.sample.clone()));
                    }
                    None => self.held = Some((n, v.sample.clone())),
                }
            }
            Packet::Audio(b) => {
                // Le fichier ne s'ouvre qu'à la deuxième image : le son arrivé avant attend.
                self.early.push(b.clone());
                if self.early.len() > 400 {
                    self.early.remove(0);
                }
            }
        }
        self.drain();
        Ok(())
    }

    fn drain(&mut self) {
        let Some(first) = self.first.filter(|_| self.out.started()) else { return };
        for b in self.early.drain(..).filter(|b| b.pts >= first) {
            // Seul le premier bloc de chaque piste porte un retard ; les autres suivent.
            let late = if self.heard[b.track] { 0 } else { ((b.pts - first) / 1_000_000) as u32 };
            self.heard[b.track] = true;
            self.out.push_audio(b.track, b.data.to_vec(), late);
        }
    }

    fn put(&mut self, s: &Arc<Sample>, frames: u32) -> std::io::Result<()> {
        self.out.push_shared(s.clone(), frames)
    }

    pub fn bytes(&self) -> u64 {
        self.out.bytes()
    }

    /// Termine le fichier et rend le nombre d'images.
    pub fn finish(mut self, marks: Vec<f32>) -> std::io::Result<usize> {
        self.out.marks = marks;
        if let Some((_, s)) = self.held.take() {
            self.put(&s, 1)?;
        }
        self.drain();
        let (n, file) = self.out.finish()?;
        file.into_inner().map_err(|e| e.into_error())?.file.sync_all()?;
        Ok(n)
    }
}

/// Enregistrement sur un fil à part : un disque lent ne doit pas bloquer la capture.
pub struct FileOutput {
    pub path: PathBuf,
    tx: Option<mpsc::Sender<Packet>>,
    bytes: Arc<std::sync::atomic::AtomicU64>,
    /// Repères, en secondes depuis le début du fichier.
    pub marks: Arc<Mutex<Vec<f32>>>,
    thread: Option<JoinHandle<Result<usize, String>>>,
}

impl FileOutput {
    pub fn start(path: PathBuf, f: &Format) -> Result<FileOutput, String> {
        let mut m = Muxer::create(&path, f, None).map_err(|e| format!("impossible d'écrire dans {} : {e}", path.display()))?;
        let (tx, rx) = mpsc::channel::<Packet>();
        let bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let count = bytes.clone();
        let marks: Arc<Mutex<Vec<f32>>> = Arc::default();
        let list = marks.clone();
        let thread = std::thread::spawn(move || {
            disk::after_the_game(false);
            for p in rx {
                m.write(&p).map_err(|e| e.to_string())?;
                count.store(m.bytes(), std::sync::atomic::Ordering::Relaxed);
            }
            let list = list.hold().clone();
            m.finish(list).map_err(|e| e.to_string())
        });
        Ok(FileOutput { path, tx: Some(tx), bytes, marks, thread: Some(thread) })
    }

    pub fn send(&self, p: &Packet) {
        if let Some(t) = &self.tx {
            // Si l'écriture s'est arrêtée (disque plein), `failed` le signale.
            let _ = t.send(p.clone());
        }
    }

    pub fn failed(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| t.is_finished())
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn finish(mut self) -> Result<PathBuf, String> {
        self.tx = None;
        let n = self.thread.take().map_or(Ok(0), |t| t.join().unwrap_or_else(|_| Err("erreur interne".into())))?;
        if n == 0 {
            let _ = std::fs::remove_file(&self.path);
            return Err("aucune image reçue, le fichier est vide".into());
        }
        Ok(self.path.clone())
    }
}

/// Dernières secondes, gardées en mémoire vive par groupes commençant par une image clé.
pub struct ReplayBuffer {
    packets: VecDeque<Packet>,
    bytes: u64,
    keep: i64,
    /// Mémoire à ne pas dépasser : le jeu en a plus besoin que nous.
    max: u64,
}

fn pts(p: &Packet) -> i64 {
    match p {
        Packet::Video(v) => v.pts,
        Packet::Audio(b) => b.pts,
    }
}

fn size(p: &Packet) -> u64 {
    match p {
        Packet::Video(v) => v.sample.data.len() as u64,
        Packet::Audio(b) => b.data.len() as u64,
    }
}

fn is_key(p: &Packet) -> bool {
    matches!(p, Packet::Video(v) if v.sample.key)
}

impl ReplayBuffer {
    pub fn new(seconds: u32, max: u64) -> ReplayBuffer {
        ReplayBuffer { max, packets: VecDeque::new(), bytes: 0, keep: seconds as i64 * 1_000_000_000 }
    }

    pub fn set_seconds(&mut self, seconds: u32) {
        self.keep = seconds as i64 * 1_000_000_000;
    }

    pub fn push(&mut self, p: &Packet) {
        self.bytes += size(p);
        self.packets.push_back(p.clone());
        if !is_key(p) {
            return;
        }
        // On retire le groupe le plus ancien tant que le suivant suffit à couvrir la durée voulue, ou tant
        // que la mémoire déborde.
        let newest = pts(p);
        while let Some(next) = self.packets.iter().skip(1).position(is_key).map(|i| i + 1) {
            if newest - pts(&self.packets[next]) < self.keep && self.bytes <= self.max {
                break;
            }
            for old in self.packets.drain(..next) {
                self.bytes -= size(&old);
            }
        }
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Une image clé tous les `step`, après celle datée `after`, chacune avec les images qui la suivent :
    /// certains décodeurs en attendent plusieurs avant de rendre la première.
    pub fn glimpses(&self, after: Option<i64>, step: i64, follow: usize) -> Vec<Vec<Picture>> {
        let mut found: Vec<Vec<Picture>> = vec![];
        let (mut last, mut open) = (after, false);
        for p in &self.packets {
            let Packet::Video(p) = p else { continue };
            if p.sample.key {
                open = last.is_none_or(|l| p.pts >= l + step);
                if open {
                    last = Some(p.pts);
                    found.push(vec![]);
                }
            }
            if let Some(g) = found.last_mut().filter(|g| open && g.len() <= follow) {
                g.push(p.clone());
            }
        }
        found
    }

    pub fn seconds(&self) -> f32 {
        let first = self.packets.iter().find(|p| is_key(p)).map(pts);
        let last = self.packets.back().map(pts);
        first.zip(last).map_or(0.0, |(a, b)| ((b - a).max(0) as f32 / 1e9).min(self.keep as f32 / 1e9))
    }

    /// Copie légère (les données sont partagées), à écrire sur un autre fil.
    pub fn snapshot(&self) -> Vec<Packet> {
        self.packets.iter().cloned().collect()
    }
}

/// Retire ce qui précède la dernière image clé située avant `from`.
pub fn keep_last(packets: &mut Vec<Packet>, from: i64) {
    if let Some(i) = packets.iter().rposition(|p| is_key(p) && pts(p) <= from) {
        // Le son de cet instant est arrivé après l'image : il est plus loin dans la liste.
        packets.drain(..i);
    }
}

/// `marks` : dates des repères ; ceux d'avant le clip sont ignorés.
pub fn write_clip(path: &Path, f: &Format, packets: &[Packet], marks: &[i64]) -> Result<(), String> {
    let run = || -> std::io::Result<usize> {
        let mut m = Muxer::create(path, f, Some(CLIP_SPEED))?;
        for p in packets {
            m.write(p)?;
        }
        let first = m.first.unwrap_or(0);
        m.finish(marks.iter().filter(|t| **t >= first).map(|t| (t - first) as f32 / 1e9).collect())
    };
    match run() {
        Ok(0) => {
            let _ = std::fs::remove_file(path);
            Err("pas encore d'image à sauvegarder".into())
        }
        Ok(_) => Ok(()),
        Err(e) => Err(format!("clip non écrit : {e}")),
    }
}
