use crate::bits::*;
use crate::mp4::Mp4Writer;
use std::io::Cursor;

/// Sépare un flux de test en images grâce aux délimiteurs que ffmpeg y a mis.
fn units(codec: Codec, d: &[u8]) -> Vec<Vec<u8>> {
    let mark: &[u8] = match codec {
        Codec::H264 => &[0, 0, 0, 1, 9],
        Codec::Hevc => &[0, 0, 0, 1, 0x46],
        Codec::Av1 => &[0x12, 0],
    };
    if codec == Codec::Av1 {
        // Parcours OBU par OBU : 0x12 0x00 peut apparaître dans les données.
        let (mut out, mut i): (Vec<Vec<u8>>, usize) = (vec![], 0);
        while i < d.len() {
            let (mut n, mut size, mut k) = (0, 0usize, i + 1);
            loop {
                size |= ((d[k] & 127) as usize) << n;
                n += 7;
                k += 1;
                if d[k - 1] < 128 { break }
            }
            if d[i..].starts_with(mark) { out.push(vec![]) }
            out.last_mut().unwrap().extend(&d[i..k + size]);
            i = k + size;
        }
        return out;
    }
    let at: Vec<usize> = (0..d.len()).filter(|&i| d[i..].starts_with(mark)).chain([d.len()]).collect();
    at.windows(2).map(|w| d[w[0]..w[1]].to_vec()).collect()
}

#[test]
fn mux() {
    let dir = std::env::var("STREAMS").unwrap_or("/tmp/s".into());
    for (file, codec) in [("a.h264", Codec::H264), ("a.hevc", Codec::Hevc), ("a.av1", Codec::Av1), ("b.av1", Codec::Av1)] {
        let d = std::fs::read(format!("{dir}/{file}")).unwrap();
        let mut w = Mp4Writer::new(Cursor::new(vec![]), codec, 1920, 1080, 60);
        let u = units(codec, &d);
        assert_eq!(u.len(), 150, "{file}");
        for x in &u { w.push(to_sample(codec, x)).unwrap(); }
        assert_eq!(w.coded_size().1, if file == "b.av1" { 1082 } else { 1080 });
        let (n, c) = w.finish().unwrap();
        assert_eq!(n, 150);
        std::fs::write(format!("{dir}/{file}.mp4"), c.into_inner()).unwrap();
        // Même vidéo, mais « plantage » avant la fin : jamais finalisée.
        let mut w = Mp4Writer::new(std::fs::File::create(format!("{dir}/{file}.crash.mp4")).unwrap(), codec, 1920, 1080, 60);
        for x in &u { w.push(to_sample(codec, x)).unwrap(); }
    }
}

#[test]
fn escape() {
    assert_eq!(unescape(&[1, 0, 0, 3, 0, 0, 3, 1]), [1, 0, 0, 0, 0, 1]);
}

/// Écrit les flux de test au format lu par le faux pilote (mock/mock.c).
#[test]
#[cfg(not(windows))]
fn write_mock_streams() {
    for (file, codec) in [("a.h264", Codec::H264), ("a.hevc", Codec::Hevc), ("b.av1", Codec::Av1)] {
        let u = units(codec, &std::fs::read(format!("/tmp/s/{file}")).unwrap());
        let mut off = vec![0u32];
        u.iter().for_each(|x| off.push(off.last().unwrap() + x.len() as u32));
        let mut out: Vec<u8> = off.iter().flat_map(|o| o.to_le_bytes()).collect();
        u.iter().for_each(|x| out.extend(x));
        std::fs::write(format!("/tmp/s/{}.units", codec.name()), out).unwrap();
    }
}

