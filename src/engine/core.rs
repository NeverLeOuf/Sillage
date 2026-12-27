//! Chef d'orchestre : reçoit les commandes, lance et arrête la capture, tient [`State`] à jour.
//!
//! Une seule capture tourne, tant qu'une sortie en a besoin (enregistrement, clips ou stream).
//!
//! Ce fil n'attend jamais : ouvrir la capture, brancher un encodeur ou finir un fichier se fait sur un autre
//! fil, qui répond par un [`Msg`]. Une commande arrivée trop tôt est gardée dans `waiting`, puis rejouée.

use crate::hold::Hold;
use super::api::*;
use super::audio::{Block, Listen, Mixer, Sink, Tracks, MIC_TAIL};
use super::live::Live;
use super::modes::{self, Pc};
use super::check;
use super::play::{self, Kind};
use super::output::{keep_last, write_clip, FileOutput, Format, Packet, Picture, ReplayBuffer};
use super::platform::{self, camera, desktop, remote, sound};
use super::scene::{plain, Stage};
use super::share_video;
use super::video::{output_size, preview_size, PREVIEW_FPS, write_png, EncoderSpec, GpuTime, Rate, Shape};
use super::Engine;
use crate::bits::Codec;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Retard du son sur l'image : attente du mélangeur, plus un bloc AAC.
const LATE_SOUND: Duration = Duration::from_millis(220);

type Res<T> = Result<T, String>;

pub enum Msg {
    User(Command),
    Chosen(Res<(SavedSource, Option<Thumbnail>)>),
    /// Le numéro évite de confondre une capture arrêtée avec la suivante.
    CaptureLost(u64, String),
    SoundLost(String),
    Opened(Box<Opened>),
    /// Un encodeur est prêt, ou n'a pas pu démarrer. Le numéro est celui de `Slot`.
    Added(Which, u64, Arc<platform::video::Capture>, Res<platform::video::Branch>),
    /// Un encodeur est tombé. Les autres sorties continuent.
    BranchLost(Which, u64, String),
    /// Un enregistrement est écrit jusqu'au bout.
    Recorded(Res<PathBuf>),
    Pc(Gpu, Option<u32>),
    Uploaded(Upload),
    ClipSaved(Res<PathBuf>),
    ImageSaved(Res<PathBuf>),
    Exported(Res<PathBuf>),
    Keys(platform::Keys),
    Pressed(Action, bool),
    /// Ordre venu d'un autre lancement de Sillage.
    Remote(String),
    Checked(SavedSource, Res<Bench>),
    Sounds(Vec<Device>, Vec<String>),
    Cameras(Vec<Device>),
    CameraLost(String),
    /// Une nouvelle image d'aperçu est prête : il suffit de prévenir l'interface.
    Preview,
    PreviewLost(u64, String),
    Shared(Res<PathBuf>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Which {
    /// Enregistrement et derniers instants.
    Local,
    Live,
}

pub struct Opened {
    number: u64,
    saved: SavedSource,
    session: Res<Session>,
    warning: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSource {
    pub kind: SourceKind,
    /// Permet de retrouver la même source sans redemander. Son contenu dépend du système.
    pub token: Option<String>,
    /// Ce que l'interface affiche.
    #[serde(default)]
    pub name: Option<String>,
}

/// Durée d'un bloc de son, en nanosecondes.
const BLOCK_NS: i64 = 1024 * 1_000_000_000 / 48_000;

/// Un fichier en cours d'écriture.
struct Take {
    id: u64,
    /// Numéro de la capture qui le nourrit.
    from: u64,
    file: FileOutput,
    /// Arrêt demandé à cet instant : l'image s'arrête là, le son en retard finit d'arriver.
    end: Option<i64>,
    cut: Cut,
    last: Option<i64>,
    lost: u64,
}

impl Take {
    fn video(&mut self, p: &Picture, step: i64) {
        if self.end.is_some_and(|end| p.pts > end) {
            return;
        }
        if let Some(l) = self.last.replace(p.pts) {
            self.lost += ((p.pts - l + step / 2) / step - 1).max(0) as u64;
        }
        if let Some(p) = self.cut.video(p, step) {
            self.file.send(&Packet::Video(p));
        }
    }
}

/// Distribue les paquets encodés. Appelé par les fils de capture, jamais par l'interface.
#[derive(Default)]
struct Hub {
    take: Option<Take>,
    /// Enregistrements arrêtés dont le son finit d'arriver.
    tails: Vec<Take>,
    /// Numéro de la capture en cours.
    now: u64,
    replay: Option<ReplayBuffer>,
    /// Ce que contiennent les clips, pour les relire.
    kind: Option<Kind>,
    /// Dates des repères encore couverts par les clips.
    marks: Vec<i64>,
    live: Option<Arc<Live>>,
    images: u64,
    seen: Option<Instant>,
}

/// Position dans le fichier en cours, en tenant compte des pauses.
#[derive(Default)]
struct Cut {
    first: Option<i64>,
    /// Date de la dernière image écrite.
    last: i64,
    /// Durée totale des pauses finies.
    skipped: i64,
    paused: bool,
    /// En pause, ou reprise demandée mais pas encore d'image clé.
    waiting: bool,
    /// Blocs de son retirés de chaque piste.
    dropped: [i64; 4],
}

impl Cut {
    /// Rend l'image à écrire, datée comme si la pause n'avait pas existé.
    fn video(&mut self, p: &Picture, step: i64) -> Option<Picture> {
        if self.waiting {
            if self.paused || !p.sample.key {
                return None;
            }
            self.skipped += p.pts - self.last - step;
            self.waiting = false;
        }
        if self.first.is_none() && p.sample.key {
            self.first = Some(p.pts);
        }
        self.last = p.pts;
        Some(Picture { pts: p.pts - self.skipped, sample: p.sample.clone() })
    }

    /// Le son est continu : on en retire autant que d'image, au bloc près, pour rester calé.
    fn audio(&mut self, b: &Block) -> bool {
        let drop = if self.waiting && b.pts > self.last { true } else { self.dropped[b.track] < (self.skipped + BLOCK_NS / 2) / BLOCK_NS };
        self.dropped[b.track] += drop as i64;
        !drop
    }

    fn seconds(&self) -> f32 {
        self.first.map_or(0.0, |f| (self.last - f - self.skipped).max(0) as f32 / 1e9)
    }
}

impl Hub {
    fn takes(&mut self, from: u64) -> impl Iterator<Item = &mut Take> {
        self.take.iter_mut().chain(&mut self.tails).filter(move |t| t.from == from)
    }

    fn local(&mut self, from: u64, p: Picture, fps: u32) {
        self.takes(from).for_each(|t| t.video(&p, 1_000_000_000 / fps as i64));
        if from != self.now {
            return;
        }
        self.seen = Some(Instant::now());
        self.images += 1;
        if let Some(r) = &mut self.replay {
            r.push(&Packet::Video(p));
        }
    }

    fn audio(&mut self, from: u64, b: Block) {
        let p = Packet::Audio(b.clone());
        for t in self.takes(from) {
            if t.cut.audio(&b) {
                t.file.send(&p);
            }
        }
        if from != self.now {
            return;
        }
        if let (0, Some(l)) = (b.track, &self.live) {
            l.audio(&b);
        }
        if let Some(r) = &mut self.replay {
            r.push(&p);
        }
    }
}

/// Place d'un encodeur dans la capture.
enum Slot {
    Off,
    /// En train de démarrer sur un autre fil.
    Adding(u64),
    On(u64, platform::video::Branch),
}

impl Slot {
    fn id(&self) -> Option<u64> {
        match self {
            Slot::Off => None,
            Slot::Adding(id) | Slot::On(id, _) => Some(*id),
        }
    }
}

/// Une image demandée à la capture, à attendre sur un autre fil.
struct Grab {
    capture: Arc<platform::video::Capture>,
    branch: platform::video::Branch,
    image: mpsc::Receiver<Arc<Thumbnail>>,
}

impl Grab {
    fn wait(self) -> Option<Arc<Thumbnail>> {
        let image = self.image.recv_timeout(Duration::from_secs(1));
        self.capture.remove(self.branch);
        image.ok()
    }
}

struct Session {
    number: u64,
    capture: Arc<platform::video::Capture>,
    /// Réglages d'image et de son fixés au lancement.
    fixed: Fixed,
    local: Slot,
    live: Slot,
    preview: Option<platform::video::Branch>,
    /// L'aperçu a été demandé sur la carte.
    preview_gpu: bool,
    format: Format,
    mixer: Arc<Mutex<Mixer>>,
    /// `None` : la capture va directement à l'encodeur.
    stage: Option<Stage>,
    stop: Arc<AtomicBool>,
    mix: Option<std::thread::JoinHandle<()>>,
    sink: Sink,
    /// Toujours présent, sauf pendant un changement de micro.
    sound: Option<sound::Sound>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Ferme les caméras tout de suite.
        self.stage.iter().for_each(Stage::clear);
        if let Some(t) = self.mix.take() {
            let _ = t.join();
        }
    }
}

type Fixed = (u32, Option<u32>, bool, bool, [bool; 3]);

fn fixed(s: &Settings) -> Fixed {
    (s.fps, s.max_height, plain(&s.scenes), s.separate_tracks, s.audio.map(|a| a.enabled))
}

struct Core {
    state: Arc<Mutex<State>>,
    tx: mpsc::Sender<Msg>,
    hub: Arc<Mutex<Hub>>,
    session: Option<Session>,
    number: u64,
    source: Option<SavedSource>,
    /// Une capture est en train de s'ouvrir.
    opening: bool,
    /// Commandes à rejouer quand la capture ou l'encodeur sera prêt.
    waiting: Vec<Command>,
    /// Fils à attendre avant de quitter.
    workers: Vec<std::thread::JoinHandle<()>>,
    /// Numéro du dernier encodeur ou fichier.
    ids: u64,
    pc: Pc,
    /// Dernier redémarrage de l'encodeur après une panne.
    restarted: Option<Instant>,
    /// L'image copiée par le processeur a déjà été signalée.
    warned: bool,
    /// Aperçu voulu par l'interface.
    watch: Option<Preview>,
    /// La carte n'a pas su partager ses images avec la fenêtre : on ne réessaie plus.
    no_share: bool,
    preview: Arc<Mutex<Option<Arc<PreviewFrame>>>>,
    last_image: Arc<Mutex<Option<Arc<Thumbnail>>>>,
    keys: platform::Shortcuts,
    /// La touche « parler » est enfoncée.
    talking: bool,
    /// Stream d'essai, que personne ne voit.
    testing: bool,
    /// Dernière mesure : quand, processeur, circuit vidéo, images.
    usage: Option<(Instant, f64, Option<GpuTime>, u64)>,
}

pub fn start(on_change: impl Fn() + Send + 'static) -> Engine {
    let settings: Settings = load("reglages.json").unwrap_or_default();
    let source: Option<SavedSource> = load("source.json");
    let shown = source.as_ref().map(|s| Source { kind: s.kind, name: s.name.clone(), size: None, max_fps: None, direct: None, thumbnail: None });
    let state = Arc::new(Mutex::new(State { settings, source: shown, ..Default::default() }));
    let (tx, rx) = mpsc::channel();
    let (a, b) = (tx.clone(), tx.clone());
    let keys = platform::shortcuts(
        state.hold().settings.keys.clone(),
        move |keys| {
            let _ = a.send(Msg::Keys(keys));
        },
        move |action, down| {
            let _ = b.send(Msg::Pressed(action, down));
        },
    );
    let a = tx.clone();
    remote::listen(move |w| {
        let _ = a.send(Msg::Remote(w.into()));
    });
    let preview: Arc<Mutex<Option<Arc<PreviewFrame>>>> = Default::default();
    let last_image: Arc<Mutex<Option<Arc<Thumbnail>>>> = Default::default();
    let hub: Arc<Mutex<Hub>> = Default::default();
    let h = hub.clone();
    // Seule la copie des adresses se fait sous le verrou : les données sont partagées.
    let past = move |after, step| {
        let h = h.hold();
        Some((h.kind?, h.replay.as_ref()?.glimpses(after, step, play::FOLLOW)))
    };
    let engine = Engine { tx: tx.clone(), state: state.clone(), preview: preview.clone(), last_image: last_image.clone(), past: Some(Arc::new(past)), thread: Default::default() };
    let thread = std::thread::Builder::new().name("moteur".into()).spawn(move || {
        let upload: Option<Upload> = load("debit.json");
        // En attendant la vraie carte, qui peut mettre un instant à répondre.
        let pc = Pc { codecs: Codec::ALL.into(), height: 1080, upload: upload.as_ref().map(|u| u.kbps) };
        let mut c = Core {
            state, tx, hub, session: None, number: 0, source, opening: false, waiting: vec![], workers: vec![], ids: 0, pc,
            restarted: None, warned: false, watch: None, no_share: false, preview, last_image, keys, talking: false, testing: false, usage: None,
        };
        c.edit(|s| s.upload = upload);
        let t = c.tx.clone();
        std::thread::spawn(move || {
            let _ = t.send(Msg::Pc(platform::gpu(), platform::screen_height()));
        });
        let mut next = Instant::now();
        loop {
            // Sans personne pour regarder, deux passages par seconde suffisent.
            let turn = Duration::from_millis(if c.watch.is_some() { 90 } else { 500 });
            let wait = if c.session.is_some() { turn } else { Duration::from_secs(5) };
            match rx.recv_timeout(wait) {
                Ok(Msg::User(Command::Quit)) => {
                    c.quit();
                    // Les derniers fichiers finis pendant l'arrêt.
                    rx.try_iter().filter(|m| matches!(m, Msg::Recorded(_) | Msg::ClipSaved(_))).for_each(|m| c.handle(m));
                    on_change();
                    return;
                }
                Ok(m) => c.survive(|c| c.handle(m)),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(_) => {}
            }
            if Instant::now() >= next {
                c.survive(Core::refresh);
                next = Instant::now() + turn;
            }
            on_change();
        }
    });
    *engine.thread.hold() = thread.ok();
    engine
}

fn load<T: for<'a> Deserialize<'a>>(name: &str) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(crate::home().join(name)).ok()?).ok()
}

