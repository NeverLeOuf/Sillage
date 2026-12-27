//! Relit une vidéo de Sillage dans la fenêtre : image, son, et déplacement exact dans le temps.
//! Le son donne l'heure ; sans sortie son, c'est l'horloge du PC.

use super::api::Thumbnail;
use super::audio::RATE;
use super::output::Picture;
use super::platform::play::{Aac, Frames, Speaker};
use super::platform::sound;
use crate::bits::Codec;
use crate::cut::{to_stream, Video};
use crate::hold::Hold;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Res<T> = Result<T, String>;

/// Remplit un tampon de son stéréo.
pub type Fill = Box<dyn FnMut(&mut [i16]) + Send>;

/// Ce que rend un décodeur quand on lui demande une image.
pub enum Next {
    /// Date donnée à l'envoi, et image réduite.
    Image(i64, Thumbnail),
    Nothing,
    End,
}

/// La fenêtre ne montre pas plus de 60 images par seconde : les autres sont décodées, puis écartées.
const STEP: i64 = 1_000_000_000 / 60;

/// Tri des images à la sortie du décodeur, avant toute copie.
#[derive(Default)]
pub struct Keep {
    from: AtomicI64,
    decoded: AtomicU32,
}

impl Keep {
    /// Vrai si l'image décodée doit être montrée.
    pub fn decoded(&self, at: i64) -> bool {
        self.decoded.fetch_add(1, Relaxed);
        let from = self.from.load(Relaxed);
        if at + 1_000_000 < from {
            return false;
        }
        self.from.store((from + STEP).max(at + 1), Relaxed);
        true
    }
}

/// Écart ajouté aux dates à chaque déplacement. Elles augmentent ainsi toujours, et le décodeur ne s'arrête pas.
const TURN: i64 = 100_000_000_000_000;
/// Images confiées d'avance au décodeur. Certains en retiennent jusqu'à seize avant d'en rendre une.
const AHEAD: u32 = 6;
const MOST: u32 = 24;

/// Les images d'une vidéo, dans l'ordre, depuis n'importe quel instant.
struct Reel {
    video: Video,
    out: (u32, u32),
    frames: Option<Frames>,
    keep: Arc<Keep>,
    turn: i64,
    /// Prochaine image à décoder, et première à rendre.
    next: usize,
    first: i64,
    sent: u32,
    ending: bool,
    ended: bool,
}

fn nanos(t: f64) -> i64 {
    (t * 1e9).round() as i64
}

impl Reel {
    fn open(path: &Path, max: (u32, u32)) -> Res<Reel> {
        let video = Video::open(path)?;
        if video.shots.is_empty() {
            return Err("cette vidéo est vide".into());
        }
        let (w, h) = (video.size.0.max(1) as f64, video.size.1.max(1) as f64);
        let k = (max.0 as f64 / w).min(max.1 as f64 / h).min(1.0);
        let even = |v: f64| ((v * k).round() as u32).max(16) & !1;
        let out = (even(w), even(h));
        Ok(Reel { video, out, frames: None, keep: Arc::default(), turn: 0, next: 0, first: 0, sent: 0, ending: false, ended: false })
    }

    /// Instant de l'image affichée à `t`.
    fn shot_at(&self, t: f64) -> usize {
        self.video.shots.partition_point(|s| s.at <= t + 0.0005).saturating_sub(1)
    }

    fn seek(&mut self, t: f64) -> f64 {
        let i = self.shot_at(t);
        let at = self.video.shots[i].at;
        let key = self.video.key_before(at);
        // Un peu plus loin dans le même groupe d'images : le décodeur continue sans revenir en arrière.
        if self.frames.is_none() || self.ending || i < self.next || key > self.next {
            if self.ending {
                self.frames = None;
            }
            (self.next, self.ending, self.ended) = (key, false, false);
            self.turn += 1;
        }
        self.first = self.turn * TURN + nanos(at);
        self.keep.from.store(self.first, Relaxed);
        at
    }