/// Encodeur complet contre le faux pilote AMD, puis fichier MP4.
#[test]
#[cfg(windows)]
fn encoder_with_mock() {
    use crate::engine::platform::amf::Encoder;
    use crate::engine::video::{EncoderSpec, Rate};
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let dir = std::env::var("STREAMS").unwrap_or("Z:/tmp/s".into());
    for codec in Codec::ALL {
        for rate in [Rate::Quality(30), Rate::Quality(21), Rate::Constant(6000)] {
            let e = unsafe { Encoder::new(8 as *mut _, &EncoderSpec { codec, rate, fps: 60, max_height: None, key_seconds: 2 }, 1920, 1080) }.unwrap();
            assert!(!e.headers.is_empty());
            let out = std::fs::File::create(format!("{dir}/mock-{}.mp4", codec.name())).unwrap();
            let mut w = Mp4Writer::new(out, codec, 1920, 1080, 60);
            let (mut sent, mut got) = (0, 0);
            loop {
                while sent < 150 && unsafe { e.submit(8 as *mut _, sent * 10_000_000 / 60, sent == 0) }.unwrap() { sent += 1; }
                if sent == 150 { e.drain(); }
                match e.output().unwrap() {
                    Some(d) if d.is_empty() => {}
                    Some(d) => { got += 1; w.push(to_sample(codec, &d)).unwrap(); }
                    None => break,
                }
            }
            assert_eq!((got, w.finish().unwrap().0), (150, 150));
        }
    }
    unsafe {
        let h = LoadLibraryW(w!("amfrt64.dll")).unwrap();
        type F = unsafe extern "C" fn() -> i32;
        let f = |n| std::mem::transmute::<unsafe extern "system" fn() -> isize, F>(GetProcAddress(h, n).unwrap())();
        assert_eq!((f(s!("mock_live")), f(s!("mock_unknown"))), (0, 0), "objets non libérés, réglages inconnus");
        assert!(f(s!("mock_props")) > 80);
    }
}

#[test]
#[cfg(windows)]
fn driver_version_line() {
    let t = "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\\0000\r\n    RadeonSoftwareVersion    REG_SZ    26.12.1\r\n";
    assert_eq!(crate::engine::platform::parse_reg(t).as_deref(), Some("26.12.1"));
    assert_eq!(crate::engine::platform::parse_reg("ERROR"), None);
}

/// Son et image restent calés : un bip et une image clé au même instant, dans le fichier et dans un clip.
#[test]
fn audio_video_sync() {
    write_sync_videos("son", "clip");
}

/// Écrit une vidéo avec un bip à 1,000 s, puis un clip tiré des mêmes images.
pub fn write_sync_videos(full: &str, clip: &str) {
    use crate::engine::{api::*, audio::*, output::*};
    use std::sync::Arc;
    let dir = std::env::var("STREAMS").unwrap_or("/tmp/s".into());
    let on = [AudioTrack { enabled: true, volume: 1.0 }; 3];
    let start = 5_000_000_000_000i64;
    let (mut mixer, mut tracks) = (Mixer::new(start, on), Tracks::new(&on, true).unwrap());
    let mut packets = vec![];
    // Micro : un bip de 10 ms à 1,000 s après le début de la vidéo. Jeu : silence. Discord : rien du tout.
    let video0 = start + 333_000_000;
    for ms in (0..3000).step_by(10) {
        let at = start + ms * 1_000_000;
        let beep = at >= video0 + 1_000_000_000 && at < video0 + 1_010_000_000;
        let pcm: Vec<f32> = (0..960).map(|i| if beep { ((i / 2) as f32 * 0.2).sin() * 0.7 } else { 0.0 }).collect();
        // Une source réelle livre avec un peu de gigue.
        mixer.push(Track::Mic, at + (ms * 7919 % 9) * 1_000_000, &pcm);
        mixer.push(Track::Game, at, &[0.0; 960]);
        while let Some((pts, out)) = mixer.pull(at) {
            packets.extend(tracks.encode(pts, &out).into_iter().map(Packet::Audio));
        }
    }
    let d = std::fs::read(format!("{dir}/a.h264")).unwrap();
    for (i, u) in units(Codec::H264, &d).iter().enumerate().filter(|(i, _)| !(70..73).contains(i)) {
        packets.push(Packet::Video(Picture { pts: video0 + i as i64 * 1_000_000_000 / 60, sample: Arc::new(to_sample(Codec::H264, u)) }));
    }
    packets.sort_by_key(|p| match p { Packet::Video(v) => v.pts, Packet::Audio(b) => b.pts + 150_000_000 });
    let f = Format { codec: Codec::H264, width: 1920, height: 1080, fps: 60, audio: tracks.describe() };
    assert_eq!(f.audio.len(), 4);
    write_clip(format!("{dir}/{full}.mp4").as_ref(), &f, &packets, &[]).unwrap();
    let mut r = ReplayBuffer::new(1, u64::MAX);
    packets.iter().for_each(|p| r.push(p));
    assert!((1.0..3.1).contains(&r.seconds()) || r.seconds() == 1.0, "{}", r.seconds());
    write_clip(format!("{dir}/{clip}.mp4").as_ref(), &f, &r.snapshot(), &[]).unwrap();
}