/// Lisible par l'utilisateur seul : ces fichiers contiennent la clé de stream et le jeton de partage.
fn save(name: &str, v: &impl Serialize) -> Res<()> {
    use std::io::Write;
    let path = crate::home().join(name);
    let part = path.with_extension("part");
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    let write = || {
        let mut o = std::fs::OpenOptions::new();
        o.create(true).write(true).truncate(true);
        // Sous Windows, le dossier de l'utilisateur est déjà privé.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(&part)?.write_all(text.as_bytes())?;
        std::fs::rename(&part, &path)
    };
    write().map_err(|e| format!("réglages non enregistrés : {e}"))
}

/// Date contenue dans un nom donné par Sillage (« Clip 2026-12-25 21-46-03.mp4 »), sinon `None`.
pub fn video_stamp(name: &str) -> Option<&str> {
    let s = name.strip_suffix(".mp4")?;
    let s = s.strip_prefix("Sillage ").or(s.strip_prefix("Clip "))?;
    let stamp = s.get(..19)?;
    let shape = stamp.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect::<String>() == "0000-00-00 00-00-00";
    let rest = &s[19..];
    let copy = rest.strip_prefix(" (").and_then(|r| r.strip_suffix(')')).is_some_and(|n| n.parse::<u32>().is_ok());
    (shape && (rest.is_empty() || copy)).then_some(stamp)
}

/// Mémoire laissée aux derniers instants : un huitième de celle du PC, 4 Go au plus.
fn replay_memory() -> u64 {
    (platform::disk::memory() / 8).clamp(256 << 20, 4 << 30)
}

fn listen(s: &Settings) -> Listen {
    Listen { mic: s.mic.clone(), voice: s.voice_app.clone() }
}

fn hear(what: Listen, sink: Sink, tx: mpsc::Sender<Msg>) -> sound::Sound {
    sound::Sound::start(what, sink, move |e| {
        let _ = tx.send(Msg::SoundLost(e));
    })
}

