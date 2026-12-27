//! Ligne de commande : essais, et ordres à l'app déjà ouverte.

use crate::bits::Codec;
use crate::engine::core::SavedSource;
use crate::engine::platform::{prepare, remote, sound};
use crate::engine::check;
use crate::engine::{api::*, Engine};
use crate::ui;
use std::time::Duration;

pub fn main() {
    // Lancé depuis un terminal, le programme y écrit quand même.
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    prepare();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("son") => sound_test(),
        Some("moteur") => engine_script(args.into_iter().skip(1)),
        Some("test") => {
            if let Err(e) = check::run(&mut SavedSource { kind: SourceKind::Screen, token: None, name: None }, |l| println!("{l}")) {
                println!("ÉCHEC : {e}");
            }
        }
        Some("essai") => {
            println!("1/2. Choisissez l'écran du jeu dans la fenêtre du bureau. Durée : 40 secondes.\n");
            if let Err(e) = check::run(&mut SavedSource { kind: SourceKind::Screen, token: None, name: None }, |l| println!("{l}")) {
                println!("ÉCHEC : {e}");
            }
            println!("\n2/2. Choisissez maintenant la fenêtre d'un jeu ou d'une vidéo avec du son. Parlez un peu : 12 secondes.\n");
            engine_script("fenetre clips enregistrer 12 clip arreter 1".split(' ').map(String::from));
        }
        // Lancé avec la session : l'icône seulement.
        Some("fond") => ui::run(false, true),
        // La fenêtre avec un moteur simulé, pour la dessiner sans carte AMD.
        Some("demo") => ui::run(true, false),
        Some(word) => {
            if !remote::send(word) {
                println!("Sillage n'est pas ouvert.");
            }
        }
        None => ui::run(false, false),
    }
}

/// Essai : écoute 5 secondes et affiche le niveau de chaque piste.
fn sound_test() {
    let peaks = std::sync::Arc::new(std::sync::Mutex::new([(0f32, 0usize); 3]));
    let p = peaks.clone();
    let s = sound::Sound::start(
        Default::default(),
        std::sync::Arc::new(move |t, _, pcm: &[f32]| {
            let mut p = p.lock().unwrap();
            let e = &mut p[t as usize];
            *e = (pcm.iter().fold(e.0, |m, v| m.max(v.abs())), e.1 + pcm.len() / 2);
        }),
        |e| println!("{e}"),
    );
    std::thread::sleep(Duration::from_secs(5));
    drop(s);
    println!("niveau maximal et échantillons reçus (jeu, micro, voix) : {:?}", peaks.lock().unwrap());
}