/// Envoie chaque format à un vrai serveur RTMP (ffmpeg) et vérifie que toutes les images arrivent.
#[test]
fn rtmp_all_codecs() {
    use crate::engine::{api::*, audio::*, live::*, output::*, platform::aac::Aac};
    use std::sync::Arc;
    use std::time::Duration;
    let dir = std::env::var("STREAMS").unwrap_or("/tmp/s".into());
    for (i, (file, codec)) in [("a.h264", Codec::H264), ("a.hevc", Codec::Hevc), ("a.av1", Codec::Av1)].into_iter().enumerate() {
        let (url, out) = (format!("rtmp://127.0.0.1:{}/app", 19360 + i), format!("{dir}/{file}.flv"));
        let mut server = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-listen", "1", "-i", &format!("{url}/cle"), "-c", "copy", &out])
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let set = Settings { service: Service::Custom, stream_url: url, stream_key: "cle".into(), ..Default::default() };
        let mut aac = Aac::new(192_000).unwrap();
        let f = Format { codec, width: 1920, height: 1080, fps: 60, audio: vec![("Mélange", aac.config.clone())] };
        let live = Live::start(Target::new(&set).unwrap(), f, 6000);
        let mut s = Stream { status: StreamStatus::Connecting, since: None, kbps: 0, dropped: 0 };
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            live.status(&mut s);
            if s.status == StreamStatus::Live { break }
        }
        assert_eq!(s.status, StreamStatus::Live, "{file} : {:?}", live.ended());
        let d = std::fs::read(format!("{dir}/{file}")).unwrap();
        for (n, u) in units(codec, &d).iter().enumerate() {
            let pts = 7_000_000_000 + n as i64 * 1_000_000_000 / 60;
            live.video(&Picture { pts, sample: Arc::new(to_sample(codec, u)) });
            if let Some(b) = aac.encode(&[0; 2048]) {
                live.audio(&Block { track: 0, pts, data: b.into() });
            }
        }
        std::thread::sleep(Duration::from_secs(1));
        live.stop();
        server.wait().unwrap();
        let n = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-count_frames", "-select_streams", "v", "-show_entries", "stream=codec_name,nb_read_frames", "-of", "csv=p=0", &out])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&n.stdout).trim(), format!("{},150", codec.name()));
    }
}