fn rate(s: &Settings) -> Rate {
    match (s.quality, s.qp) {
        (Quality::Custom, _) => Rate::Constant(s.record_kbps),
        (_, Some(q)) => Rate::Quality(q as u32),
        (Quality::Low, _) => Rate::Quality(30),
        (Quality::Medium, _) => Rate::Quality(25),
        (Quality::High, _) => Rate::Quality(21),
        (Quality::VeryHigh, _) => Rate::Quality(17),
    }
}

/// Fait `f` sans laisser une panne interne s'échapper.
fn guard<T>(f: impl FnOnce() -> Res<T>) -> Res<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err("panne interne".into()))
}

/// Ouvre la capture et le son. Peut attendre longtemps la réponse du bureau.
fn open(number: u64, set: &Settings, saved: &mut SavedSource, hub: &Arc<Mutex<Hub>>, tx: &mpsc::Sender<Msg>) -> Res<(Session, Option<String>)> {
    let mut stage = (!plain(&set.scenes)).then(Stage::default);
    let shape = Shape { fps: set.fps, max_height: set.max_height, stage: stage.clone() };
    let t = tx.clone();
    let lost = move |e| drop(t.send(Msg::CaptureLost(number, e)));
    let mut warning = None;
    let mut capture = platform::open(saved, shape.clone(), |l| crate::log_line(&l), lost.clone());
    if let (Err(e), Some(_)) = (&capture, &stage) {
        // Mieux vaut le jeu seul que rien du tout.
        let e = e.clone();
        capture = platform::open(saved, Shape { stage: None, ..shape }, |l| crate::log_line(&l), lost);
        if capture.is_ok() {
            stage = None;
            warning = Some(format!("Les calques de la scène sont impossibles sur ce PC ({e}). Seul le jeu est filmé."));
        }
    }
    let capture = Arc::new(capture?);
    let i = capture.info.clone();
    let mut tracks = Tracks::new(&set.audio, set.separate_tracks)?;
    let format = Format { codec: set.codec, width: i.width, height: i.height, fps: set.fps, audio: tracks.describe() };
    let mixer = Arc::new(Mutex::new(Mixer::new(sound::now(), set.audio)));
    mixer.hold().denoise(set.mic_denoise);
    let m = mixer.clone();
    let sink: Sink = Arc::new(move |t, at, pcm: &[f32]| m.hold().push(t, at, pcm));
    let sound = Some(hear(listen(set), sink.clone(), tx.clone()));
    let stop = Arc::new(AtomicBool::new(false));
    let (m, s, hub) = (mixer.clone(), stop.clone(), hub.clone());
    let mix = std::thread::Builder::new().name("mélange".into()).spawn(move || {
        while !s.load(Ordering::Relaxed) {
            let (next, wait) = {
                let (mut m, now) = (m.hold(), sound::now());
                (m.pull(now), m.wait(now))
            };
            match next {
                Some((pts, pcm)) => {
                    let blocks = tracks.encode(pts, &pcm);
                    let mut hub = hub.hold();
                    blocks.into_iter().for_each(|b| hub.audio(number, b));
                }
                // Réveillé une fois par bloc, pas plus.
                None => std::thread::sleep(wait),
            }
        }
    });
    let session = Session {
        number, capture, fixed: fixed(set), local: Slot::Off, live: Slot::Off, preview: None, preview_gpu: false, format, mixer, stage, stop,
        mix: mix.ok(), sink, sound,
    };
    Ok((session, warning))
}

