//! Moteur simulé, pour l'interface et ses captures d'écran.

use crate::hold::Hold;
use super::api::*;
use super::modes::{self, Pc};
use super::play::{Glimpse, Glimpses};
use super::{Engine, Msg};
use crate::bits::Codec;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub fn start(on_change: impl Fn() + Send + 'static) -> Engine {
    let (tx, rx) = mpsc::channel::<Msg>();
    let gpu = Gpu { name: "AMD Radeon RX 7900 XTX".into(), codecs: Codec::ALL.into(), problem: None };
    let first = State { keys: Settings::default().keys, free_disk: Some(412_000_000_000), gpu: Some(gpu), voice_found: Some("discord".into()), ..Default::default() };
    let state = Arc::new(Mutex::new(first));
    plan(&mut state.hold());
    let shared = state.clone();
    let preview: Arc<Mutex<Option<Arc<PreviewFrame>>>> = Default::default();
    let (images, mut n) = (preview.clone(), 0);
    let mut shared_before = false;
    std::thread::spawn(move || loop {
        let cmd = rx.recv_timeout(Duration::from_millis(33));
        if matches!(cmd, Err(mpsc::RecvTimeoutError::Disconnected)) {
            return;
        }
        let mut s = shared.hold();
        let asked = cmd.is_ok();
        // Une version légère se fait pour de vrai, si ce PC sait décoder la vidéo.
        if let Ok(Msg::User(Command::Share { path, start, end, max_mb })) = &cmd {
            s.share = Some(0.0);
            let (shared, path, start, end, max) = (shared.clone(), path.clone(), *start, *end, *max_mb);
            std::thread::spawn(move || {
                let to = path.with_file_name(format!("{} (léger).mp4", path.file_stem().unwrap_or_default().to_string_lossy()));
                let r = super::share_video::run(&path, &to, start, end, max, |p| shared.hold().share = Some(p));
                let mut s = shared.hold();
                s.share = None;
                match r {
                    Ok(()) => s.last_share = Some(to),
                    Err(text) => s.alert = Some(Alert { level: Level::Error, text }),
                }
            });
        }
        if let Ok(Msg::User(c)) = cmd {
            apply(&mut s, c);
        }
        let live = s.recording.is_some() || s.replay.is_some() || s.stream.is_some();
        let max = s.settings.clip_seconds as f32;
        if let Some(r) = &mut s.recording {
            if !r.paused {
                r.bytes += 145_800;
                r.seconds += 0.033;
            }
        }
        if let Some(r) = &mut s.replay {
            r.marks.iter_mut().for_each(|m| *m += 0.033);
            r.marks.retain(|m| *m < max);
            r.seconds = (r.seconds + 0.033).min(max);
            r.bytes = (r.seconds * 4_375_000.0) as u64;
        }
        if let Some(st) = &mut s.stream {
            if st.status == StreamStatus::Connecting {
                (st.status, st.since) = (StreamStatus::Live, Some(Instant::now()));
            }
        }
        if let Some(u) = s.upload.as_mut().filter(|u| u.running) {
            u.kbps += 700;
            u.running = u.kbps < 42_000;
        }
        plan(&mut s);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        for i in 0..3 {
            let wave = (0.5 + 0.35 * (t * (2.0 + i as f64)).sin()) as f32;
            let live = live && !(i == 1 && s.mic_muted);
            s.levels[i] = if live && s.settings.audio[i].enabled { wave * s.settings.audio[i].volume.min(1.0) } else { 0.0 };
        }
        let watch = s.preview;
        let sharing = std::mem::replace(&mut shared_before, s.share.is_some()) || s.share.is_some();
        s.stats = (live || s.preview).then_some(Stats { cpu: 0.6, encoder: Some(9.0), gpu: Some(1.2), fps: s.settings.fps as f32 });
        drop(s);
        n += 1;
        *images.hold() = watch.then(|| {
            let t = picture(n);
            Arc::new(PreviewFrame { width: t.width, height: t.height, image: PreviewImage::Cpu(Arc::new(t)) })
        });
        if live || asked || watch || sharing {
            on_change();
        }
    });
    Engine { tx, state, preview, last_image: Arc::new(Mutex::new(Some(Arc::new(picture(30))))), past: None, thread: Default::default() }
}