/// Fait le tour des services de Windows sur une vraie machine, même sans carte AMD.
/// `cargo test -- --ignored --nocapture windows_pc`
#[test]
#[ignore]
#[cfg(windows)]
fn windows_pc() {
    use crate::engine::{api::*, platform::*};
    use std::sync::{atomic::*, Arc, Mutex};
    use std::time::Duration;
    prepare();
    describe(|l| println!("{l}"));
    println!("vidéos : {:?}, heure : {}, libre : {:?}", desktop::videos(), desktop::stamp(), desktop::free_disk(&desktop::videos()));
    assert!(desktop::free_disk(&desktop::videos()).is_some());
    // Une fenêtre à capturer et un programme qui fait du bruit.
    let mut pad = std::process::Command::new("notepad.exe").spawn().unwrap();
    std::thread::sleep(Duration::from_secs(4));
    for k in [SourceKind::Screen, SourceKind::Window] {
        println!("{k:?} : {:?}", choices(k));
    }
    println!("caméras : {:?}", camera::list());
    println!("sons : {:?}", sound::list());
    let r = choose(SourceKind::Screen);
    println!("écran : {r:?}");
    let list = choices(SourceKind::Window).unwrap();
    for c in &list {
        let r = take(c.id);
        println!("{} : {r:?}", c.title);
    }
    let mut saved = choose(SourceKind::Screen).unwrap().0;
    let c = open(&mut saved, crate::engine::video::Shape { fps: 60, max_height: Some(720), stage: None }, |l| println!("{l}"), |e| println!("arrêt : {e}"));
    println!("capture : {:?}", c.map(|c| c.info.clone()));
    let heard: Arc<Mutex<[usize; 3]>> = Arc::default();
    let h = heard.clone();
    let s = sound::Sound::start(Default::default(), Arc::new(move |t, _, pcm: &[f32]| h.lock().unwrap()[t as usize] += pcm.len() / 2), |e| println!("son : {e}"));
    std::thread::sleep(Duration::from_secs(3));
    drop(s);
    println!("échantillons reçus en 3 s (jeu, micro, voix) : {:?}", heard.lock().unwrap());
    let got = Arc::new(AtomicU32::new(0));
    let g = got.clone();
    remote::listen(move |w| g.fetch_add((w == "clip") as u32, Ordering::SeqCst).to_string().clear());
    std::thread::sleep(Duration::from_millis(300));
    for _ in 0..3 {
        assert!(remote::send("clip"));
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(got.load(Ordering::SeqCst), 3);
    let (tx, rx) = std::sync::mpsc::channel();
    let keys = shortcuts(Settings::default().keys, move |k| drop(tx.send(k)), |_, _| {});
    println!("raccourcis : {:?}", rx.recv_timeout(Duration::from_secs(2)));
    keys.set([(Action::Mark, "Ctrl+Shift+M".into()), (Action::Clip, "Alt+Nimporte".into())].into());
    println!("raccourcis : {:?}", rx.recv_timeout(Duration::from_secs(2)));
    let _ = pad.kill();
    let _ = pad.wait();
}

/// Le filtre du micro retire le souffle, garde la voix, et ne la décale pas.
#[test]
fn denoise() {
    use crate::engine::{api::*, audio::*};
    let on = [AudioTrack { enabled: true, volume: 1.0 }; 3];
    // Fausse voix : fondamentale qui glisse, harmoniques, syllabes, avec des silences d'une seconde.
    let mut phase = 0f32;
    let voice: Vec<f32> = (0..48_000 * 8)
        .map(|i| {
            let t = i as f32 / 48_000.0;
            phase += (130.0 + 30.0 * (t * 5.0).sin()) / 48_000.0;
            let sum: f32 = (1..20).map(|h| (phase * h as f32 * std::f32::consts::TAU).sin() / h as f32).sum();
            if t as u32 % 2 == 1 { sum * 0.15 * (t * 12.0).sin().abs() } else { 0.0 }
        })
        .collect();
    let mut seed = 1u32;
    let noisy: Vec<f32> = voice
        .iter()
        .map(|v| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            v + ((seed >> 16) as f32 / 65536.0 - 0.5) * 0.02
        })
        .collect();
    let mut m = Mixer::new(0, on);
    m.denoise(true);
    let mut out = vec![];
    for (i, part) in noisy.chunks(480).enumerate() {
        let at = i as i64 * 10_000_000;
        m.push(Track::Mic, at, &part.iter().flat_map(|v| [*v, *v]).collect::<Vec<_>>());
        while let Some((_, b)) = m.pull(at) {
            out.extend(b[2].iter().map(|s| s[0]));
        }
    }
    let power = |d: &[f32]| d.iter().map(|v| v * v).sum::<f32>() / d.len() as f32;
    let quiet = 48_000 * 4 + 10_000..48_000 * 5 - 5_000;
    let loud = 48_000 * 5 + 5_000..48_000 * 6 - 5_000;
    let less = 10.0 * (power(&noisy[quiet.clone()]) / power(&out[quiet]).max(1e-12)).log10();
    let kept = power(&out[loud.clone()]) / power(&voice[loud.clone()]);
    let score = |lag: i64| loud.clone().map(|i| voice[i] * out[(i as i64 + lag) as usize]).sum::<f32>();
    let lag = (-1500..1500).max_by(|a, b| score(*a).total_cmp(&score(*b))).unwrap();
    println!("souffle : -{less:.0} dB, voix gardée : {:.0} %, décalage : {lag} échantillons", kept * 100.0);
    assert!(less > 15.0 && kept > 0.5 && lag.abs() < 100);
}