    /// Prochaine image à montrer. `None` : pas encore prête, ou la vidéo est finie.
    fn image(&mut self, wait: Duration) -> Res<Option<(f64, Thumbnail)>> {
        if self.frames.is_none() {
            (self.keep, self.sent) = (Arc::default(), 0);
            self.keep.from.store(self.first, Relaxed);
            self.frames = Some(Frames::open(self.video.codec, self.video.size, self.video.fps, self.out, self.keep.clone())?);
        }
        let Some(frames) = &mut self.frames else { return Ok(None) };
        let (limit, mut moved) = (Instant::now() + wait, Instant::now());
        let mut decoded = self.keep.decoded.load(Relaxed);
        while !self.ended {
            let left = self.next < self.video.shots.len();
            let busy = self.sent.wrapping_sub(decoded);
            // Le décodeur garde tout pour lui : il attend d'autres images avant de rendre la première.
            let stuck = moved.elapsed() > Duration::from_millis(15) && busy < MOST;
            let push = left && (busy < AHEAD || stuck);
            match frames.next(if push { Duration::ZERO } else { Duration::from_millis(3) })? {
                Next::Image(at, image) if at + 1_000_000 >= self.first => {
                    return Ok(Some(((at - self.turn * TURN) as f64 / 1e9, image)));
                }
                Next::Image(..) | Next::Nothing => {}
                Next::End => {
                    self.ended = true;
                    break;
                }
            }
            if push {
                let at = self.turn * TURN + nanos(self.video.shots[self.next].at);
                let data = self.video.unit(self.next).map_err(|e| format!("vidéo illisible : {e}"))?;
                frames.push(at, data)?;
                self.next += 1;
                self.sent = self.sent.wrapping_add(1);
            } else if !left && !self.ending {
                frames.end();
                self.ending = true;
            }
            let now = self.keep.decoded.load(Relaxed);
            if now != decoded {
                (decoded, moved) = (now, Instant::now());
            } else if moved.elapsed() > Duration::from_secs(3) {
                return Err("le décodeur ne répond plus".into());
            }
            if Instant::now() >= limit {
                break;
            }
        }
        Ok(None)
    }

