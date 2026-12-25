//! Moteur simulé, pour l'interface et ses captures d'écran.

use super::api::*;
use super::{Engine, Msg};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub fn start(on_change: impl Fn() + Send + 'static) -> Engine {
    let (tx, rx) = mpsc::channel::<Msg>();
    let state = Arc::new(Mutex::new(State { clip_shortcut: Some("Alt+F10".into()), free_disk: Some(412_000_000_000), ..Default::default() }));
    let shared = state.clone();
    std::thread::spawn(move || loop {
        let cmd = rx.recv_timeout(Duration::from_millis(100));
        if matches!(cmd, Err(mpsc::RecvTimeoutError::Disconnected)) {
            return;
        }
        let mut s = shared.lock().unwrap();
        let asked = cmd.is_ok();
        if let Ok(Msg::User(c)) = cmd {
            apply(&mut s, c);
        }
        let live = s.recording.is_some() || s.replay.is_some() || s.stream.is_some();
        let max = s.settings.clip_seconds as f32;
        if let Some(r) = &mut s.recording {
            r.bytes += 437_500;
        }
        if let Some(r) = &mut s.replay {
            r.seconds = (r.seconds + 0.1).min(max);
            r.bytes = (r.seconds * 4_375_000.0) as u64;
        }
        if let Some(st) = &mut s.stream {
            if st.status == StreamStatus::Connecting {
                (st.status, st.since) = (StreamStatus::Live, Some(Instant::now()));
            }
        }
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        for i in 0..3 {
            let wave = (0.5 + 0.35 * (t * (2.0 + i as f64)).sin()) as f32;
            s.levels[i] = if live && s.settings.audio[i].enabled { wave * s.settings.audio[i].volume.min(1.0) } else { 0.0 };
        }
        drop(s);
        if live || asked {
            on_change();
        }
    });
    Engine { tx, state, thread: Default::default() }
}

fn apply(s: &mut State, c: Command) {
    let folder = std::path::PathBuf::from("/home/joueur/Vidéos/Sillage");
    match c {
        Command::ChooseSource(kind) => {
            s.source = Some(Source { kind, size: Some((1920, 1080)), max_fps: Some(360.0), direct: Some(true), thumbnail: None });
        }
        Command::SetSettings(n) => s.settings = n,
        Command::StartRecording => {
            s.recording = Some(Recording { since: Instant::now(), path: folder.join("Jeu 2026-12-25 21-46.mp4"), bytes: 0, lost: 0 });
        }
        Command::StopRecording => s.last_recording = s.recording.take().map(|r| r.path),
        Command::SetReplay(on) => s.replay = on.then_some(Replay { seconds: 0.0, bytes: 0 }),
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
        Command::SetAudio(t, a) => s.settings.audio[t as usize] = a,
        Command::DismissAlert => s.alert = None,
        Command::Check => s.check = Some(Check { running: false, lines: vec!["6 essais réussis sur 6".into()] }),
        Command::Choose(_) => s.choices = None,
        Command::Quit => {}
    }
}
