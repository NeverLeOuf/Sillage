//! Chef d'orchestre : reçoit les commandes, lance et arrête la capture, tient [`State`] à jour.
//!
//! Une seule capture tourne, tant qu'une sortie en a besoin (enregistrement, clips ou stream).

use super::api::*;
use super::audio::{Block, Listen, Mixer, Sink, Tracks, MIC_TAIL};
use super::live::Live;
use super::check;
use super::output::{keep_last, write_clip, FileOutput, Format, Packet, Picture, ReplayBuffer};
use super::platform::{self, camera, desktop, remote, sound};
use super::scene::{plain, Stage};
use super::video::{preview_size, PREVIEW_FPS, write_png, EncoderSpec, Rate, Shape};
use super::Engine;
use crate::bits::Codec;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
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
    ClipSaved(Res<PathBuf>),
    ImageSaved(Res<PathBuf>),
    Exported(Res<PathBuf>),
    Keys(platform::Keys),
    Pressed(Action, bool),
    /// Ordre venu d'un autre lancement de Sillage.
    Remote(String),
    Checked(SavedSource, Res<()>),
    Sounds(Vec<Device>, Vec<String>),
    Cameras(Vec<Device>),
    CameraLost(String),
    /// Une nouvelle image d'aperçu est prête : il suffit de prévenir l'interface.
    Preview,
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

/// Distribue les paquets encodés. Appelé par les fils de capture, jamais par l'interface.
#[derive(Default)]
struct Hub {
    file: Option<FileOutput>,
    /// Arrêt demandé à cet instant : l'image s'arrête là, le son en retard finit d'arriver.
    end: Option<i64>,
    cut: Cut,
    replay: Option<ReplayBuffer>,
    /// Dates des repères encore couverts par les clips.
    marks: Vec<i64>,
    live: Option<Arc<Live>>,
    last: Option<i64>,
    images: u64,
    lost: u64,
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
    fn local(&mut self, p: Picture, fps: u32) {
        let step = 1_000_000_000 / fps as i64;
        if let Some(l) = self.last {
            let missing = ((p.pts - l + step / 2) / step - 1).max(0);
            if self.file.is_some() {
                self.lost += missing as u64;
            }
        }
        self.last = Some(p.pts);
        self.seen = Some(Instant::now());
        self.images += 1;
        if let Some(f) = self.file.as_ref().filter(|_| self.end.is_none_or(|end| p.pts <= end)) {
            if let Some(p) = self.cut.video(&p, step) {
                f.send(&Packet::Video(p));
            }
        }
        if let Some(r) = &mut self.replay {
            r.push(&Packet::Video(p));
        }
    }

    fn audio(&mut self, b: Block) {
        if let (0, Some(l)) = (b.track, &self.live) {
            l.audio(&b);
        }
        let p = Packet::Audio(b.clone());
        if let Some(f) = self.file.as_ref().filter(|_| self.cut.audio(&b)) {
            f.send(&p);
        }
        if let Some(r) = &mut self.replay {
            r.push(&p);
        }
    }
}