    /// L'image affichée à `t`, exactement. `None` si `stop` le demande ou si la vidéo est abîmée.
    fn still(&mut self, t: f64, stop: impl Fn() -> bool) -> Res<Option<(f64, Thumbnail)>> {
        self.seek(t);
        while !self.ended && !stop() {
            if let Some(i) = self.image(Duration::from_millis(50))? {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }
}

/// `count` petites images réparties sur toute la vidéo. `each` rend faux pour arrêter.
pub fn strip(path: &Path, count: usize, height: u32, mut each: impl FnMut(Thumbnail) -> bool) -> Res<()> {
    let mut r = Reel::open(path, (height * 4, height))?;
    for i in 0..count {
        // Une image clé suffit ici, et ne demande rien d'autre à décoder.
        let key = r.video.key_before((i as f64 + 0.5) / count as f64 * r.video.seconds);
        let at = r.video.shots[key].at;
        if !r.still(at, || false)?.is_some_and(|s| each(s.1)) {
            break;
        }
    }
    Ok(())
}

/// Images confiées au décodeur après une image clé, au plus.
pub const FOLLOW: usize = MOST as usize;
/// Hauteur des petites images des derniers instants.
const SMALL: u32 = 120;

#[derive(Clone, Copy, PartialEq)]
pub struct Kind {
    pub codec: Codec,
    pub size: (u32, u32),
    pub fps: u32,
}

/// Groupes d'images encore en mémoire, après une date et espacés d'un pas.
pub type Past = dyn Fn(Option<i64>, i64) -> Option<(Kind, Vec<Vec<Picture>>)> + Send + Sync;

/// Une image des derniers instants, et le moment où elle a été filmée.
pub struct Glimpse {
    pub taken: Instant,
    pub image: Thumbnail,
}

/// Relit les derniers instants, à la demande. Tout s'arrête quand on le lâche.
pub struct Glimpses {
    pub ask: Sender<()>,
    pub out: Receiver<Glimpse>,
}

impl Glimpses {
    pub fn start(past: Arc<Past>, step: Duration, changed: impl Fn() + Send + 'static) -> Glimpses {
        let ((ask, asked), (tx, out)) = (channel(), channel());
        std::thread::spawn(move || {
            let (mut eye, mut last): (Option<Eye>, _) = (None, None);
            loop {
                match asked.recv_timeout(Duration::from_secs(10)) {
                    Ok(()) => while asked.try_recv().is_ok() {},
                    // Plus personne ne regarde : la carte récupère le décodeur.
                    Err(RecvTimeoutError::Timeout) => {
                        eye = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                let Some((kind, groups)) = past(last, step.as_nanos() as i64) else { continue };
                for g in groups {
                    let at = g[0].pts;
                    last = Some(at);
                    if eye.as_ref().is_none_or(|e| e.kind != kind) {
                        eye = match Eye::open(kind) {
                            Ok(e) => Some(e),
                            Err(e) => return crate::log!("frise sans images : {e}"),
                        };
                    }
                    let Some(e) = &mut eye else { return };
                    match e.see(&g) {
                        Ok(Some(image)) => {
                            let age = Duration::from_nanos((sound::now() - at).max(0) as u64);
                            let taken = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
                            if tx.send(Glimpse { taken, image }).is_err() {
                                return;
                            }
                            changed();
                        }
                        Ok(None) => {}
                        Err(e) => return crate::log!("frise sans images : {e}"),
                    }
                }
            }
        });
        Glimpses { ask, out }
    }
}

/// Décode une image de temps en temps, sans rouvrir le décodeur.
struct Eye {
    kind: Kind,
    frames: Frames,
    keep: Arc<Keep>,
    turn: i64,
}

impl Eye {
    fn open(kind: Kind) -> Res<Eye> {
        let keep: Arc<Keep> = Arc::default();
        let width = (SMALL * kind.size.0 / kind.size.1.max(1)).max(16) & !1;
        let frames = Frames::open(kind.codec, kind.size, kind.fps, (width, SMALL), keep.clone())?;
        Ok(Eye { kind, frames, keep, turn: 0 })
    }

    /// La première image du groupe. `None` si le décodeur n'a rien rendu.
    fn see(&mut self, group: &[Picture]) -> Res<Option<Thumbnail>> {
        self.turn += 1;
        let base = self.turn * TURN;
        self.keep.from.store(base, Relaxed);
        for (i, p) in group.iter().enumerate() {
            let headers: &[Vec<u8>] = if p.sample.key { &p.sample.headers } else { &[] };
            self.frames.push(base + p.pts - group[0].pts, to_stream(self.kind.codec, &p.sample.data, headers))?;
            let wait = if i + 1 == group.len() { Duration::from_millis(500) } else { Duration::from_millis(12) };
            let limit = Instant::now() + wait;
            while Instant::now() < limit {
                match self.frames.next(Duration::from_millis(4))? {
                    Next::Image(at, image) if at + 1_000_000 >= base => return Ok(Some(image)),
                    Next::End => return Ok(None),
                    _ => {}
                }
            }
        }
        Ok(None)
    }
}

/// Son prêt à jouer.
#[derive(Default)]
struct Queue {
    pcm: VecDeque<i16>,
    /// Échantillons stéréo pris par la sortie avant son dernier appel, et l'heure de cet appel.
    played: u64,
    last: u64,
    asked: Option<Instant>,
}

/// Le mélange de toutes les pistes, décodé à mesure.
struct Track {
    video: Video,
    aac: Aac,
    blocks: std::ops::Range<usize>,
    from: f64,
    /// Échantillons stéréo déjà rendus depuis `from`.
    fed: i64,
}

impl Track {
    fn open(path: &Path) -> Option<Track> {
        let video = Video::open(path).ok()?;
        let aac = Aac::new(video.sound_config(0)?).map_err(|e| crate::log!("lecture sans son : {e}")).ok()?;
        Some(Track { video, aac, blocks: 0..0, from: 0.0, fed: 0 })
    }

    fn seek(&mut self, t: f64) {
        // Un bloc AAC a besoin du précédent pour être juste.
        self.blocks = self.video.sound(0, t - 2.0 * 1024.0 / RATE as f64, f64::MAX);
        self.aac.reset();
        (self.from, self.fed) = (t, 0);
    }

    /// Décode jusqu'à `until`. Ce qui manque au fichier devient du silence.
    fn feed(&mut self, until: f64, volume: f32, out: &mut VecDeque<i16>) {
        let end = ((until - self.from) * RATE as f64) as i64;
        while self.fed < end {
            let Some(i) = self.blocks.next() else {
                out.extend(std::iter::repeat_n(0, (end - self.fed) as usize * 2));
                self.fed = end;
                return;
            };
            let Ok((at, block)) = self.video.sound_block(0, i) else {
                self.blocks = 0..0;
                continue;
            };
            let pcm = self.aac.decode(&block);
            let start = ((at - self.from) * RATE as f64).round() as i64 - self.aac.delay();
            // Un arrondi d'une milliseconde entre deux blocs ne doit pas faire de clic.
            let gap = if (start - self.fed).abs() < 100 && self.fed > 0 { 0 } else { start - self.fed };
            if gap > 0 {
                out.extend(std::iter::repeat_n(0, gap as usize * 2));
                self.fed += gap;
            }
            let skip = (-gap).clamp(0, pcm.len() as i64 / 2);
            out.extend(pcm[skip as usize * 2..].iter().map(|s| (*s as f32 * volume) as i16));
            self.fed += pcm.len() as i64 / 2 - skip;
        }
    }
}

/// L'heure de la lecture.
struct Clock {
    base: f64,
    /// Horloge du PC, quand aucun son ne sort.
    wall: Option<Instant>,
    opened: Instant,
    queue: Arc<Mutex<Queue>>,
    /// Le son s'arrête quand on la lâche.
    _speaker: Option<Speaker>,
}

const SILENT: Duration = Duration::from_millis(700);

impl Clock {
    fn start(base: f64, first: VecDeque<i16>, sound: bool) -> Clock {
        let queue = Arc::new(Mutex::new(Queue { pcm: first, ..Default::default() }));
        let q = queue.clone();
        let speaker = sound.then(|| {
            Speaker::open(Box::new(move |out| {
                let mut q = q.hold();
                let n = q.pcm.len().min(out.len());
                out.iter_mut().zip(q.pcm.drain(..n)).for_each(|(o, i)| *o = i);
                out[n..].fill(0);
                (q.played, q.last, q.asked) = (q.played + q.last, n as u64 / 2, Some(Instant::now()));
            }))
        });
        Clock { base, wall: (!sound).then(Instant::now), opened: Instant::now(), queue, _speaker: speaker }
    }

    fn now(&mut self) -> f64 {
        if let Some(t) = self.wall {
            return self.base + t.elapsed().as_secs_f64();
        }
        let q = self.queue.hold();
        let since = q.asked.map_or(Duration::ZERO, |t| t.elapsed());
        let part = since.as_secs_f64().min(q.last as f64 / RATE as f64);
        let t = self.base + q.played as f64 / RATE as f64 + part;
        let lost = q.asked.unwrap_or(self.opened).elapsed() > SILENT;
        drop(q);
        // Pas de sortie son, ou casque débranché : l'image continue seule.
        if lost {
            (self.base, self.wall) = (t, Some(Instant::now()));
        }
        t
    }
}

enum Order {
    /// Lit depuis l'instant affiché jusqu'à celui-ci.
    Play(f64),
    Pause,
    Seek(f64),
}

/// Ce que la fenêtre doit montrer.
#[derive(Default, Clone)]
pub struct Status {
    pub at: f64,
    pub playing: bool,
    pub error: Option<String>,
}

#[derive(Default)]
struct Screen {
    status: Status,
    image: Option<Thumbnail>,
}

/// Un lecteur ouvert. Tout s'arrête quand on le lâche.
pub struct Player {
    tx: Sender<Order>,
    screen: Arc<Mutex<Screen>>,
    /// En millièmes.
    volume: Arc<AtomicU32>,
}

impl Player {
    /// `max` : taille d'image utile. `changed` est appelé, depuis un autre fil, à chaque nouveauté.
    pub fn open(path: &Path, max: (u32, u32), volume: f32, changed: impl Fn() + Send + 'static) -> Player {
        let (tx, rx) = channel();
        let screen: Arc<Mutex<Screen>> = Arc::default();
        let level = Arc::new(AtomicU32::new((volume * 1000.0) as u32));
        let (path, s, v) = (path.to_path_buf(), screen.clone(), level.clone());
        let run = move || {
            if let Err(e) = Deck::open(&path, max, s.clone(), v).and_then(|mut d| d.run(&rx, &changed)) {
                crate::log!("lecteur : {e}");
                let mut s = s.hold();
                (s.status.playing, s.status.error) = (false, Some(e));
                drop(s);
                changed();
            }
        };
        let _ = std::thread::Builder::new().name("lecteur".into()).spawn(run);
        Player { tx, screen, volume: level }
    }

    pub fn play(&self, until: f64) {
        let _ = self.tx.send(Order::Play(until));
    }

    pub fn pause(&self) {
        let _ = self.tx.send(Order::Pause);
    }

    pub fn seek(&self, t: f64) {
        let _ = self.tx.send(Order::Seek(t));
    }

    pub fn set_volume(&self, v: f32) {
        self.volume.store((v * 1000.0) as u32, Relaxed);
    }

    /// L'état, et la nouvelle image s'il y en a une.
    pub fn look(&self) -> (Status, Option<Thumbnail>) {
        let mut s = self.screen.hold();
        (s.status.clone(), s.image.take())
    }
}

/// Le fil du lecteur.
struct Deck {
    reel: Reel,
    track: Option<Track>,
    screen: Arc<Mutex<Screen>>,
    volume: Arc<AtomicU32>,
}

impl Deck {
    fn open(path: &Path, max: (u32, u32), screen: Arc<Mutex<Screen>>, volume: Arc<AtomicU32>) -> Res<Deck> {
        Ok(Deck { reel: Reel::open(path, max)?, track: Track::open(path), screen, volume })
    }

    fn show(&self, at: f64, playing: bool, image: Option<Thumbnail>) {
        let mut s = self.screen.hold();
        (s.status.at, s.status.playing) = (at, playing);
        if image.is_some() {
            s.image = image;
        }
    }

    fn start(&mut self, t: f64) -> Clock {
        let mut first = VecDeque::new();
        let volume = self.volume.load(Relaxed) as f32 / 1000.0;
        if let Some(s) = &mut self.track {
            s.seek(t);
            s.feed(t + 0.3, volume, &mut first);
        }
        Clock::start(t, first, self.track.is_some())
    }

    /// S'arrête quand la fenêtre a lâché le lecteur.
    fn run(&mut self, orders: &Receiver<Order>, changed: &dyn Fn()) -> Res<()> {
        let length = self.reel.video.seconds;
        let (mut at, mut until) = (0.0f64, None);
        let mut wanted = Some(0.0);
        let mut clock: Option<Clock> = None;
        let mut ready: VecDeque<(f64, Thumbnail)> = VecDeque::new();
        loop {
            // En pause, le fil dort jusqu'au prochain ordre.
            let idle = wanted.is_none() && until.is_none();
            let mut first = if idle { Some(orders.recv().map_err(|_| String::new())) } else { None };
            loop {
                let order = match first.take() {
                    Some(Ok(o)) => o,
                    Some(Err(_)) => return Ok(()),
                    None => match orders.try_recv() {
                        Ok(o) => o,
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(_) => return Ok(()),
                    },
                };
                match order {
                    Order::Play(end) => until = Some(end.min(length)),
                    Order::Pause => until = None,
                    // Seul le dernier endroit demandé compte : la souris va plus vite que le décodeur.
                    Order::Seek(t) => wanted = Some(t.clamp(0.0, length)),
                }
            }
            if let Some(t) = wanted.take() {
                clock = None;
                ready.clear();
                let image = self.reel.still(t, || false)?;
                at = t;
                self.show(at, until.is_some(), image.map(|i| i.1));
                changed();
                continue;
            }
            let Some(end) = until else {
                if clock.take().is_some() {
                    self.show(at, false, None);
                    changed();
                }
                continue;
            };
            if clock.is_none() {
                clock = Some(self.start(at));
                self.show(at, true, None);
            }
            let Some(c) = &mut clock else { continue };
            at = c.now().max(at);
            if at >= end {
                // Le compteur s'arrête pile à la fin, même si la dernière image a commencé un peu avant.
                (at, until, clock) = (end, None, None);
                self.show(at, false, ready.drain(..).rfind(|r| r.0 <= end).map(|r| r.1));
                changed();
                continue;
            }
            if let Some(s) = self.track.as_mut().filter(|_| c.wall.is_none()) {
                let volume = self.volume.load(Relaxed) as f32 / 1000.0;
                let mut more = VecDeque::new();
                s.feed(at + 0.3, volume, &mut more);
                c.queue.hold().pcm.append(&mut more);
            }
            let due = ready.iter().take_while(|r| r.0 <= at).count();
            let image = ready.drain(..due).next_back();
            // Un PC trop lent pour tout décoder saute un passage au lieu de prendre du retard sur le son.
            let late = image.as_ref().is_some_and(|i| at - i.0 > 1.0);
            if image.is_some() {
                self.show(at, true, image.map(|i| i.1));
                changed();
            }
            if late {
                self.reel.seek(at);
            } else if ready.len() < 4 && !self.reel.ended {
                ready.extend(self.reel.image(Duration::from_millis(4))?);
            } else {
                let next = ready.front().map_or(0.01, |r| r.0 - at);
                std::thread::sleep(Duration::from_secs_f64(next.clamp(0.001, 0.01)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_sixty_images_per_second_at_most() {
        let kept = |fps: i64, from: i64| {
            let k = Keep::default();
            k.from.store(from, Relaxed);
            (0..fps).filter(|i| k.decoded(i * 1_000_000_000 / fps)).count()
        };
        assert_eq!([30, 60, 120, 240].map(|f| kept(f, 0)), [30, 60, 60, 60]);
        assert!((59..=61).contains(&kept(144, 0)));
        assert_eq!(kept(60, 500_000_000), 30);
    }

    /// Relit deux images clés d'une mémoire de clips, sans fichier. Décodeur logiciel, comme les autres.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn lecteur_relit_les_derniers_instants() {
        use crate::bits::Sample;
        use crate::engine::output::{Packet, ReplayBuffer};
        let path = numbered(120, 960);
        let mut v = Video::open(&path).unwrap();
        let mut r = ReplayBuffer::new(60, u64::MAX);
        for i in 0..v.shots.len() {
            // `unit` rend de l'Annex B avec ses en-têtes : on refait ce que l'encodeur donnait.
            let sample = crate::bits::to_sample(Codec::H264, &v.unit(i).unwrap());
            let pts = nanos(v.shots[i].at) + 5_000_000_000;
            r.push(&Packet::Video(Picture { pts, sample: Arc::new(Sample { key: v.shots[i].key, ..sample }) }));
        }
        let step = 4_000_000_000;
        let kind = Kind { codec: Codec::H264, size: (640, 360), fps: 120 };
        let mut eye = Eye::open(kind).unwrap();
        let groups = r.glimpses(None, step, FOLLOW);
        assert_eq!(groups.iter().map(|g| g[0].pts / 1_000_000_000).collect::<Vec<_>>(), [5, 9]);
        for (g, n) in groups.iter().zip([0, 480]) {
            assert!(is_number(&eye.see(g).unwrap().unwrap(), n), "image {n}");
        }
        assert!(r.glimpses(Some(9_000_000_000), step, FOLLOW).is_empty());
        std::fs::remove_file(path).unwrap();
    }

    /// Une vidéo dont chaque image est un gris différent : son gris dit son numéro.
    #[cfg(target_os = "linux")]
    fn numbered(fps: u32, count: usize) -> std::path::PathBuf {
        use crate::bits::{to_sample, Codec};
        let path = std::env::temp_dir().join(format!("sillage-lecture-{}-{fps}-{count}", std::process::id()));
        let source = format!("nullsrc=s=640x360:r={fps},geq=lum='16+mod(N*7,210)':cb=128:cr=128");
        let args = ["-c:v", "libx264", "-preset", "ultrafast", "-bf", "0", "-g", &(fps * 2).to_string(), "-bsf:v", "h264_metadata=aud=insert", "-f", "h264"].map(String::from);
        let raw = path.with_extension("h264");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &source, "-frames:v", &count.to_string()])
            .args(args)
            .arg(&raw)
            .status()
            .unwrap();
        assert!(ok.success());
        let d = std::fs::read(&raw).unwrap();
        let at: Vec<usize> = (0..d.len()).filter(|&i| d[i..].starts_with(&[0, 0, 0, 1, 9])).chain([d.len()]).collect();
        let mut w = crate::mp4::Mp4Writer::new(std::fs::File::create(&path).unwrap(), Codec::H264, 640, 360, fps);
        at.windows(2).for_each(|p| w.push(to_sample(Codec::H264, &d[p[0]..p[1]])).unwrap());
        assert_eq!(w.finish().unwrap().0 as usize, count);
        let _ = std::fs::remove_file(raw);
        path
    }

    #[cfg(target_os = "linux")]
    fn is_number(i: &Thumbnail, n: usize) -> bool {
        let gray = (n * 7 % 210) as f64 * 255.0 / 219.0;
        (i.rgba[(i.width * i.height / 2 * 4) as usize] as f64 - gray).abs() < 4.0
    }

    /// Décodeur logiciel : FAUSSE_CARTE=1 cargo test lecteur -- --ignored
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn lecteur_montre_la_bonne_image() {
        let path = numbered(120, 600);
        let mut r = Reel::open(&path, (320, 180)).unwrap();
        assert_eq!(r.out, (320, 180));
        // En avant, en arrière, une image plus loin, la dernière, puis encore en arrière.
        for n in [0, 300, 301, 302, 17, 599, 240, 239, 598, 5] {
            let (at, i) = r.still(n as f64 / 120.0 + 0.001, || false).unwrap().unwrap();
            assert!((at - n as f64 / 120.0).abs() < 0.0001, "{n} : {at}");
            assert!(is_number(&i, n), "image {n}");
        }
        // À la suite, une image sur deux : 60 par seconde.
        r.seek(1.0);
        for k in 0..100 {
            let i = loop {
                if let Some(i) = r.image(Duration::from_millis(50)).unwrap() {
                    break i;
                }
            };
            assert!(is_number(&i.1, 120 + k * 2), "image {k} à {}", i.0);
        }
        let mut count = 0;
        strip(&path, 8, 45, |t| {
            count += (t.height == 44 || t.height == 45) as u32;
            true
        })
        .unwrap();
        assert_eq!(count, 8);

        // Le lecteur entier, sans son : la lecture suit l'horloge et s'arrête à la fin du passage.
        let p = Player::open(&path, (320, 180), 1.0, || {});
        p.seek(2.0);
        p.play(3.0);
        let (start, mut seen, mut last) = (Instant::now(), 0, 0.0);
        loop {
            let (s, image) = p.look();
            assert_eq!(s.error, None);
            assert!(s.at >= last || s.at < 0.001);
            last = s.at;
            seen += image.is_some() as u32;
            if !s.playing && s.at >= 3.0 {
                break;
            }
            assert!(start.elapsed().as_secs_f32() < 4.0, "à {}", s.at);
            std::thread::sleep(Duration::from_millis(3));
        }
        assert!(start.elapsed().as_secs_f32() > 0.95 && seen > 30, "{seen} images en {:?}", start.elapsed());
        std::fs::remove_file(path).unwrap();
    }

    /// Le bip écrit à 1,000 s sort à 1,000 s, même en commençant juste avant.
    #[test]
    fn lecteur_joue_le_son_au_bon_moment() {
        let dir = std::env::var("STREAMS").unwrap_or("/tmp/s".into());
        crate::tests::write_sync_videos("a-lire", "a-lire-clip");
        let mut t = Track::open(format!("{dir}/a-lire.mp4").as_ref()).unwrap();
        for from in [0.0, 0.5, 0.987] {
            let mut pcm = VecDeque::new();
            t.seek(from);
            t.feed(from + 0.2, 1.0, &mut pcm);
            t.feed(from + 1.5, 1.0, &mut pcm);
            assert!(pcm.len() as f64 / 2.0 >= 1.5 * RATE as f64);
            let first = pcm.iter().position(|s| s.abs() > 3000).unwrap() / 2;
            let at = from + first as f64 / RATE as f64;
            // Le bip lui-même est posé à quelques millisecondes près, voir tests/calage.sh.
            assert!((at - 1.0).abs() < 0.015, "depuis {from} : {at}");
        }
    }
}