impl Core {
    /// Une panne dans une commande est signalée, et le moteur continue.
    fn survive(&mut self, f: impl FnOnce(&mut Core)) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self))).is_err() {
            self.alert(Level::Error, "Panne interne pendant la dernière action. Le reste continue.");
        }
    }

    /// Fait un travail long sur un autre fil. Il sera attendu avant de quitter.
    fn work(&mut self, f: impl FnOnce() + Send + 'static) {
        self.workers.retain(|w| !w.is_finished());
        self.workers.push(std::thread::spawn(f));
    }

    fn next_id(&mut self) -> u64 {
        self.ids += 1;
        self.ids
    }

    /// Garde une commande pour plus tard, une seule fois.
    fn later(&mut self, c: Option<&Command>) {
        if let Some(c) = c {
            if !self.waiting.iter().any(|w| std::mem::discriminant(w) == std::mem::discriminant(c)) {
                self.waiting.push(c.clone());
            }
        }
    }

    fn waits(&self, f: impl Fn(&Command) -> bool) -> bool {
        self.waiting.iter().any(f)
    }

    fn resume(&mut self) {
        for c in std::mem::take(&mut self.waiting) {
            self.handle(Msg::User(c));
        }
    }

    /// Vrai si la capture tourne. Sinon elle s'ouvre, et `c` sera rejouée ensuite.
    fn ready(&mut self, c: Option<&Command>) -> Res<bool> {
        if self.session.is_some() {
            return Ok(true);
        }
        let saved = self.source.clone().ok_or("choisissez d'abord le jeu ou l'écran à enregistrer")?;
        if self.edit(|s| s.check.as_ref().is_some_and(|c| c.running)) {
            return Err("attendez la fin du test du PC".into());
        }
        self.later(c);
        if self.opening {
            return Ok(false);
        }
        self.opening = true;
        self.number += 1;
        self.hub.hold().now = self.number;
        self.edit(|s| s.busy = true);
        let (number, set, hub, tx) = (self.number, self.settings(), self.hub.clone(), self.tx.clone());
        // Pas dans `work` : le bureau peut attendre l'utilisateur pour toujours.
        std::thread::spawn(move || {
            let mut saved = saved;
            let r = guard(|| open(number, &set, &mut saved, &hub, &tx));
            let (session, warning) = r.map_or_else(|e| (Err(e), None), |(s, w)| (Ok(s), w));
            let _ = tx.send(Msg::Opened(Box::new(Opened { number, saved, session, warning })));
        });
        Ok(false)
    }

    fn opened(&mut self, o: Opened) -> Res<()> {
        self.opening = false;
        self.edit(|s| s.busy = false);
        // Même après un échec, le jeton a pu changer.
        let _ = save("source.json", &o.saved);
        let name = o.saved.name.clone();
        self.source = Some(o.saved);
        let s = match o.session {
            Ok(s) => s,
            Err(e) => {
                let asked = !std::mem::take(&mut self.waiting).is_empty();
                self.edit(|s| s.preview = false);
                if asked {
                    return Err(e);
                }
                self.alert(Level::Warning, format!("Pas d'aperçu : {e}."));
                return Ok(());
            }
        };
        debug_assert_eq!(o.number, self.number);
        let i = s.capture.info.clone();
        let set = self.settings();
        self.pc.height = i.source_height;
        self.plan();
        if s.fixed != fixed(&self.settings()) {
            // Réglages changés entre-temps : on recommence avec les bons.
            self.close(s);
            self.session = None;
            return self.ready(None).map(|_| ());
        }
        self.edit(|s| {
            if let Some(src) = &mut s.source {
                src.name = name;
                (src.size, src.max_fps, src.direct) = (Some((i.width, i.height)), i.max_fps, Some(i.direct));
            }
        });
        if let Some(w) = o.warning {
            self.alert(Level::Warning, w);
        } else if !i.direct && !self.warned {
            self.warned = true;
            self.alert(Level::Warning, "L'image passe par le processeur au lieu de rester sur la carte : filmer coûtera plus de FPS. « Tester mon PC », dans Réglages, dit pourquoi.");
        } else if let Some(hz) = i.max_fps.filter(|hz| hz + 1.0 < set.fps as f64) {
            self.alert(Level::Warning, format!("L'écran est réglé sur {hz:.0} Hz : la vidéo à {} images/s contiendra des images répétées.", set.fps));
        }
        self.session = Some(s);
        self.open_mic();
        self.show_scene();
        self.show_preview();
        self.resume();
        self.release();
        Ok(())
    }

    /// Ferme une capture sans faire attendre, une fois ses fichiers finis.
    fn close(&mut self, s: Session) {
        let hub = self.hub.clone();
        self.work(move || {
            let limit = Instant::now() + Duration::from_secs(3);
            while hub.hold().tails.iter().any(|t| t.from == s.number) && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(20));
            }
            drop(s);
        });
    }

    /// Recalcule tout ce qui dépend du PC : réglages du mode, liste des modes, stream.
    fn plan(&mut self) {
        let pc = self.pc.clone();
        self.edit(|s| {
            modes::apply(&mut s.settings, &pc);
            s.modes = if s.gpu.as_ref().is_some_and(|g| g.problem.is_none()) { modes::list(&pc) } else { vec![] };
            if s.stream.is_none() {
                s.stream_plan = Some(modes::stream(&s.settings, &pc));
            }
        });
    }

    fn edit<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.hold())
    }

    fn settings(&self) -> Settings {
        self.edit(|s| s.settings.clone())
    }

    fn alert(&self, level: Level, text: impl Into<String>) {
        let text = text.into();
        crate::log_line(&format!("[{level:?}] {text}"));
        self.edit(|s| s.alert = Some(Alert { level, text }));
    }

    fn handle(&mut self, m: Msg) {
        let r = match m {
            Msg::User(c) => self.command(c),
            Msg::Opened(o) => self.opened(*o),
            Msg::Added(which, id, capture, r) => self.added(which, id, capture, r),
            Msg::BranchLost(which, id, why) => {
                self.branch_lost(which, id, &why);
                Ok(())
            }
            Msg::Recorded(r) => {
                self.release();
                r.map(|path| {
                    self.make_room(&path);
                    self.edit(|s| s.last_recording = Some(path));
                })
            }
            Msg::Pc(gpu, height) => {
                if !gpu.codecs.is_empty() {
                    self.pc.codecs.clone_from(&gpu.codecs);
                }
                if let (Some(h), None) = (height, &self.session) {
                    self.pc.height = h;
                }
                self.edit(|s| s.gpu = Some(gpu));
                self.plan();
                Ok(())
            }
            Msg::Uploaded(u) => {
                if u.kbps > 0 {
                    self.pc.upload = Some(u.kbps);
                    let _ = save("debit.json", &u);
                }
                self.edit(|s| s.upload = Some(u));
                self.plan();
                Ok(())
            }
            Msg::Chosen(r) => {
                self.edit(|s| s.busy = false);
                let r = r.and_then(|(saved, thumbnail)| self.chosen(saved, thumbnail));
                // Choix annulé : l'aperçu de l'ancienne source revient.
                self.show_preview();
                r
            }
            Msg::CaptureLost(n, why) => {
                if n == self.number && self.session.is_some() {
                    self.lost(&why);
                }
                Ok(())
            }
            Msg::SoundLost(e) => {
                self.alert(Level::Warning, format!("{e}. La vidéo continue sans le son."));
                Ok(())
            }
            Msg::Shared(r) => {
                self.edit(|s| s.share = None);
                r.map(|p| self.edit(|s| s.last_share = Some(p)))
            }
            Msg::Exported(r) => {
                self.edit(|s| s.exporting = false);
                r.map(|p| self.edit(|s| s.last_export = Some(p)))
            }
            Msg::ClipSaved(r) => r.map(|p| {
                self.make_room(&p);
                desktop::beep(1200, 1);
                self.edit(|s| s.last_clip = Some(p));
            }),
            Msg::ImageSaved(r) => r.map(|p| {
                desktop::beep(1200, 1);
                self.edit(|s| s.last_screenshot = Some(p));
            }),
            Msg::Keys(k) => {
                self.edit(|s| s.keys = k);
                Ok(())
            }
            Msg::Pressed(a, down) => self.pressed(a, down),
            Msg::Remote(w) => {
                let replay = self.hub.hold().replay.is_some();
                match w.as_str() {
                    "clip" => self.pressed(Action::Clip, true),
                    "enregistrer" => self.pressed(Action::Record, true),
                    "pause" => self.pressed(Action::Pause, true),
                    "repere" => self.pressed(Action::Mark, true),
                    "photo" => self.pressed(Action::Screenshot, true),
                    "stream" => self.pressed(Action::Stream, true),
                    "scene" => self.pressed(Action::NextScene, true),
                    "micro" => self.pressed(Action::MuteMic, true),
                    "clips" => self.command(Command::SetReplay(!replay)),
                    _ => {
                        self.edit(|s| s.show_requests += 1);
                        Ok(())
                    }
                }
            }
            Msg::Preview => Ok(()),
            Msg::PreviewLost(number, why) => {
                if self.session.as_ref().is_some_and(|s| s.number == number) {
                    crate::log_line(&format!("aperçu arrêté : {why}"));
                    let shared = self.session.as_ref().is_some_and(|s| s.preview_gpu);
                    self.hide_preview();
                    if shared && !self.no_share {
                        self.no_share = true;
                        self.show_preview();
                    }
                }
                Ok(())
            }
            Msg::Cameras(list) => {
                self.edit(|s| s.cameras = list);
                Ok(())
            }
            Msg::CameraLost(e) => {
                self.alert(Level::Warning, format!("{e}. La vidéo continue sans elle."));
                Ok(())
            }
            Msg::Sounds(mics, apps) => {
                self.edit(|s| (s.mics, s.sound_apps) = (mics, apps));
                Ok(())
            }
            Msg::Checked(saved, r) => {
                self.edit(|s| {
                    s.busy = false;
                    if let Some(c) = &mut s.check {
                        c.running = false;
                        c.bench = r.as_ref().ok().cloned();
                    }
                });
                if let Some(s) = &mut self.source {
                    *s = saved;
                    let _ = save("source.json", s);
                    self.show_preview();
                }
                r.map(|_| ())
            }
        };
        if let Err(e) = r {
            self.alert(Level::Error, e);
        }
    }

    fn command(&mut self, c: Command) -> Res<()> {
        match c {
            Command::ChooseSource(kind) => {
                self.unused()?;
                if self.opening {
                    self.later(Some(&c));
                    return Ok(());
                }
                if let Some(list) = platform::choices(kind) {
                    self.edit(|s| s.choices = Some(list));
                    return Ok(());
                }
                self.free_source()?;
                self.choose(move || platform::choose(kind));
                Ok(())
            }
            Command::Choose(id) => {
                self.edit(|s| s.choices = None);
                if let Some(id) = id {
                    self.free_source()?;
                    self.choose(move || platform::take(id));
                }
                Ok(())
            }
            Command::SetSettings(mut n) => {
                if n.scenes.is_empty() {
                    n.scenes = Settings::default().scenes;
                }
                n.scene = n.scene.min(n.scenes.len() - 1);
                n.fps = n.fps.clamp(24, 240);
                n.clip_seconds = n.clip_seconds.clamp(15, 300);
                n.qp = n.qp.map(|q| q.min(51));
                n.key_seconds = n.key_seconds.map(|k| k.clamp(1, 10));
                n.record_kbps = n.record_kbps.clamp(2_000, 200_000);
                n.max_height = n.max_height.map(|h| h.clamp(360, 4320));
                n.stream_kbps = n.stream_kbps.clamp(500, 50_000);
                modes::apply(&mut n, &self.pc);
                let old = self.settings();
                self.edit(|s| s.settings = n.clone());
                self.plan();
                if old.keys != n.keys {
                    self.keys.set(n.keys.clone());
                }
                self.open_mic();
                let tx = self.tx.clone();
                if let Some(s) = &mut self.session {
                    {
                        let mut m = s.mixer.hold();
                        m.tracks = n.audio;
                        m.denoise(n.mic_denoise);
                    }
                    if listen(&old) != listen(&n) {
                        // L'ancienne écoute se ferme d'abord : elle ne doit pas doubler la nouvelle.
                        s.sound = None;
                        s.sound = Some(hear(listen(&n), s.sink.clone(), tx));
                    }
                }
                if old.clip_seconds != n.clip_seconds {
                    if let Some(r) = &mut self.hub.hold().replay {
                        r.set_seconds(n.clip_seconds);
                    }
                }
                // La fréquence et les pistes sont fixées au lancement de la capture : si elle ne sert
                // qu'à l'aperçu, on la relance pour que le prochain enregistrement en tienne compte.
                if fixed(&old) != fixed(&n) && !self.used() {
                    if let Some(s) = self.session.take() {
                        self.close(s);
                        self.show_preview();
                    }
                }
                if (&old.scenes, old.scene) != (&n.scenes, n.scene) {
                    self.show_scene();
                }
                save("reglages.json", &n)
            }
            Command::SetScene(i) => {
                let mut n = self.settings();
                n.scene = i;
                self.command(Command::SetSettings(n))
            }
            Command::ListCameras => {
                let tx = self.tx.clone();
                std::thread::spawn(move || drop(tx.send(Msg::Cameras(camera::list()))));
                Ok(())
            }
            Command::TestUpload => {
                let kbps = self.pc.upload.unwrap_or(0);
                self.edit(|s| s.upload = Some(Upload { running: true, kbps, error: None }));
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let r = guard(super::live::measure_upload);
                    let _ = tx.send(Msg::Uploaded(match r {
                        Ok(kbps) => Upload { running: false, kbps, error: None },
                        Err(e) => Upload { running: false, kbps, error: Some(e) },
                    }));
                });
                Ok(())
            }
            Command::SetPreview(on) => {
                self.watch = on.map(|p| Preview { fps: p.fps.clamp(1, PREVIEW_FPS), ..p });
                if on.is_some() {
                    self.show_preview();
                } else {
                    self.hide_preview();
                    self.release();
                }
                Ok(())
            }
            Command::ListSound => {
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let (mics, apps) = sound::list();
                    let _ = tx.send(Msg::Sounds(mics, apps));
                });
                Ok(())
            }
            Command::StartRecording => self.start_recording().inspect_err(|_| self.release()),
            Command::StopRecording => {
                self.waiting.retain(|w| !matches!(w, Command::StartRecording));
                self.stop_recording();
                Ok(())
            }
            Command::Pause(on) => {
                let mut h = self.hub.hold();
                if let Some(t) = h.take.as_mut().filter(|t| t.cut.first.is_some() && t.cut.paused != on) {
                    (t.cut.paused, t.cut.waiting) = (on, true);
                    drop(h);
                    self.edit(|s| s.recording.iter_mut().for_each(|r| r.paused = on));
                    // La reprise commence par une image clé : sans elle, l'image serait cassée.
                    self.key();
                }
                Ok(())
            }
            Command::Mark => {
                let mut h = self.hub.hold();
                if h.take.is_none() && h.replay.is_none() {
                    return Err("un repère se pose pendant un enregistrement ou avec les clips activés".into());
                }
                if h.replay.is_some() {
                    h.marks.push(sound::now());
                }
                if let Some(t) = &h.take {
                    t.file.marks.hold().push(t.cut.seconds());
                }
                drop(h);
                desktop::beep(1600, 1);
                Ok(())
            }
            Command::Screenshot => self.screenshot().inspect_err(|_| self.release()),
            Command::MuteMic(on) => {
                self.edit(|s| s.mic_muted = on);
                self.open_mic();
                Ok(())
            }
            Command::SetReplay(true) => {
                if self.hub.hold().replay.is_some() {
                    return Ok(());
                }
                if !self.need_local(Some(&c)).inspect_err(|_| self.release())? {
                    return Ok(());
                }
                let seconds = self.settings().clip_seconds;
                let kind = self.session.as_ref().map(|s| Kind { codec: s.format.codec, size: (s.format.width, s.format.height), fps: s.format.fps });
                {
                    let mut h = self.hub.hold();
                    (h.replay, h.kind) = (Some(ReplayBuffer::new(seconds, replay_memory())), kind);
                }
                self.edit(|s| s.replay = Some(Replay::default()));
                self.key();
                Ok(())
            }
            Command::SetReplay(false) => {
                self.waiting.retain(|w| !matches!(w, Command::SetReplay(_)));
                {
                    let mut h = self.hub.hold();
                    h.replay = None;
                    h.marks.clear();
                }
                self.edit(|s| s.replay = None);
                self.release();
                Ok(())
            }
            Command::SaveClip(n) => self.save_clip(n),
            Command::Check => self.check(),
            Command::Cut { path, start, end } => {
                let to = beside(&path, "coupé");
                self.edit(|s| s.exporting = true);
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(Msg::Exported(crate::cut::cut(&path, &to, start, end).map(|_| to)));
                });
                Ok(())
            }
            Command::Share { path, start, end, max_mb } => {
                if self.edit(|s| s.share.is_some()) {
                    return Err("un export est déjà en cours".into());
                }
                let to = beside(&path, &format!("{max_mb} Mo"));
                self.edit(|s| s.share = Some(0.0));
                let (tx, state) = (self.tx.clone(), self.state.clone());
                std::thread::spawn(move || {
                    let r = guard(|| share_video::run(&path, &to, start, end, max_mb, |p| state.hold().share = Some(p)));
                    let _ = tx.send(Msg::Shared(r.map(|_| to)));
                });
                Ok(())
            }
            Command::TestStream => {
                if self.settings().service != Service::Twitch {
                    return Err("seul Twitch permet un essai sans passer en direct".into());
                }
                if self.hub.hold().live.is_some() {
                    return Err("arrêtez d'abord le stream".into());
                }
                if !self.start_stream(true).inspect_err(|_| self.release())? {
                    return Ok(());
                }
                self.testing = true;
                self.edit(|s| s.stream_test = Some(StreamTest { running: true, ..Default::default() }));
                Ok(())
            }
            Command::StartStream => self.start_stream(false).map(|_| ()).inspect_err(|_| {
                self.edit(|s| s.stream = None);
                self.release();
            }),
            Command::StopStream => {
                self.waiting.retain(|w| !matches!(w, Command::StartStream | Command::TestStream));
                self.stop_stream();
                self.release();
                Ok(())
            }
            Command::DismissAlert => {
                self.edit(|s| s.alert = None);
                Ok(())
            }
            Command::Quit => Ok(()),
        }
    }

    fn pressed(&mut self, a: Action, down: bool) -> Res<()> {
        if a == Action::Talk {
            self.talking = down;
            self.open_mic();
            return Ok(());
        }
        if !down {
            return Ok(());
        }
        let (file, live, paused) = {
            let h = self.hub.hold();
            (h.take.is_some(), h.live.is_some(), h.take.as_ref().is_some_and(|t| t.cut.paused))
        };
        // Deuxième appui avant que la capture soit prête : il annule le premier.
        let file = file || self.waits(|c| matches!(c, Command::StartRecording));
        let live = live || self.waits(|c| matches!(c, Command::StartStream));
        let muted = self.edit(|s| s.mic_muted);
        self.command(match a {
            Action::Clip => Command::SaveClip(None),
            Action::Record if file => Command::StopRecording,
            Action::Record => Command::StartRecording,
            Action::Pause => Command::Pause(!paused),
            Action::Mark => Command::Mark,
            Action::Screenshot => Command::Screenshot,
            Action::Stream if live => Command::StopStream,
            Action::Stream => Command::StartStream,
            Action::MuteMic => Command::MuteMic(!muted),
            Action::NextScene => {
                let s = self.settings();
                Command::SetScene((s.scene + 1) % s.scenes.len().max(1))
            }
            Action::Talk => return Ok(()),
        })
    }

    /// Affiche la scène en cours dans la capture, si elle tourne.
    fn show_scene(&self) {
        let Some(s) = &self.session else { return };
        let set = self.settings();
        let Some(scene) = set.scenes.get(set.scene) else { return };
        let Some(stage) = &s.stage else {
            if !plain(&set.scenes) {
                self.alert(Level::Warning, "Les calques apparaîtront au prochain enregistrement : celui-ci a commencé sans eux.");
            }
            return;
        };
        let tx = self.tx.clone();
        let size = (s.capture.info.width, s.capture.info.height);
        let errors = stage.show(scene, size, move |e| drop(tx.send(Msg::CameraLost(e))));
        if !errors.is_empty() {
            self.alert(Level::Warning, format!("Scène incomplète : {}.", errors.join(" ; ")));
        }
    }

    /// Ouvre ou ferme le micro selon la touche « parler » et la coupure.
    fn open_mic(&self) {
        let (muted, talk) = self.edit(|s| (s.mic_muted, s.settings.push_to_talk));
        let Some(s) = &self.session else { return };
        let mut m = s.mixer.hold();
        let was = m.mic_until;
        m.mic_until = match (muted, !talk || self.talking) {
            (true, _) => 0,
            (_, true) => i64::MAX,
            _ if was == i64::MAX => sound::now() + MIC_TAIL,
            _ => was,
        };
    }

    /// Une seule image de la capture en cours, de la taille demandée.
    fn grab(&self, size: impl FnOnce(u32, u32) -> (u32, u32)) -> Option<Grab> {
        let s = self.session.as_ref()?;
        let (send, image) = mpsc::sync_channel(1);
        let size = size(s.capture.info.width, s.capture.info.height);
        let branch = s.capture.add_preview(size, Preview { fps: PREVIEW_FPS, gpu: false }, move |f| {
            if let PreviewImage::Cpu(t) = f.image {
                let _ = send.try_send(t);
            }
        }, |e| crate::log_line(&format!("image arrêtée : {e}")));
        Some(Grab { capture: s.capture.clone(), branch: branch.ok()?, image })
    }

    /// Petite image pour la vidéo qui se termine. La fonction rendue est à appeler sur un autre fil.
    fn remember_image(&self) -> impl FnOnce() + Send + 'static {
        let shown = self.preview.hold().as_ref().and_then(|f| match &f.image {
            PreviewImage::Cpu(t) => Some(t.clone()),
            PreviewImage::Gpu(_) => None,
        });
        let grab = if shown.is_none() { self.grab(preview_size) } else { None };
        let last = self.last_image.clone();
        move || {
            let image = shown.or_else(|| grab.and_then(Grab::wait));
            *last.hold() = image;
        }
    }

    fn screenshot(&mut self) -> Res<()> {
        if !self.ready(Some(&Command::Screenshot))? {
            return Ok(());
        }
        let path = self.file("Capture", "png")?;
        let tx = self.tx.clone();
        let grab = self.grab(|w, h| (w, h));
        self.work(move || {
            let image = grab.and_then(Grab::wait).ok_or("aucune image reçue pour la capture d'écran".to_string());
            let r = image.and_then(|i| write_png(&path, &i)).map(|_| path);
            let _ = tx.send(Msg::ImageSaved(r));
        });
        self.release();
        Ok(())
    }

    /// Un enregistrement, des clips ou un stream sont en cours.
    fn used(&self) -> bool {
        let h = self.hub.hold();
        h.take.is_some() || h.replay.is_some() || h.live.is_some() || self.waits(|c| matches!(c, Command::StartRecording | Command::SetReplay(true) | Command::StartStream | Command::TestStream))
    }

    fn unused(&self) -> Res<()> {
        if self.used() {
            return Err("arrêtez d'abord l'enregistrement, les clips et le stream".into());
        }
        Ok(())
    }

    /// Libère la source pour en changer. L'aperçu seul ne l'empêche pas.
    fn free_source(&mut self) -> Res<()> {
        self.unused()?;
        self.hide_preview();
        if let Some(s) = self.session.take() {
            self.close(s);
        }
        Ok(())
    }

    /// Montre l'aperçu s'il est demandé et possible. Il ne doit jamais empêcher d'enregistrer.
    fn show_preview(&mut self) {
        let Some(mut want) = self.watch else { return };
        want.gpu &= !self.no_share;
        if self.source.is_none() || self.edit(|s| s.busy) && !self.opening {
            return;
        }
        match self.ready(None) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => return self.alert(Level::Warning, format!("Pas d'aperçu : {e}.")),
        }
        let (slot, tx) = (self.preview.clone(), self.tx.clone());
        let Some(s) = &mut self.session else { return };
        if s.preview.is_some() && s.preview_gpu != want.gpu {
            self.hide_preview();
            return self.show_preview();
        }
        if let Some(b) = &s.preview {
            return s.capture.set_preview_fps(b, want.fps);
        }
        s.preview_gpu = want.gpu;
        let (lost, number) = (self.tx.clone(), s.number);
        let size = preview_size(s.capture.info.width, s.capture.info.height);
        let r = s.capture.add_preview(size, want, move |f| {
            *slot.hold() = Some(Arc::new(f));
            let _ = tx.send(Msg::Preview);
        }, move |e| {
            let _ = lost.send(Msg::PreviewLost(number, e));
        });
        if let (Err(e), true) = (&r, want.gpu) {
            crate::log_line(&format!("aperçu lu par le processeur ({e})"));
            self.no_share = true;
            return self.show_preview();
        }
        let r = r.map(|b| s.preview = Some(b));
        self.edit(|s| s.preview = r.is_ok());
        if let Err(e) = r {
            self.alert(Level::Warning, format!("Pas d'aperçu : {e}."));
        }
    }

    fn hide_preview(&mut self) {
        let old = self.session.as_mut().and_then(|s| Some((s.capture.clone(), s.preview.take()?)));
        if let Some((c, b)) = old {
            self.work(move || c.remove(b));
        }
        *self.preview.hold() = None;
        self.edit(|s| s.preview = false);
    }

    /// Le bureau peut attendre l'utilisateur : le moteur, lui, doit rester disponible.
    fn choose(&self, f: impl FnOnce() -> Res<(SavedSource, Option<Thumbnail>)> + Send + 'static) {
        self.edit(|s| s.busy = true);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Chosen(f()));
        });
    }

    fn check(&mut self) -> Res<()> {
        self.free_source()?;
        let mut source = self.source.clone().unwrap_or(SavedSource { kind: SourceKind::Screen, token: None, name: None });
        self.edit(|s| (s.busy, s.check) = (true, Some(Check { running: true, ..Default::default() })));
        let (state, tx) = (self.state.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let r = check::run(&mut source, |l| {
                crate::log_line(&l);
                if let Some(c) = &mut state.hold().check {
                    c.lines.push(l);
                }
            });
            let _ = tx.send(Msg::Checked(source, r));
        });
        Ok(())
    }

    fn chosen(&mut self, saved: SavedSource, thumbnail: Option<Thumbnail>) -> Res<()> {
        let source = Source { kind: saved.kind, name: saved.name.clone(), size: None, max_fps: None, direct: None, thumbnail: thumbnail.map(Arc::new) };
        self.edit(|s| s.source = Some(source));
        save("source.json", &saved)?;
        self.source = Some(saved);
        Ok(())
    }

    /// Lance un encodeur sur un autre fil : le pilote peut mettre une demi-seconde.
    fn add(&mut self, which: Which, spec: EncoderSpec, packet: impl Fn(Picture) + Send + Sync + 'static) {
        let id = self.next_id();
        let tx = self.tx.clone();
        let Some(s) = &mut self.session else { return };
        let capture = s.capture.clone();
        *(if which == Which::Live { &mut s.live } else { &mut s.local }) = Slot::Adding(id);
        self.work(move || {
            let t = tx.clone();
            let r = guard(|| capture.add(spec, packet, move |e| drop(t.send(Msg::BranchLost(which, id, e)))));
            let _ = tx.send(Msg::Added(which, id, capture, r));
        });
    }

    fn slot(&mut self, which: Which, id: u64) -> Option<&mut Slot> {
        let s = self.session.as_mut()?;
        Some(if which == Which::Live { &mut s.live } else { &mut s.local }).filter(|s| s.id() == Some(id))
    }

    fn added(&mut self, which: Which, id: u64, capture: Arc<platform::video::Capture>, r: Res<platform::video::Branch>) -> Res<()> {
        let Some(slot) = self.slot(which, id) else {
            // Arrêté entre-temps.
            if let Ok(b) = r {
                self.work(move || capture.remove(b));
            }
            return Ok(());
        };
        match r {
            Ok(b) => {
                *slot = Slot::On(id, b);
                if which == Which::Local {
                    self.hub.hold().seen = Some(Instant::now());
                    self.resume();
                }
                self.release();
                Ok(())
            }
            Err(e) => {
                *slot = Slot::Off;
                if which == Which::Live {
                    self.stop_stream();
                } else {
                    self.waiting.retain(|c| !matches!(c, Command::StartRecording | Command::SetReplay(_)));
                    // Relancé après une panne, sans succès : les clips n'ont plus de source.
                    if self.hub.hold().replay.take().is_some() {
                        self.edit(|s| s.replay = None);
                    }
                }
                self.release();
                Err(e)
            }
        }
    }

    /// Retire un encodeur sans attendre qu'il ait fini.
    fn drop_slot(&mut self, which: Which) {
        let Some(s) = &mut self.session else { return };
        let slot = std::mem::replace(if which == Which::Live { &mut s.live } else { &mut s.local }, Slot::Off);
        if let Slot::On(_, b) = slot {
            let c = s.capture.clone();
            self.work(move || c.remove(b));
        }
    }

    /// Un encodeur est tombé : l'autre et la capture continuent.
    fn branch_lost(&mut self, which: Which, id: u64, why: &str) {
        if self.slot(which, id).is_none() {
            return;
        }
        if which == Which::Live {
            self.stop_stream();
            self.release();
            let more = if self.used() { " L'enregistrement et les derniers instants continuent." } else { "" };
            self.alert(Level::Error, format!("Le stream s'est arrêté : {why}.{more}"));
            desktop::beep(300, 3);
            return;
        }
        if self.restarted.is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
            return self.lost(why);
        }
        self.restarted = Some(Instant::now());
        let take = self.hub.hold().take.is_some();
        self.stop_recording();
        self.drop_slot(Which::Local);
        let r = if take { self.start_recording() } else { self.need_local(None).map(|_| ()) };
        match r {
            Ok(()) => {
                let what = if take { "La vidéo est gardée jusque-là, une autre commence." } else { "Il redémarre." };
                self.alert(Level::Warning, format!("L'encodeur s'est arrêté : {why}. {what}"));
            }
            Err(e) => self.lost(&e),
        }
    }

    /// Vrai si l'encodeur commun à l'enregistrement et aux clips tourne. Sinon il démarre, et `c` sera rejouée.
    fn need_local(&mut self, c: Option<&Command>) -> Res<bool> {
        if !self.ready(c)? {
            return Ok(false);
        }
        let set = self.settings();
        let hub = self.hub.clone();
        let Some(s) = &mut self.session else { return Ok(false) };
        match s.local {
            Slot::On(..) => return Ok(true),
            Slot::Adding(_) => {}
            Slot::Off => {
                let (from, fps) = (s.number, s.format.fps);
                s.format.codec = set.codec;
                let spec = EncoderSpec { codec: set.codec, rate: rate(&set), fps, max_height: None, key_seconds: set.key_seconds.unwrap_or(2) };
                self.add(Which::Local, spec, move |p| hub.hold().local(from, p, fps));
            }
        }
        self.later(c);
        Ok(false)
    }

    fn key(&self) {
        if let Some(Session { capture, local: Slot::On(_, b), .. }) = &self.session {
            capture.force_key(b);
        }
    }

    fn file(&self, prefix: &str, ext: &str) -> Res<PathBuf> {
        let dir = self.settings().folder.unwrap_or_else(desktop::videos);
        std::fs::create_dir_all(&dir).map_err(|e| format!("impossible de créer {} : {e}", dir.display()))?;
        let name = format!("{prefix} {}", desktop::stamp());
        let mut path = dir.join(format!("{name}.{ext}"));
        let mut n = 2;
        while path.exists() {
            path = dir.join(format!("{name} ({n}).{ext}"));
            n += 1;
        }
        Ok(path)
    }

    fn start_recording(&mut self) -> Res<()> {
        if self.hub.hold().take.is_some() || !self.need_local(Some(&Command::StartRecording))? {
            return Ok(());
        }
        let Some((format, from)) = self.session.as_ref().map(|s| (s.format.clone(), s.number)) else { return Ok(()) };
        let path = self.file("Sillage", "mp4")?;
        let file = FileOutput::start(path.clone(), &format)?;
        let id = self.next_id();
        self.hub.hold().take = Some(Take { id, from, file, end: None, cut: Cut::default(), last: None, lost: 0 });
        self.key();
        self.edit(|s| s.recording = Some(Recording { path, ..Default::default() }));
        Ok(())
    }

    /// Arrête tout de suite. La fin du son, les dernières écritures et la vignette se font sur un autre fil.
    fn stop_recording(&mut self) {
        self.edit(|s| s.recording = None);
        let id = {
            let mut h = self.hub.hold();
            let Some(mut t) = h.take.take() else { return };
            t.end = Some(sound::now());
            let id = t.id;
            h.tails.push(t);
            id
        };
        let end = Instant::now() + LATE_SOUND;
        let image = self.remember_image();
        let (hub, tx) = (self.hub.clone(), self.tx.clone());
        self.work(move || {
            image();
            std::thread::sleep(end.saturating_duration_since(Instant::now()));
            let tail = {
                let mut h = hub.hold();
                h.tails.iter().position(|t| t.id == id).map(|i| h.tails.remove(i))
            };
            if let Some(t) = tail {
                let _ = tx.send(Msg::Recorded(t.file.finish()));
            }
        });
    }

    fn save_clip(&mut self, seconds: Option<u32>) -> Res<()> {
        let pressed = sound::now();
        let ready = self.hub.hold().replay.is_some();
        let image = self.remember_image();
        let Some(s) = self.session.as_ref().filter(|_| ready) else {
            return Err("activez d'abord les clips".into());
        };
        let (format, path, tx) = (s.format.clone(), self.file("Clip", "mp4")?, self.tx.clone());
        let (hub, end) = (self.hub.clone(), pressed);
        self.work(move || {
            let due = Instant::now() + LATE_SOUND;
            image();
            platform::disk::after_the_game(true);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let mut packets = hub.hold().replay.as_ref().map(ReplayBuffer::snapshot).unwrap_or_default();
            packets.retain(|p| !matches!(p, Packet::Video(v) if v.pts > end));
            if let Some(n) = seconds {
                keep_last(&mut packets, end - n as i64 * 1_000_000_000);
            }
            let marks = hub.hold().marks.clone();
            let r = write_clip(&path, &format, &packets, &marks).map(|_| path);
            let _ = tx.send(Msg::ClipSaved(r));
        });
        Ok(())
    }

    /// Faux s'il faut attendre la capture : la commande sera rejouée.
    fn start_stream(&mut self, test: bool) -> Res<bool> {
        if self.testing {
            self.stop_stream();
        }
        if self.hub.hold().live.is_some() {
            return Ok(true);
        }
        let set = self.settings();
        let mut target = super::live::Target::new(&set)?;
        if test {
            target.test();
        }
        if !self.ready(Some(if test { &Command::TestStream } else { &Command::StartStream }))? {
            return Ok(false);
        }
        let plan = modes::stream(&set, &self.pc);
        let Some(s) = &self.session else { return Ok(false) };
        let (w, h) = output_size(s.capture.info.width, s.capture.info.height, Some(plan.height));
        let fps = plan.fps.min(s.format.fps);
        let format = Format { codec: plan.codec, width: w, height: h, fps, ..s.format.clone() };
        let live = Arc::new(Live::start(target, format, plan.kbps));
        let out = live.clone();
        // Les serveurs veulent une image clé toutes les deux secondes.
        let spec = EncoderSpec { codec: plan.codec, rate: Rate::Constant(plan.kbps), fps, max_height: Some(plan.height), key_seconds: 2 };
        self.add(Which::Live, spec, move |p| out.video(&p));
        self.hub.hold().live = Some(live);
        // L'essai ne doit pas s'afficher comme un direct.
        if !test {
            self.edit(|st| {
                st.stream_plan = Some(StreamPlan { fps, height: h, ..plan });
                st.stream = Some(Stream { status: StreamStatus::Connecting, since: None, kbps: 0, dropped: 0 });
            });
        }
        Ok(true)
    }

    fn stop_stream(&mut self) {
        let live = self.hub.hold().live.take();
        self.drop_slot(Which::Live);
        if let Some(l) = live {
            self.work(move || l.stop());
        }
        self.testing = false;
        self.edit(|s| {
            s.stream = None;
            s.stream_test.iter_mut().for_each(|t| t.running = false);
        });
    }

    /// Arrête ce qui ne sert plus à personne.
    fn release(&mut self) {
        let Some(number) = self.session.as_ref().map(|s| s.number) else { return };
        if !self.waiting.is_empty() {
            return;
        }
        let (local, live) = {
            let h = self.hub.hold();
            // Un fichier qui se termine attend encore ses dernières images.
            (h.take.is_some() || h.replay.is_some() || h.tails.iter().any(|t| t.from == number), h.live.is_some())
        };
        if !local {
            self.drop_slot(Which::Local);
        }
        if !local && !live && self.session.as_ref().is_some_and(|s| s.preview.is_none()) {
            if let Some(s) = self.session.take() {
                self.close(s);
            }
            self.edit(|s| s.levels = [0.0; 3]);
        }
    }

    /// La capture s'est arrêtée toute seule : on sauve ce qui peut l'être et on le dit.
    fn lost(&mut self, why: &str) {
        let (recording, had_replay, had_live) = {
            let mut h = self.hub.hold();
            (h.take.is_some(), h.replay.take().is_some(), h.live.is_some())
        };
        self.waiting.clear();
        self.stop_recording();
        self.stop_stream();
        self.hide_preview();
        if let Some(s) = self.session.take() {
            self.close(s);
        }
        self.edit(|s| (s.replay, s.levels) = (None, [0.0; 3]));
        let what = match (recording, had_live, had_replay) {
            (true, true, _) => "L'enregistrement et le stream se sont arrêtés",
            (true, ..) => "L'enregistrement s'est arrêté",
            (_, true, _) => "Le stream s'est arrêté",
            _ if had_replay => "Les clips se sont arrêtés",
            _ => "L'aperçu s'est arrêté",
        };
        // Si la fin du fichier échoue, une autre alerte le dira.
        let end = if recording { " La vidéo est gardée jusque-là." } else { "" };
        let serious = recording || had_live || had_replay;
        self.alert(if serious { Level::Error } else { Level::Warning }, format!("{what} : {why}.{end}"));
        if serious {
            desktop::beep(300, 3);
        }
    }

    fn refresh(&mut self) {
        let mut stuck = false;
        let mut full = false;
        {
            let mut h = self.hub.hold();
            let now = sound::now();
            let keep = self.edit(|s| s.settings.clip_seconds) as i64 * 1_000_000_000;
            h.marks.retain(|t| now - t < keep);
            let levels = self.session.as_ref().map(|s| s.mixer.hold().levels);
            let mut s = self.state.hold();
            if let (Some(r), Some(t)) = (&mut s.recording, &h.take) {
                (r.bytes, r.lost, r.seconds) = (t.file.bytes(), t.lost, t.cut.seconds());
                r.marks.clone_from(&t.file.marks.hold());
                full = t.file.failed();
            }
            if let (Some(r), Some(b)) = (&mut s.replay, &h.replay) {
                (r.seconds, r.bytes) = (b.seconds(), b.bytes());
                r.marks = h.marks.iter().map(|t| (now - t) as f32 / 1e9).collect();
            }
            if let (Some(st), Some(l)) = (&mut s.stream, &h.live) {
                l.status(st);
            }
            if let Some(l) = levels {
                s.levels = l;
            }
            if (h.take.is_some() || h.replay.is_some()) && self.session.as_ref().is_some_and(|s| matches!(s.local, Slot::On(..))) {
                stuck = h.seen.is_some_and(|t| t.elapsed() > Duration::from_secs(4));
            }
        }
        self.measure();
        let dir = self.settings().folder.unwrap_or_else(|| videos_once().clone());
        let free = desktop::free_disk(&dir);
        self.edit(|s| s.free_disk = free);
        if stuck {
            let id = self.session.as_ref().and_then(|s| s.local.id()).unwrap_or(0);
            self.branch_lost(Which::Local, id, "l'encodeur ne donne plus d'images");
        } else if full {
            self.lost("le fichier ne peut plus être écrit, le disque est peut-être plein");
        }
        if self.testing {
            self.follow_test();
        }
        // Le stream s'est arrêté pour de bon : clé refusée ou coupure trop longue.
        let ended = self.hub.hold().live.as_ref().and_then(|l| l.ended());
        if let Some(e) = ended {
            let test = self.testing;
            self.stop_stream();
            self.release();
            self.alert(Level::Error, if test { format!("Essai raté : {e}.") } else { format!("Le stream s'est arrêté : {e}.") });
            desktop::beep(300, 3);
        }
    }

    /// Arrête l'essai après 15 secondes d'envoi et donne le résultat.
    fn follow_test(&mut self) {
        let mut st = Stream { status: StreamStatus::Connecting, since: None, kbps: 0, dropped: 0 };
        self.hub.hold().live.iter().for_each(|l| l.status(&mut st));
        let steady = st.status == StreamStatus::Live;
        let done = st.since.is_some_and(|t| t.elapsed() > Duration::from_secs(15));
        let test = StreamTest { running: !done, kbps: st.kbps, dropped: st.dropped, ok: done && steady && st.dropped == 0 };
        if done {
            self.stop_stream();
            self.release();
        }
        self.edit(|s| s.stream_test = Some(test));
    }

    /// Efface les plus anciennes vidéos de Sillage si l'utilisateur a fixé une limite. Jamais `keep`,
    /// ni un fichier renommé.
    fn make_room(&self, keep: &std::path::Path) {
        let Some(max) = self.settings().max_gb else { return };
        let Some(dir) = keep.parent() else { return };
        let mut all: Vec<(String, u64, PathBuf)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let size = e.metadata().ok().filter(|m| m.is_file())?.len();
                Some((video_stamp(&name)?.to_string(), size, e.path()))
            })
            .collect();
        all.sort();
        let mut total: u64 = all.iter().map(|f| f.1).sum();
        for (_, size, path) in all {
            if total <= max as u64 * 1_000_000_000 {
                break;
            }
            if path != keep && std::fs::remove_file(&path).is_ok() {
                crate::log_line(&format!("limite de {max} Go : {} effacé", path.display()));
                total -= size;
            }
        }
    }

    /// Ce que Sillage coûte, sur la dernière seconde.
    fn measure(&mut self) {
        if self.session.is_none() {
            self.usage = None;
            self.edit(|s| s.stats = None);
            return;
        }
        if self.usage.is_some_and(|u| u.0.elapsed() < Duration::from_secs(1)) {
            return;
        }
        let new = (Instant::now(), platform::cpu_seconds(), platform::GPU_TIME_IS_CHEAP.then(platform::gpu_time).flatten(), self.hub.hold().images);
        if let Some(old) = self.usage.replace(new) {
            let span = (new.0 - old.0).as_secs_f64();
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
            let share = |a: f64, b: f64| ((b - a) / span * 100.0).max(0.0) as f32;
            let stats = Stats {
                cpu: share(old.1, new.1) / cores as f32,
                encoder: old.2.zip(new.2).map(|(a, b)| share(a.video, b.video)),
                gpu: old.2.zip(new.2).map(|(a, b)| share(a.draw, b.draw)),
                fps: ((new.3 - old.3) as f64 / span) as f32,
            };
            self.edit(|s| s.stats = Some(stats));
        }
    }

    fn quit(&mut self) {
        self.hide_preview();
        self.waiting.clear();
        self.stop_stream();
        self.hub.hold().replay = None;
        self.stop_recording();
        if let Some(s) = self.session.take() {
            self.close(s);
        }
        // Les vidéos d'abord ; un pilote bloqué ne doit pas empêcher de quitter.
        let limit = Instant::now() + Duration::from_secs(20);
        while self.workers.iter().any(|w| !w.is_finished()) && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Le dossier Vidéos est demandé une seule fois au bureau.
fn videos_once() -> &'static PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(desktop::videos)
}

/// Nom libre à côté de la vidéo : « Clip (coupé).mp4 », puis « Clip (coupé 2).mp4 ».
fn beside(path: &Path, what: &str) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = |n: u32| path.with_file_name(if n < 2 { format!("{stem} ({what}).mp4") } else { format!("{stem} ({what} {n}).mp4") });
    let mut n = 1;
    while name(n).exists() {
        n += 1;
    }
    name(n)
}
