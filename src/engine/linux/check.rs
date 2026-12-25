//! « Tester mon PC » : essaie chaque encodeur sur la vraie carte et dit ce qui marche.

use super::portal::Portal;
use super::video::{Capture, EncoderSpec, Gpu, Rate};
use crate::bits::Codec;
use crate::engine::api::SourceKind;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn cpu_seconds() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<f64> = s.rsplit(')').next().unwrap_or("").split_whitespace().map(|x| x.parse().unwrap_or(0.0)).collect();
    (f.get(11).unwrap_or(&0.0) + f.get(12).unwrap_or(&0.0)) / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64
}

fn versions(line: &mut impl FnMut(String)) {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "?".into());
    let os = read("/etc/os-release");
    let name = os.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("?").trim_matches('"').to_string();
    line(format!("Sillage {}, {name}, noyau {}", env!("CARGO_PKG_VERSION"), read("/proc/sys/kernel/osrelease")));
    line(format!("Bureau {} ({})", env("XDG_CURRENT_DESKTOP"), env("XDG_SESSION_TYPE")));
    if let Ok(p) = Command::new("pacman").args(["-Q", "mesa", "libva", "pipewire", "xdg-desktop-portal"]).output() {
        line(String::from_utf8_lossy(&p.stdout).trim().replace('\n', ", "));
    }
}

/// `line` reçoit chaque ligne du compte rendu ; rend le nouveau jeton de partage.
pub fn run(kind: SourceKind, token: Option<String>, mut line: impl FnMut(String)) -> Result<Option<String>, String> {
    versions(&mut line);
    super::video::init()?;
    let gpu = Gpu::find()?;
    line(format!("Carte AMD, {}", gpu.node));
    let mut token = token;
    let (mut good, mut all) = (0, 0);
    for fps in [60, 120] {
        let mut capture = None;
        for direct in [true, false] {
            let p = Portal::open(kind, token.as_deref())?;
            token = p.token.clone();
            match Capture::start(p, &gpu, fps, direct, |_| {}) {
                Ok(c) => {
                    capture = Some(c);
                    break;
                }
                Err(e) => line(format!("{fps} images/s, {} : ÉCHEC, {e}", if direct { "image directe" } else { "image copiée" })),
            }
        }
        let Some(c) = capture else { continue };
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
                let b = c.add(EncoderSpec { codec, rate, fps }, move |p| {
                    let mut s = s.lock().unwrap();
                    s.0.push(p.pts);
                    s.1 += p.sample.data.len();
                    s.2 += p.sample.key as usize;
                });
                let b = match b {
                    Ok(b) => b,
                    Err(e) => {
                        line(format!("{label} : ÉCHEC, {e}"));
                        continue;
                    }
                };
                std::thread::sleep(Duration::from_millis(500));
                let cpu = cpu_seconds();
                std::thread::sleep(Duration::from_secs(2));
                let cpu = (cpu_seconds() - cpu) / 2.0 * 100.0;
                c.force_key(&b);
                std::thread::sleep(Duration::from_millis(200));
                c.remove(b);
                let s = seen.lock().unwrap();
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
    Ok(token)
}