#[cfg(windows)]
#[test]
fn key_names() {
    use crate::engine::platform::parse_key;
    assert_eq!(parse_key("Alt+F10").map(|k| (k.0 .0, k.1)), Some((1, 0x79)));
    assert_eq!(parse_key("ctrl + maj + m").map(|k| (k.0 .0, k.1)), Some((6, b'M' as u16)));
    assert!(parse_key("Alt+Nimporte").is_none() && parse_key("Ctrl").is_none());
}

/// Assemble une scène avec Direct2D sur la carte logicielle de Windows et vérifie quelques pixels.
#[cfg(windows)]
#[test]
fn compose_scene() {
    use crate::engine::{api::*, platform::{compose::Canvas, video::*}, scene::*, video::copy};
    use std::sync::Arc;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::{Direct3D::*, Direct3D11::*, Dxgi::Common::*};
    unsafe {
        let (mut dev, mut ctx) = (None, None);
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).unwrap();
        let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
        // Un « jeu » rouge, en BVR.
        let pixels = [0u8, 0, 255, 255].repeat(640 * 360);
        let d = D3D11_TEXTURE2D_DESC {
            Width: 640, Height: 360, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr() as _, SysMemPitch: 640 * 4, SysMemSlicePitch: 0 };
        let mut game = None;
        dev.CreateTexture2D(&d, Some(&init), Some(&mut game)).unwrap();
        let blue = Thumbnail { width: 10, height: 10, rgba: [0, 0, 255, 128].repeat(100) };
        let layers = [
            Placed { content: Content::Capture, rect: [0.0, 0.0, 0.5, 0.5] },
            Placed { content: Content::Picture(Arc::new(blue)), rect: [0.25, 0.0, 0.5, 0.5] },
        ];
        let mut c = Canvas::new(&dev, (1280, 720)).unwrap();
        c.draw(&game.unwrap(), (640, 360), &layers).unwrap();
        let out = readable(&dev, &c.texture).unwrap();
        ctx.CopyResource(&out, &c.texture);
        let t = read(&ctx, &out, copy).unwrap();
        let at = |x: usize, y: usize| [0, 1, 2].map(|i| t.rgba[(y * 1280 + x) * 4 + i]);
        println!("{:?} {:?} {:?} {:?}", at(100, 100), at(600, 100), at(700, 100), at(100, 600));
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 6);
        assert!(near(at(100, 100), [255, 0, 0]) && near(at(600, 100), [127, 0, 128]));
        assert!(near(at(700, 100), [0, 0, 128]) && near(at(100, 600), [0, 0, 0]));
    }
}

