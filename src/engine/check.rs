//! « Tester mon PC » : essaie chaque encodeur sur la vraie carte et dit ce qui marche.

use crate::hold::Hold;
use super::core::SavedSource;
use super::platform;
use super::video::{EncoderSpec, Rate, Shape};
use crate::bits::Codec;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `line` reçoit chaque ligne du compte rendu.
pub fn run(source: &mut SavedSource, mut line: impl FnMut(String)) -> Result<(), String> {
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
                std::thread::sleep(Duration::from_secs(2));
                let cpu = (platform::cpu_seconds() - cpu) / 2.0 * 100.0;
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
                line(format!("{label} : {real:.0} images/s, {:.1} Mbit/s, {} images clés, {cpu:.0} % d'un cœur", s.1 as f64 * 8.0 / 1e6 / span, s.2));
            }
        }
    }
    line(format!("{good} essais réussis sur {all}"));
    Ok(())
}