fn apply(s: &mut State, c: Command) {
    let folder = std::path::PathBuf::from("/home/joueur/Vidéos/Sillage");
    match c {
        Command::ChooseSource(kind) => {
            s.source = Some(Source { kind, name: Some("Xonotic (xonotic.exe)".into()), size: Some((1920, 1080)), max_fps: Some(360.0), direct: Some(true), thumbnail: None });
        }
        Command::SetPreview(on) => s.preview = on.is_some() && s.source.is_some(),
        Command::SetSettings(n) => {
            s.settings = n;
            plan(s);
        }
        Command::TestUpload => s.upload = Some(Upload { running: true, ..Default::default() }),
        Command::StartRecording => {
            s.recording = Some(Recording { path: folder.join("Sillage 2026-12-25 21-46-03.mp4"), ..Default::default() });
        }
        Command::StopRecording => s.last_recording = s.recording.take().map(|r| r.path),
        Command::SetReplay(on) => s.replay = on.then_some(Replay::default()),
        Command::SaveClip(_) if s.replay.is_some() => s.last_clip = Some(folder.join("Clip 2026-12-25 21-47.mp4")),
        Command::SaveClip(_) => {
            s.alert = Some(Alert { level: Level::Warning, text: "Activez d'abord les clips.".into() });
        }
        Command::StartStream if s.settings.stream_key.is_empty() => {
            s.alert = Some(Alert { level: Level::Error, text: "Il manque la clé de stream.".into() });
        }
        Command::StartStream => {
            let kbps = s.settings.stream_kbps;
            s.stream = Some(Stream { status: StreamStatus::Connecting, since: None, kbps, dropped: 0 });
        }
        Command::StopStream => s.stream = None,
        Command::ListSound => {
            let mic = |id: &str, name: &str| Device { id: id.into(), name: name.into() };
            s.mics = vec![mic("usb", "Micro USB"), mic("casque", "Micro du casque")];
            s.sound_apps = vec!["discord".into(), "firefox".into(), "xonotic".into()];
        }
        Command::Pause(on) => {
            if let Some(r) = &mut s.recording {
                r.paused = on;
            }
        }
        Command::Mark => {
            if let Some(r) = &mut s.recording {
                r.marks.push(r.seconds);
            }
            if let Some(r) = &mut s.replay {
                r.marks.push(0.0);
            }
        }
        Command::Screenshot => s.last_screenshot = Some(folder.join("Capture 2026-12-25 21-46-30.png")),
        Command::MuteMic(on) => s.mic_muted = on,
        Command::SetScene(n) => s.settings.scene = n.min(s.settings.scenes.len().saturating_sub(1)),
        Command::ListCameras => s.cameras = vec![Device { id: "webcam".into(), name: "Webcam HD".into() }],
        Command::TestStream => s.stream_test = Some(StreamTest { running: false, kbps: s.settings.stream_kbps, dropped: 0, ok: true }),
        Command::Share { .. } => {}
        Command::Cut { .. } => s.last_export = Some(folder.join("Clip 2026-12-25 21-47-10 (coupé).mp4")),
        Command::DismissAlert => s.alert = None,
        Command::Check => s.check = Some(Check {
            running: false,
            lines: vec!["6 essais réussis sur 6".into()],
            bench: Some(Bench {
                size: (1920, 1080),
                direct: Some(true),
                draw_ms: Some(0.2),
                video_ms: Some(1.9),
                max_fps: vec![(Codec::Av1, 420.0), (Codec::Hevc, 390.0), (Codec::H264, 350.0)],
            }),
        }),
        Command::Choose(_) => s.choices = None,
        Command::Quit => {}
    }
}

fn plan(s: &mut State) {
    let upload = s.upload.as_ref().filter(|u| !u.running).map(|u| u.kbps);
    let pc = Pc { codecs: Codec::ALL.into(), height: 1080, upload };
    modes::apply(&mut s.settings, &pc);
    (s.modes, s.stream_plan) = (modes::list(&pc), Some(modes::stream(&s.settings, &pc)));
}

/// Les images déjà vues par l'aperçu simulé.
pub fn glimpses(step: Duration, changed: impl Fn() + Send + 'static) -> Glimpses {
    let ((ask, asked), (tx, out)) = (mpsc::channel(), mpsc::channel());
    std::thread::spawn(move || {
        let (mut last, mut n) = (None::<Instant>, 0);
        while asked.recv().is_ok() {
            if last.is_none_or(|t| t.elapsed() >= step) {
                last = Some(Instant::now());
                n += 1;
                if tx.send(Glimpse { taken: Instant::now(), image: picture(n * 40) }).is_err() {
                    return;
                }
                changed();
            }
        }
    });
    Glimpses { ask, out }
}

/// Image de 480x270 : un dégradé et un carré blanc qui se déplace.
fn picture(n: u32) -> Thumbnail {
    let (width, height) = (480, 270);
    let left = n * 4 % (width - 40);
    let rgba = (0..width * height)
        .flat_map(|i| {
            let (x, y) = (i % width, i / width);
            if (left..left + 40).contains(&x) && (110..150).contains(&y) {
                [255; 4]
            } else {
                [(x / 4) as u8, 60 + (y / 3) as u8, 110, 255]
            }
        })
        .collect();
    Thumbnail { width, height, rgba }
}