#[test]
fn only_our_files_can_be_erased() {
    use crate::engine::core::video_stamp;
    assert_eq!(video_stamp("Clip 2026-12-25 21-46-03.mp4"), Some("2026-12-25 21-46-03"));
    assert_eq!(video_stamp("Sillage 2026-12-25 21-46-03 (2).mp4"), Some("2026-12-25 21-46-03"));
    for other in ["Ma finale.mp4", "Clip 2026-12-25 21-46-03 finale.mp4", "Clip 2026-12-25 21-46-03 (coupé).mp4", "Clip é.mp4", "Capture 2026-12-25 21-46-03.png"] {
        assert_eq!(video_stamp(other), None, "{other}");
    }
}

/// Coupe une vraie vidéo de chaque format et relit le résultat.
#[test]
fn lossless_cut() {
    let dir = std::env::var("STREAMS").unwrap_or("/tmp/s".into());
    // Ses propres fichiers : les autres essais écrivent les leurs en même temps.
    write_sync_videos("a-couper", "a-couper-clip");
    for name in ["a-couper", "a-couper-clip"] {
        let from = format!("{dir}/{name}.mp4");
        let to = format!("{dir}/{name}-coupe.mp4");
        crate::cut::cut(from.as_ref(), to.as_ref(), 0.0, 1.0).unwrap();
        // Couper une coupe marche aussi : le fichier produit est lu en entier.
        crate::cut::cut(to.as_ref(), format!("{dir}/{name}-coupe2.mp4").as_ref(), 0.0, 0.5).unwrap();
        assert!(crate::cut::cut(from.as_ref(), to.as_ref(), 2.0, 1.0).is_err());
    }
}

/// De longues heures d'une carte son qui avance de 0,01 %, livrée avec de la gigue et des retards.
/// La voix ne doit ni se décaler de l'image, ni claquer.
#[test]
fn long_session_sound() {
    use crate::engine::{api::*, audio::*};
    let on = [AudioTrack { enabled: true, volume: 1.0 }; 3];
    let minutes: i64 = std::env::var("MINUTES").ok().and_then(|m| m.parse().ok()).unwrap_or(10);
    for ppm in [100.0, -100.0] {
        let mut m = Mixer::new(0, on);
        let turn = std::f64::consts::TAU;
        // Vraie durée d'un échantillon de cette carte.
        let real = 1.0 / (48_000.0 * (1.0 + ppm * 1e-6));
        let (mut n, mut clicks, mut worst, mut last, mut seed) = (0i64, 0, 0f64, [0f32; 2], 1u32);
        for i in 0..minutes * 6_000 {
            // Un signal dont la phase donne l'heure exacte où il a été joué.
            let pcm: Vec<f32> = (0..480).flat_map(|k| [200.0, 12.5].map(|hz| ((n + k) as f64 * real * hz * turn).sin() as f32 * 0.5)).collect();
            n += 480;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let jitter = (seed >> 16) as i64 % 8_000_000 + if i % 3_000 == 1_500 { 45_000_000 } else { 0 };
            let end = (n as f64 * real * 1e9) as i64;
            m.push(Track::Mic, end + jitter - 10_000_000, &pcm);
            while let Some((pts, out)) = m.pull(end) {
                for (k, s) in out[2].iter().enumerate() {
                    // Une sinusoïde ne peut pas changer plus vite que ceci.
                    let bend = (s[0] - 2.0 * last[1] + last[0]).abs();
                    clicks += (pts > 1_000_000_000 && bend > 0.01) as u32;
                    last = [last[1], s[0]];
                    if k == 0 && pts > 60_000_000_000 {
                        // Quart de période : 960 échantillons à 12,5 Hz.
                        let phase = (out[2][0][1] as f64).atan2(out[2][960][1] as f64) / turn - pts as f64 / 1e9 * 12.5;
                        let off = phase.rem_euclid(1.0);
                        worst = worst.max(off.min(1.0 - off) * 80.0);
                    }
                }
            }
        }
        println!("{ppm:+} ppm, {minutes} min : {clicks} cassures, décalage {worst:.2} ms au pire");
        assert!(std::env::var_os("ANCIEN").is_some() || (clicks == 0 && worst < 3.0));
    }
}

