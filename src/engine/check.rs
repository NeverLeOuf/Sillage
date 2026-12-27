//! « Tester mon PC » : essaie chaque encodeur sur la vraie carte et dit ce qui marche.

use crate::hold::Hold;
use super::api::Bench;
use super::core::SavedSource;
use super::platform;
use super::video::{EncoderSpec, GpuTime, Rate, Shape};
use crate::bits::Codec;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// `line` reçoit chaque ligne du compte rendu.
pub fn run(source: &mut SavedSource, mut line: impl FnMut(String)) -> Result<Bench, String> {
    let mut bench = Bench { size: (1920, 1080), ..Default::default() };
    // Ce que notre propre fenêtre dessine n'est pas le coût de la capture.
    let idle = spent(Duration::from_secs(1));
    line(format!("Sillage {}", env!("CARGO_PKG_VERSION")));
    platform::describe(&mut line);
    let (mut good, mut all) = (0, 0);
    for fps in [60, 120] {
        let c = match platform::open(source, Shape { fps, ..Default::default() }, &mut line, |_| {}) {
            Ok(c) => c,
            Err(e) => {
                line(format!("{fps} images/s : ÉCHEC, {e}"));
                continue;
            }
        };
        let i = &c.info;
        (bench.size, bench.direct) = ((i.width, i.height), Some(i.direct));
        line(format!(
            "{}x{}, {fps} images/s, image {}{}",
            i.width,
            i.height,
            if i.direct { "directe" } else { "copiée par le processeur" },
            i.max_fps.map_or(String::new(), |m| format!(", le bureau en envoie {m:.0} au plus"))
        ));
        for codec in Codec::ALL {
            for rate in [Rate::Quality(21), Rate::Constant(6000)] {
                all += 1;
                let label = format!("  {} {}", codec.name(), if matches!(rate, Rate::Constant(_)) { "stream" } else { "fichier" });
                // dates, octets, images clés
                let seen: Arc<Mutex<(Vec<i64>, usize, usize)>> = Arc::default();
                let s = seen.clone();
                let b = c.add(EncoderSpec { codec, rate, fps, max_height: None, key_seconds: 2 }, move |p| {
                    let mut s = s.hold();
                    s.0.push(p.pts);
                    s.1 += p.sample.data.len();
                    s.2 += p.sample.key as usize;
                }, |_| {});
                let b = match b {
                    Ok(b) => b,
                    Err(e) => {
                        line(format!("{label} : ÉCHEC, {e}"));
                        continue;
                    }
                };
                std::thread::sleep(Duration::from_millis(500));
                let cpu = platform::cpu_seconds();
                let gpu = spent(Duration::from_secs(2));
                let cpu = (platform::cpu_seconds() - cpu) / 2.0 * 100.0;
                let ms = |used: f64, idle: f64| ((used - idle).max(0.0) * 1000.0 / fps as f64) as f32;
                let cost = gpu.zip(idle).map(|(g, i)| (ms(g.draw, i.draw), ms(g.video, i.video)));
                if let (Some((draw, video)), 60, Rate::Quality(_)) = (cost, fps, rate) {
                    // Le format le plus lourd compte.
                    bench.draw_ms = Some(bench.draw_ms.unwrap_or(0.0).max(draw));
                    bench.video_ms = Some(bench.video_ms.unwrap_or(0.0).max(video));
                }
                c.force_key(&b);
                std::thread::sleep(Duration::from_millis(200));
                c.remove(b);
                let s = seen.hold();
                if s.0.len() < 2 {
                    line(format!("{label} : ÉCHEC, aucune image"));
                    continue;
                }
                let span = (s.0[s.0.len() - 1] - s.0[0]) as f64 / 1e9;
                let real = (s.0.len() - 1) as f64 / span;
                good += (real > fps as f64 * 0.98) as u32;
                line(format!("{label} : {real:.0} images/s, {:.1} Mbit/s, {} images clés, {cpu:.0} % d'un cœur{}", s.1 as f64 * 8.0 / 1e6 / span, s.2,
                    cost.map_or(String::new(), |(d, v)| format!(", carte {d:.2} ms de dessin et {v:.2} ms de vidéo par image"))));
            }
        }
    }
    line(format!("{good} essais réussis sur {all}"));
    line(format!("Vitesse maximale en {}x{}", bench.size.0, bench.size.1));
    for codec in Codec::ALL {
        match platform::video::bench(codec, bench.size) {
            Ok(fps) => {
                bench.max_fps.push((codec, fps));
                let margins = [60, 120, 165].map(|f| format!("{:.1} fois {f}", bench.margin(codec, f).unwrap_or(0.0)));
                line(format!("  {} : {fps:.0} images/s, soit {}", codec.name(), margins.join(", ")));
            }
            Err(e) => line(format!("  {} : ÉCHEC, {e}", codec.name())),
        }
    }
    Ok(bench)
}

/// Temps de la carte par seconde, mesuré pendant `long`.
fn spent(long: Duration) -> Option<GpuTime> {
    let before = platform::gpu_time();
    let start = Instant::now();
    std::thread::sleep(long);
    let (a, b, s) = (before.unwrap_or_default(), platform::gpu_time()?, start.elapsed().as_secs_f64());
    Some(GpuTime { draw: (b.draw - a.draw) / s, video: (b.video - a.video) / s })
}