struct Session {
    capture: platform::video::Capture,
    local: Option<platform::video::Branch>,
    live: Option<platform::video::Branch>,
    preview: Option<platform::video::Branch>,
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

struct Core {
    state: Arc<Mutex<State>>,
    tx: mpsc::Sender<Msg>,
    hub: Arc<Mutex<Hub>>,
    session: Option<Session>,
    number: u64,
    source: Option<SavedSource>,
    /// Cadence de l'aperçu voulu par l'interface.
    watch: Option<u32>,
    preview: Arc<Mutex<Option<Arc<Thumbnail>>>>,
    last_image: Arc<Mutex<Option<Arc<Thumbnail>>>>,
    keys: platform::Shortcuts,
    /// La touche « parler » est enfoncée.
    talking: bool,
    /// Stream d'essai, que personne ne voit.
    testing: bool,
    /// Dernière mesure : quand, processeur, circuit vidéo, images.
    usage: Option<(Instant, f64, Option<f64>, u64)>,
}

pub fn start(on_change: impl Fn() + Send + 'static) -> Engine {
    let settings: Settings = load("reglages.json").unwrap_or_default();
    let source: Option<SavedSource> = load("source.json");
    let shown = source.as_ref().map(|s| Source { kind: s.kind, name: s.name.clone(), size: None, max_fps: None, direct: None, thumbnail: None });
    let state = Arc::new(Mutex::new(State { settings, source: shown, ..Default::default() }));
    let (tx, rx) = mpsc::channel();
    let (a, b) = (tx.clone(), tx.clone());
    let keys = platform::shortcuts(
        state.lock().unwrap().settings.keys.clone(),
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
    let preview: Arc<Mutex<Option<Arc<Thumbnail>>>> = Default::default();
    let last_image: Arc<Mutex<Option<Arc<Thumbnail>>>> = Default::default();
    let engine = Engine { tx: tx.clone(), state: state.clone(), preview: preview.clone(), last_image: last_image.clone(), thread: Default::default() };
    let thread = std::thread::Builder::new().name("moteur".into()).spawn(move || {
        let mut c = Core { state, tx, hub: Default::default(), session: None, number: 0, source, watch: None, preview, last_image, keys, talking: false, testing: false, usage: None };
        let mut next = Instant::now();
        loop {
            let wait = if c.session.is_some() { Duration::from_millis(100) } else { Duration::from_secs(5) };
            match rx.recv_timeout(wait) {
                Ok(Msg::User(Command::Quit)) => {
                    c.quit();
                    on_change();
                    return;
                }
                Ok(m) => c.handle(m),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(_) => {}
            }
            if Instant::now() >= next {
                c.refresh();
                next = Instant::now() + Duration::from_millis(90);
            }
            on_change();
        }
    });
    *engine.thread.lock().unwrap() = thread.ok();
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
    match s.quality {
        Quality::Low => Rate::Quality(30),
        Quality::Medium => Rate::Quality(25),
        Quality::High => Rate::Quality(21),
        Quality::VeryHigh => Rate::Quality(17),
        Quality::Custom => Rate::Constant(s.record_kbps),
    }
}

impl Core {
    fn edit<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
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
                let replay = self.hub.lock().unwrap().replay.is_some();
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
                    }
                });
                if let Some(s) = &mut self.source {
                    *s = saved;
                    let _ = save("source.json", s);
                    self.show_preview();
                }
                r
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
                n.record_kbps = n.record_kbps.clamp(2_000, 200_000);
                n.max_height = n.max_height.map(|h| h.clamp(360, 4320));
                n.stream_kbps = n.stream_kbps.clamp(500, 50_000);
                let old = self.settings();
                self.edit(|s| s.settings = n.clone());
                if old.keys != n.keys {
                    self.keys.set(n.keys.clone());
                }
                self.open_mic();
                let tx = self.tx.clone();
                if let Some(s) = &mut self.session {
                    {
                        let mut m = s.mixer.lock().unwrap();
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
                    if let Some(r) = &mut self.hub.lock().unwrap().replay {
                        r.set_seconds(n.clip_seconds);
                    }
                }
                // La fréquence et les pistes sont fixées au lancement de la capture : si elle ne sert
                // qu'à l'aperçu, on la relance pour que le prochain enregistrement en tienne compte.
                let on = |s: &Settings| (s.fps, s.max_height, plain(&s.scenes), s.separate_tracks, s.audio.map(|a| a.enabled));
                if on(&old) != on(&n) && !self.used() && self.session.take().is_some() {
                    self.show_preview();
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
            Command::TestUpload => Ok(()),
            Command::SetPreview(on) => {
                self.watch = on.map(|f| f.clamp(1, PREVIEW_FPS));
                if on.is_some() {
                    self.show_preview();
                } else {
                    self.hide_preview();
                    self.release();
                }
                Ok(())
            }
            Command::SetAudio(t, a) => {
                let mut n = self.settings();
                n.audio[t as usize] = a;
                self.command(Command::SetSettings(n))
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
            Command::StopRecording => self.stop_recording(),
            Command::Pause(on) => {
                let mut h = self.hub.lock().unwrap();
                if h.file.is_some() && h.cut.first.is_some() && h.cut.paused != on {
                    h.cut.paused = on;
                    h.cut.waiting = true;
                    drop(h);
                    self.edit(|s| s.recording.iter_mut().for_each(|r| r.paused = on));
                    // La reprise commence par une image clé : sans elle, l'image serait cassée.
                    self.key();
                }
                Ok(())
            }
            Command::Mark => {
                let mut h = self.hub.lock().unwrap();
                if h.file.is_none() && h.replay.is_none() {
                    return Err("un repère se pose pendant un enregistrement ou avec les clips activés".into());
                }
                if h.replay.is_some() {
                    h.marks.push(sound::now());
                }
                if let Some(f) = &h.file {
                    f.marks.lock().unwrap().push(h.cut.seconds());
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
                if self.hub.lock().unwrap().replay.is_some() {
                    return Ok(());
                }
                self.local().inspect_err(|_| self.release())?;
                let seconds = self.settings().clip_seconds;
                self.hub.lock().unwrap().replay = Some(ReplayBuffer::new(seconds, replay_memory()));
                self.edit(|s| s.replay = Some(Replay::default()));
                self.key();
                Ok(())
            }
            Command::SetReplay(false) => {
                {
                    let mut h = self.hub.lock().unwrap();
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
                let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let free = |n: u32| path.with_file_name(if n < 2 { format!("{stem} (coupé).mp4") } else { format!("{stem} (coupé {n}).mp4") });
                let to = (1..).map(free).find(|p| !p.exists()).ok_or("coupe impossible")?;
                self.edit(|s| s.exporting = true);
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(Msg::Exported(crate::cut::cut(&path, &to, start, end).map(|_| to)));
                });
                Ok(())
            }
            Command::TestStream => {
                if self.settings().service != Service::Twitch {
                    return Err("seul Twitch permet un essai sans passer en direct".into());
                }
                if self.hub.lock().unwrap().live.is_some() {
                    return Err("arrêtez d'abord le stream".into());
                }
                self.start_stream(true).inspect_err(|_| self.release())?;
                self.testing = true;
                self.edit(|s| s.stream_test = Some(StreamTest { running: true, ..Default::default() }));
                Ok(())
            }
            Command::StartStream => self.start_stream(false).inspect_err(|_| {
                self.edit(|s| s.stream = None);
                self.release();
            }),
            Command::StopStream => {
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
            let h = self.hub.lock().unwrap();
            (h.file.is_some(), h.live.is_some(), h.cut.paused)
        };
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
        let mut m = s.mixer.lock().unwrap();
        let was = m.mic_until;
        m.mic_until = match (muted, !talk || self.talking) {
            (true, _) => 0,
            (_, true) => i64::MAX,
            _ if was == i64::MAX => sound::now() + MIC_TAIL,
            _ => was,
        };
    }

    /// Une seule image de la capture en cours, de la taille demandée.
    fn grab(&self, size: impl FnOnce(u32, u32) -> (u32, u32)) -> Option<Thumbnail> {
        let s = self.session.as_ref()?;
        let (send, one) = mpsc::sync_channel(1);
        let b = s.capture.add_preview(size(s.capture.info.width, s.capture.info.height), PREVIEW_FPS, move |t| {
            let _ = send.try_send(t);
        });
        let b = b.ok()?;
        let image = one.recv_timeout(Duration::from_secs(1));
        s.capture.remove(b);
        image.ok()
    }

    /// Garde une petite image pour la vidéo qui se termine.
    fn remember_image(&self) {
        let shown = self.preview.lock().unwrap().clone();
        let image = shown.or_else(|| self.grab(preview_size).map(Arc::new));
        *self.last_image.lock().unwrap() = image;
    }

    fn screenshot(&mut self) -> Res<()> {
        let path = self.file("Capture", "png")?;
        let tx = self.tx.clone();
        self.session()?;
        let image = self.grab(|w, h| (w, h));
        self.release();
        let image = image.ok_or("aucune image reçue pour la capture d'écran")?;
        // La compression prend un moment : le moteur n'attend pas.
        std::thread::spawn(move || {
            let r = write_png(&path, &image).map(|_| path);
            let _ = tx.send(Msg::ImageSaved(r));
        });
        Ok(())
    }

    /// Un enregistrement, des clips ou un stream sont en cours.
    fn used(&self) -> bool {
        let h = self.hub.lock().unwrap();
        h.file.is_some() || h.replay.is_some() || h.live.is_some()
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
        self.session = None;
        Ok(())
    }

    /// Montre l'aperçu s'il est demandé et possible. Il ne doit jamais empêcher d'enregistrer.
    fn show_preview(&mut self) {
        let Some(fps) = self.watch else { return };
        if self.source.is_none() || self.edit(|s| s.busy) {
            return;
        }
        let (slot, tx) = (self.preview.clone(), self.tx.clone());
        let r = self.session().and_then(|s| {
            if s.preview.is_none() {
                let size = preview_size(s.capture.info.width, s.capture.info.height);
                s.preview = Some(s.capture.add_preview(size, fps, move |t| {
                    *slot.lock().unwrap() = Some(Arc::new(t));
                    let _ = tx.send(Msg::Preview);
                })?);
            } else if let Some(b) = &s.preview {
                s.capture.set_preview_fps(b, fps);
            }
            Ok(())
        });
        self.edit(|s| s.preview = r.is_ok());
        if let Err(e) = r {
            self.release();
            self.alert(Level::Warning, format!("Pas d'aperçu : {e}."));
        }
    }

    fn hide_preview(&mut self) {
        if let Some(s) = &mut self.session {
            if let Some(b) = s.preview.take() {
                s.capture.remove(b);
            }
        }
        *self.preview.lock().unwrap() = None;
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
        self.edit(|s| (s.busy, s.check) = (true, Some(Check { running: true, lines: vec![] })));
        let (state, tx) = (self.state.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let r = check::run(&mut source, |l| {
                crate::log_line(&l);
                if let Some(c) = &mut state.lock().unwrap().check {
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

    /// Lance la capture et le son s'ils ne tournent pas déjà.
    fn session(&mut self) -> Res<&mut Session> {
        if self.session.is_none() {
            self.edit(|s| s.busy = true);
            let r = self.open();
            self.edit(|s| s.busy = false);
            self.session = Some(r?);
            self.open_mic();
            self.show_scene();
        }
        self.session.as_mut().ok_or_else(|| "capture indisponible".into())
    }

    fn open(&mut self) -> Res<Session> {
        let mut saved = self.source.clone().ok_or("choisissez d'abord le jeu ou l'écran à enregistrer")?;
        let set = self.settings();
        self.number += 1;
        let (n, tx) = (self.number, self.tx.clone());
        let stage = (!plain(&set.scenes)).then(Stage::default);
        let shape = Shape { fps: set.fps, max_height: set.max_height, stage: stage.clone() };
        let lost = move |e| drop(tx.send(Msg::CaptureLost(n, e)));
        let mut stage = stage;
        let mut capture = platform::open(&mut saved, shape.clone(), |l| crate::log_line(&l), lost.clone());
        if let (Err(e), Some(_)) = (&capture, &stage) {
            // Mieux vaut le jeu seul que rien du tout.
            let e = e.clone();
            capture = platform::open(&mut saved, Shape { stage: None, ..shape }, |l| crate::log_line(&l), lost);
            if capture.is_ok() {
                stage = None;
                self.alert(Level::Warning, format!("Les calques de la scène sont impossibles sur ce PC ({e}). Seul le jeu est filmé."));
            }
        }
        // Même après un échec, le jeton a pu changer.
        let _ = save("source.json", &saved);
        self.source = Some(saved);
        let capture = capture?;
        let i = capture.info.clone();
        let name = self.source.as_ref().and_then(|s| s.name.clone());
        self.edit(|s| {
            if let Some(src) = &mut s.source {
                src.name = name;
                (src.size, src.max_fps, src.direct) = (Some((i.width, i.height)), i.max_fps, Some(i.direct));
            }
        });
        if let Some(hz) = i.max_fps.filter(|hz| hz + 1.0 < set.fps as f64) {
            self.alert(Level::Warning, format!("L'écran est réglé sur {hz:.0} Hz : la vidéo à {} images/s contiendra des images répétées.", set.fps));
        }

        let mut tracks = Tracks::new(&set.audio, set.separate_tracks)?;
        let format = Format { codec: set.codec, width: i.width, height: i.height, fps: set.fps, audio: tracks.describe() };
        let mixer = Arc::new(Mutex::new(Mixer::new(sound::now(), set.audio)));
        mixer.lock().unwrap().denoise(set.mic_denoise);
        let m = mixer.clone();
        let sink: Sink = Arc::new(move |t, at, pcm: &[f32]| m.lock().unwrap().push(t, at, pcm));
        let sound = Some(hear(listen(&set), sink.clone(), self.tx.clone()));
        let stop = Arc::new(AtomicBool::new(false));
        let (m, s, hub) = (mixer.clone(), stop.clone(), self.hub.clone());
        let mix = std::thread::Builder::new().name("mélange".into()).spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let (next, wait) = {
                    let (mut m, now) = (m.lock().unwrap(), sound::now());
                    (m.pull(now), m.wait(now))
                };
                match next {
                    Some((pts, pcm)) => {
                        let blocks = tracks.encode(pts, &pcm);
                        let mut hub = hub.lock().unwrap();
                        blocks.into_iter().for_each(|b| hub.audio(b));
                    }
                    // Réveillé une fois par bloc, pas plus.
                    None => std::thread::sleep(wait),
                }
            }
        });
        Ok(Session { capture, local: None, live: None, preview: None, format, mixer, stage, stop, mix: mix.ok(), sink, sound })
    }

    /// Ajoute l'encodeur commun à l'enregistrement et aux clips.
    fn local(&mut self) -> Res<Format> {
        let set = self.settings();
        let hub = self.hub.clone();
        let s = self.session()?;
        if s.local.is_none() {
            let fps = s.format.fps;
            s.format.codec = set.codec;
            let spec = EncoderSpec { codec: set.codec, rate: rate(&set), fps, max_height: None };
            {
                let mut h = hub.lock().unwrap();
                (h.last, h.seen) = (None, Some(Instant::now()));
            }
            s.local = Some(s.capture.add(spec, move |p| hub.lock().unwrap().local(p, fps))?);
        }
        Ok(s.format.clone())
    }

    fn key(&self) {
        if let Some((s, b)) = self.session.as_ref().and_then(|s| Some((s, s.local.as_ref()?))) {
            s.capture.force_key(b);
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
        if self.hub.lock().unwrap().file.is_some() {
            return Ok(());
        }
        let format = self.local()?;
        let path = self.file("Sillage", "mp4")?;
        let out = FileOutput::start(path.clone(), &format)?;
        {
            let mut h = self.hub.lock().unwrap();
            h.file = Some(out);
            (h.end, h.lost, h.cut) = (None, 0, Cut::default());
        }
        self.key();
        self.edit(|s| s.recording = Some(Recording { path, ..Default::default() }));
        Ok(())
    }

    fn stop_recording(&mut self) -> Res<()> {
        self.hub.lock().unwrap().end = Some(sound::now());
        self.edit(|s| s.recording = None);
        if self.session.is_some() && self.hub.lock().unwrap().file.is_some() {
            let end = Instant::now() + LATE_SOUND;
            self.remember_image();
            std::thread::sleep(end.saturating_duration_since(Instant::now()));
        }
        let file = self.hub.lock().unwrap().file.take();
        let r = file.map(FileOutput::finish);
        self.release();
        if let Some(r) = r {
            let path = r?;
            self.make_room(&path);
            self.edit(|s| s.last_recording = Some(path));
        }
        Ok(())
    }

    fn save_clip(&mut self, seconds: Option<u32>) -> Res<()> {
        let pressed = sound::now();
        let ready = self.hub.lock().unwrap().replay.is_some();
        if ready {
            self.remember_image();
        }
        let Some(s) = self.session.as_ref().filter(|_| ready) else {
            return Err("activez d'abord les clips".into());
        };
        let (format, path, tx) = (s.format.clone(), self.file("Clip", "mp4")?, self.tx.clone());
        let (hub, end) = (self.hub.clone(), pressed);
        std::thread::spawn(move || {
            platform::disk::after_the_game(true);
            std::thread::sleep(LATE_SOUND);
            let mut packets = hub.lock().unwrap().replay.as_ref().map(ReplayBuffer::snapshot).unwrap_or_default();
            packets.retain(|p| !matches!(p, Packet::Video(v) if v.pts > end));
            if let Some(n) = seconds {
                keep_last(&mut packets, end - n as i64 * 1_000_000_000);
            }
            let marks = hub.lock().unwrap().marks.clone();
            let r = write_clip(&path, &format, &packets, &marks).map(|_| path);
            let _ = tx.send(Msg::ClipSaved(r));
        });
        Ok(())
    }

    fn start_stream(&mut self, test: bool) -> Res<()> {
        if self.testing {
            self.stop_stream();
        }
        if self.hub.lock().unwrap().live.is_some() {
            return Ok(());
        }
        let set = self.settings();
        let mut target = super::live::Target::new(&set)?;
        if test {
            target.test();
        }
        // Twitch n'accepte que le H.264 pour tout le monde ; YouTube prend aussi HEVC et AV1.
        let codec = if set.service == Service::YouTube { set.codec } else { Codec::H264 };
        let hub = self.hub.clone();
        let s = self.session()?;
        let format = Format { codec, ..s.format.clone() };
        let live = Arc::new(Live::start(target, format, set.stream_kbps));
        let spec = EncoderSpec { codec, rate: Rate::Constant(set.stream_kbps), fps: s.format.fps, max_height: None };
        let out = live.clone();
        s.live = Some(s.capture.add(spec, move |p| out.video(&p))?);
        hub.lock().unwrap().live = Some(live);
        // L'essai ne doit pas s'afficher comme un direct.
        if !test {
            self.edit(|st| st.stream = Some(Stream { status: StreamStatus::Connecting, since: None, kbps: 0, dropped: 0 }));
        }
        Ok(())
    }

    fn stop_stream(&mut self) {
        let live = self.hub.lock().unwrap().live.take();
        if let Some(s) = &mut self.session {
            if let Some(b) = s.live.take() {
                s.capture.remove(b);
            }
        }
        if let Some(l) = live {
            l.stop();
        }
        self.testing = false;
        self.edit(|s| {
            s.stream = None;
            s.stream_test.iter_mut().for_each(|t| t.running = false);
        });
    }

    /// Arrête ce qui ne sert plus à personne.
    fn release(&mut self) {
        let (local, live) = {
            let h = self.hub.lock().unwrap();
            (h.file.is_some() || h.replay.is_some(), h.live.is_some())
        };
        let Some(s) = &mut self.session else { return };
        if !local {
            if let Some(b) = s.local.take() {
                s.capture.remove(b);
            }
        }
        if !local && !live && s.preview.is_none() {
            self.session = None;
            self.edit(|s| s.levels = [0.0; 3]);
        }
    }

    /// La capture s'est arrêtée toute seule : on sauve ce qui peut l'être et on le dit.
    fn lost(&mut self, why: &str) {
        let (file, had_replay, had_live) = {
            let mut h = self.hub.lock().unwrap();
            (h.file.take(), h.replay.take().is_some(), h.live.is_some())
        };
        let recording = file.is_some();
        let saved = file.map(FileOutput::finish);
        self.stop_stream();
        self.hide_preview();
        self.session = None;
        self.edit(|s| {
            (s.recording, s.replay, s.levels) = (None, None, [0.0; 3]);
            if let Some(Ok(p)) = &saved {
                s.last_recording = Some(p.clone());
            }
        });
        let what = match (recording, had_live, had_replay) {
            (true, true, _) => "L'enregistrement et le stream se sont arrêtés",
            (true, ..) => "L'enregistrement s'est arrêté",
            (_, true, _) => "Le stream s'est arrêté",
            _ if had_replay => "Les clips se sont arrêtés",
            _ => "L'aperçu s'est arrêté",
        };
        let end = match saved {
            Some(Ok(_)) => " La vidéo est sauvegardée jusque-là.",
            Some(Err(_)) => " La vidéo n'a pas pu être terminée.",
            None => "",
        };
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
            let mut h = self.hub.lock().unwrap();
            let now = sound::now();
            let keep = self.edit(|s| s.settings.clip_seconds) as i64 * 1_000_000_000;
            h.marks.retain(|t| now - t < keep);
            let levels = self.session.as_ref().map(|s| s.mixer.lock().unwrap().levels);
            let mut s = self.state.lock().unwrap();
            if let (Some(r), Some(f)) = (&mut s.recording, &h.file) {
                (r.bytes, r.lost, r.seconds) = (f.bytes(), h.lost, h.cut.seconds());
                r.marks.clone_from(&f.marks.lock().unwrap());
                full = f.failed();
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
            if h.file.is_some() || h.replay.is_some() {
                stuck = h.seen.is_some_and(|t| t.elapsed() > Duration::from_secs(4));
            }
        }
        self.measure();
        let dir = self.settings().folder.unwrap_or_else(|| videos_once().clone());
        let free = desktop::free_disk(&dir);
        self.edit(|s| s.free_disk = free);
        if stuck {
            self.lost("l'encodeur ne donne plus d'images");
        } else if full {
            self.lost("le fichier ne peut plus être écrit, le disque est peut-être plein");
        }
        if self.testing {
            self.follow_test();
        }
        // Le stream s'est arrêté pour de bon : clé refusée ou coupure trop longue.
        let ended = self.hub.lock().unwrap().live.as_ref().and_then(|l| l.ended());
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
        self.hub.lock().unwrap().live.iter().for_each(|l| l.status(&mut st));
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
        let new = (Instant::now(), platform::cpu_seconds(), platform::encoder_seconds(), self.hub.lock().unwrap().images);
        if let Some(old) = self.usage.replace(new) {
            let span = (new.0 - old.0).as_secs_f64();
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
            let share = |a: f64, b: f64| ((b - a) / span * 100.0).max(0.0) as f32;
            let stats = Stats {
                cpu: share(old.1, new.1) / cores as f32,
                encoder: old.2.zip(new.2).map(|(a, b)| share(a, b)),
                fps: ((new.3 - old.3) as f64 / span) as f32,
            };
            self.edit(|s| s.stats = Some(stats));
        }
    }

    fn quit(&mut self) {
        self.hide_preview();
        self.stop_stream();
        self.hub.lock().unwrap().replay = None;
        if let Err(e) = self.stop_recording() {
            self.alert(Level::Error, e);
        }
        self.session = None;
    }
}

/// Le dossier Vidéos est demandé une seule fois au bureau.
fn videos_once() -> &'static PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(desktop::videos)
}