/// Un jeu trop détaillé ne doit pas remplir la mémoire : les derniers instants raccourcissent.
#[test]
fn replay_memory_is_capped() {
    use crate::engine::output::*;
    let mut r = ReplayBuffer::new(300, 50_000_000);
    for i in 0..60 * 120 {
        let sample = Sample { data: vec![0; 100_000], key: i % 120 == 0, ..Default::default() };
        r.push(&Packet::Video(Picture { pts: i * 1_000_000_000 / 60, sample: sample.into() }));
        assert!(r.bytes() < 50_000_000 + 2 * 12_000_000);
    }
    assert!((6.0..11.0).contains(&r.seconds()), "{}", r.seconds());
}

/// À 165 images/s, la durée de la vidéo doit tomber juste.
#[test]
fn odd_rates_do_not_drift() {
    let dir = std::env::var("STREAMS").unwrap_or("/tmp/s".into());
    let d = std::fs::read(format!("{dir}/a.h264")).unwrap();
    let u = units(Codec::H264, &d);
    let mut w = Mp4Writer::new(Cursor::new(vec![]), Codec::H264, 1920, 1080, 165);
    w.push(to_sample(Codec::H264, &u[0])).unwrap();
    // Une heure : une image, puis la suivante qui dure tout le reste.
    w.push(Sample { frames: 165 * 3600 - 1, ..to_sample(Codec::H264, &u[1]) }).unwrap();
    let file = w.finish().unwrap().1.into_inner();
    let at = file.windows(4).rposition(|b| b == b"mdhd").unwrap() + 4;
    let scale = u32::from_be_bytes(file[at + 20..at + 24].try_into().unwrap()) as u64;
    let length = u64::from_be_bytes(file[at + 24..at + 32].try_into().unwrap());
    assert_eq!(length, 3600 * scale);
}

/// L'aperçu ne demande que des images RVB d'un seul plan.
#[cfg(target_os = "linux")]
#[test]
fn preview_formats() {
    use crate::engine::platform::share::readable;
    let all = ["NV12:0x0100000000000002", "XR24", "AR24:0x0200000000801b04", "XR24:0x020000000086b704", "R8  :0x0"];
    assert_eq!(readable(all.iter().map(|s| s.to_string())), ["XR24", "AR24:0x0200000000801b04"]);
}

/// Plus le passage est long, plus l'image est petite ; un passage sans fin est refusé.
#[test]
fn light_version_fits() {
    use crate::engine::share_video::plan;
    let sizes: Vec<_> = [10.0, 30.0, 45.0, 90.0, 180.0].map(|s| plan(s, 9e6, 1440, 144).unwrap()).iter().map(|p| (p.height, p.fps)).collect();
    assert_eq!(sizes, [(1080, 60), (720, 60), (540, 60), (480, 30), (360, 30)]);
    assert_eq!(plan(5.0, 9e6, 720, 30).map(|p| (p.height, p.fps, p.kbps)), Ok((720, 30, 12_000)));
    assert!(plan(3600.0, 9e6, 1080, 60).is_err());
}

/// Le temps de dessin (partagé avec le jeu) et celui du circuit vidéo sont comptés à part.
#[cfg(target_os = "linux")]
#[test]
fn card_time() {
    use crate::engine::{platform::engines, video::GpuTime};
    let text = "drm-driver:\tamdgpu\ndrm-engine-gfx:\t1500000000 ns\ndrm-engine-compute:\t500000000 ns\ndrm-engine-enc:\t250000000 ns\ndrm-memory-vram:\t10 KiB";
    assert_eq!(engines(text), Some(GpuTime { draw: 2.0, video: 0.25 }));
    assert_eq!(engines("drm-client-id: 4"), None);
}
