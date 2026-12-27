//! Linux : portail du bureau, PipeWire et VA-API.

pub mod aac;
pub mod camera;
pub mod desktop;
pub mod disk;
pub mod play;
mod portal;
pub mod remote;
pub mod share;
pub mod sound;
pub mod video;

use super::api::{self, Choice, SourceKind, Thumbnail};
use crate::bits::Codec;
use super::core::SavedSource;
use super::video::{GpuTime, Shape};
use portal::Portal;
pub use portal::{shortcuts, Keys, Shortcuts};

type Res<T> = Result<T, String>;

/// Réglages du programme à faire avant tout le reste.
pub fn prepare() {}

/// Laisse l'utilisateur choisir dans la fenêtre du bureau.
pub fn choose(kind: SourceKind) -> Res<(SavedSource, Option<Thumbnail>)> {
    let p = Portal::open(kind, None)?;
    Ok((SavedSource { kind, token: p.token.clone(), name: None }, video::thumbnail(&p)))
}

/// Wayland ne donne pas la liste des fenêtres aux applications : [`choose`] ouvre celle du bureau.
pub fn choices(_: SourceKind) -> Option<Vec<Choice>> {
    None
}

pub fn take(_: u64) -> Res<(SavedSource, Option<Thumbnail>)> {
    Err("choisissez la fenêtre dans la liste du bureau".into())
}

/// Lance la capture. Le jeton de `saved` ne sert qu'une fois : il change à chaque appel.
pub fn open(saved: &mut SavedSource, shape: Shape, mut note: impl FnMut(String), failed: impl Fn(String) + Clone + Send + 'static) -> Res<video::Capture> {
    video::init()?;
    let gpu = video::Gpu::find()?;
    let mut attempt = |direct| {
        let p = Portal::open(saved.kind, saved.token.as_deref())?;
        saved.token = p.token.clone();
        video::Capture::start(p, &gpu, shape.clone(), direct, failed.clone())
    };
    match attempt(true) {
        Err(e) if !e.contains("choisi") => {
            note(format!("image non partagée par la carte graphique ({e}), essai par le processeur"));
            attempt(false)
        }
        r => r,
    }
}

/// Temps de processeur déjà utilisé par le programme, en secondes.
pub fn cpu_seconds() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<f64> = s.rsplit(')').next().unwrap_or("").split_whitespace().map(|x| x.parse().unwrap_or(0.0)).collect();
    (f.get(11).unwrap_or(&0.0) + f.get(12).unwrap_or(&0.0)) / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64
}

/// Lire ce temps est immédiat sous Linux.
pub const GPU_TIME_IS_CHEAP: bool = true;

/// Temps passé par la carte pour nous. `None` si le pilote ne le dit pas.
pub fn gpu_time() -> Option<GpuTime> {
    let mut seen = std::collections::BTreeMap::new();
    for f in std::fs::read_dir("/proc/self/fdinfo").ok()?.flatten() {
        let Ok(text) = std::fs::read_to_string(f.path()) else { continue };
        // Plusieurs descripteurs peuvent désigner le même client.
        let Some(client) = text.lines().find_map(|l| l.strip_prefix("drm-client-id:")) else { continue };
        if let Some(t) = engines(&text) {
            seen.insert(client.trim().to_string(), t);
        }
    }
    let sum = |a: GpuTime, b: &GpuTime| GpuTime { draw: a.draw + b.draw, video: a.video + b.video };
    (!seen.is_empty()).then(|| seen.values().fold(GpuTime::default(), sum))
}

/// Lignes « drm-engine-gfx: 1234 ns ». Les cartes récentes n'ont qu'un compteur pour encoder et décoder.
pub fn engines(text: &str) -> Option<GpuTime> {
    let mut t = None::<GpuTime>;
    for (name, value) in text.lines().filter_map(|l| l.strip_prefix("drm-engine-")?.split_once(':')) {
        let Some(s) = value.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()).map(|n| n as f64 / 1e9) else { continue };
        let t = t.get_or_insert_default();
        match name {
            "gfx" | "compute" => t.draw += s,
            n if n.starts_with("enc") || n.starts_with("dec") => t.video += s,
            _ => {}
        }
    }
    t
}

/// Ce qu'il faut savoir du PC pour comprendre un échec.
pub fn describe(mut line: impl FnMut(String)) {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "?".into());
    let os = read("/etc/os-release");
    let name = os.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).unwrap_or("?").trim_matches('"').to_string();
    line(format!("{name}, noyau {}", read("/proc/sys/kernel/osrelease")));
    line(format!("Bureau {} ({})", env("XDG_CURRENT_DESKTOP"), env("XDG_SESSION_TYPE")));
    if let Ok(p) = std::process::Command::new("pacman").args(["-Q", "mesa", "libva", "pipewire", "xdg-desktop-portal"]).output() {
        line(String::from_utf8_lossy(&p.stdout).trim().replace('\n', ", "));
    }
    if let Ok(g) = video::Gpu::find() {
        line(format!("{}, {}", g.name(), g.node));
    }
}

/// La carte qui filmera, et ce qu'elle sait encoder.
pub fn gpu() -> api::Gpu {
    let found = video::init().and_then(|_| video::Gpu::find());
    let g = match found {
        Ok(g) => g,
        Err(e) => return api::Gpu { problem: Some(format!("Sillage ne peut pas filmer sur ce PC : {e}.")), ..Default::default() },
    };
    let codecs: Vec<Codec> = Codec::ALL.into_iter().filter(|c| g.supports(*c)).collect();
    let problem = codecs.is_empty().then(|| "La carte n'annonce aucun encodeur vidéo : vérifiez que « mesa » et « libva » sont à jour.".into());
    api::Gpu { name: g.name(), codecs, problem }
}

/// Plus grand écran branché, d'après le noyau.
pub fn screen_height() -> Option<u32> {
    let modes = std::fs::read_dir("/sys/class/drm").ok()?.flatten().filter_map(|e| std::fs::read_to_string(e.path().join("modes")).ok());
    // La première ligne est la définition préférée de l'écran, par exemple « 1920x1080 ».
    modes.filter_map(|m| m.lines().next()?.split_once('x')?.1.trim_end_matches('i').parse().ok()).max()
}