/// Pilote le moteur depuis le terminal, pour les essais :
/// `sillage moteur ecran enregistrer 5 clip arreter`. Un nombre fait attendre, en secondes.
fn engine_script(words: impl Iterator<Item = String>) {
    let e = Engine::start(|| {});
    let ready = || {
        std::thread::sleep(Duration::from_millis(150));
        while e.state().busy {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    for w in words {
        let mut set = e.state().settings;
        let c = match w.as_str() {
            "ecran" => Command::ChooseSource(SourceKind::Screen),
            "fenetre" => Command::ChooseSource(SourceKind::Window),
            "enregistrer" => Command::StartRecording,
            "arreter" => Command::StopRecording,
            w if w.starts_with("choix=") => {
                // Première fenêtre ou premier écran dont le nom contient ce mot.
                let list = e.state().choices.unwrap_or_default();
                list.iter().for_each(|c| println!("  {} ({})", c.title, c.app));
                Command::Choose(list.iter().find(|c| format!("{} {}", c.title, c.app).contains(&w[6..])).map(|c| c.id))
            }
            "clips" => Command::SetReplay(true),
            "sans-clips" => Command::SetReplay(false),
            "clip" => Command::SaveClip(None),
            "clip-court" => Command::SaveClip(Some(2)),
            "apercu" => Command::SetPreview(Some(Preview { fps: 30, gpu: false })),
            "sans-apercu" => Command::SetPreview(None),
            "sons" => Command::ListSound,
            "pause" => Command::Pause(true),
            "reprendre" => Command::Pause(false),
            "repere" => Command::Mark,
            "photo" => Command::Screenshot,
            "muet" => Command::MuteMic(true),
            "cameras" => Command::ListCameras,
            "scene-suivante" => Command::SetScene((set.scene + 1) % set.scenes.len()),
            "debit-internet" => Command::TestUpload,
            "essai-stream" => Command::TestStream,
            "test" => Command::Check,
            "stream" => Command::StartStream,
            "fin-stream" => Command::StopStream,
            w if w.starts_with("image=") => {
                if let Some(PreviewImage::Cpu(t)) = e.preview().as_ref().map(|f| &f.image) {
                    let mut ppm = format!("P6 {} {} 255\n", t.width, t.height).into_bytes();
                    ppm.extend(t.rgba.chunks(4).flat_map(|p| &p[..3]));
                    let _ = std::fs::write(&w[6..], ppm);
                }
                continue;
            }
            w => {
                if let Ok(s) = w.parse::<f64>() {
                    std::thread::sleep(Duration::from_secs_f64(s));
                    let s = e.state();
                    println!("aperçu {:?}, micros {:?}, programmes {:?}", e.preview(), s.mics, s.sound_apps);
                    println!("{:?}\n  {:?}\n  {:?}\n  {:?}\n  niveaux {:.2?}, {:?}, alerte {:?}", s.source, s.recording, s.replay, s.stream, s.levels, s.stats, s.alert);
                    println!("  {:?}\n  {:?}\n  {:?}\n  {:?}", s.gpu, s.modes, s.stream_plan, s.upload);
                    continue;
                }
                if ["codec=", "debit=", "hauteur=", "fps="].iter().any(|k| w.starts_with(k)) {
                    set.mode = Mode::Custom;
                }
                match w.split_once('=') {
                    Some(("mode", v)) => {
                        set.mode = Mode::ALL.into_iter().find(|m| format!("{m:?}").to_lowercase() == v).unwrap_or(Mode::Custom);
                    }
                    Some(("codec", v)) => set.codec = Codec::parse(v).unwrap_or(set.codec),
                    Some(("debit", v)) => (set.quality, set.record_kbps) = (Quality::Custom, v.parse().unwrap_or(set.record_kbps)),
                    Some(("hauteur", v)) => set.max_height = v.parse().ok(),
                    Some(("micro", v)) => set.mic = Some(v.into()),
                    Some(("voix", v)) => set.voice_app = Some(v.into()),
                    Some(("bruit", v)) => set.mic_denoise = v == "oui",
                    // Un calque de plus sur la scène en cours : camera=nom@x,y,l,h image=chemin@... texte=mots@...
                    Some((k @ ("camera" | "image-calque" | "texte" | "capture"), v)) => {
                        let (what, at) = v.rsplit_once('@').unwrap_or((v, "0,0,1,1"));
                        let n: Vec<f32> = at.split(',').filter_map(|x| x.parse().ok()).collect();
                        let kind = match k {
                            "camera" => LayerKind::Camera(what.into()),
                            "image-calque" => LayerKind::Image(what.into()),
                            "texte" => LayerKind::Text { text: what.replace('_', " "), color: [255, 255, 255, 255] },
                            _ => LayerKind::Capture,
                        };
                        let scene = set.scene;
                        let layers = &mut set.scenes[scene].layers;
                        if kind == LayerKind::Capture {
                            layers.retain(|l| l.kind != kind);
                        }
                        layers.push(Layer { kind, rect: n.try_into().unwrap_or([0.0, 0.0, 1.0, 1.0]), visible: true });
                    }
                    Some(("nouvelle-scene", v)) => {
                        set.scenes.push(Scene { name: v.into(), layers: vec![] });
                        set.scene = set.scenes.len() - 1;
                    }
                    Some(("limite", v)) => set.max_gb = v.parse().ok(),
                    Some(("leger", v)) => {
                        let n: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                        if let (Some(path), &[start, end, mb]) = (e.state().last_recording, &n[..]) {
                            e.send(Command::Share { path, start, end, max_mb: mb as u32 });
                        }
                    }
                    Some(("couper", v)) => {
                        let n: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                        if let (Some(path), Some(&start), Some(&end)) = (e.state().last_recording, n.first(), n.get(1)) {
                            e.send(Command::Cut { path, start, end });
                        }
                    }
                    Some(("fps", v)) => set.fps = v.parse().unwrap_or(set.fps),
                    Some(("url", v)) => (set.service, set.stream_url) = (Service::Custom, v.into()),
                    Some(("cle", v)) => set.stream_key = v.into(),
                    Some(("clip", v)) => set.clip_seconds = v.parse().unwrap_or(set.clip_seconds),
                    _ => println!("mot inconnu : {w}"),
                }
                Command::SetSettings(set)
            }
        };
        println!("> {w}");
        e.send(c);
        ready();
    }
    e.quit();
    let s = e.state();
    println!("fin : enregistrement {:?}, clip {:?}, raccourci {:?}, alerte {:?}", s.last_recording, s.last_clip, s.keys, s.alert);
}
