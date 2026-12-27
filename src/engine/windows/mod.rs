//! Windows : Windows Graphics Capture, AMF et WASAPI. Rien n'est injecté dans le jeu.

pub mod aac;
pub mod amf;
pub mod camera;
#[allow(warnings)]
mod amf_sys;
pub mod desktop;
pub mod disk;
pub mod play;
pub mod compose;
mod keys;
pub mod remote;
pub mod share;
pub mod sound;
mod target;
pub mod video;

use super::api::{self, Choice, SourceKind, Thumbnail};
use super::core::SavedSource;
use super::video::{GpuTime, Shape};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Once;
#[cfg(test)]
pub use keys::parse as parse_key;
pub use keys::{shortcuts, Keys, Shortcuts};
use target::Target;
use windows::core::w;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetRawCounterArrayW, PdhOpenQueryW, PDH_RAW_COUNTER_ITEM_W,
};
use windows::Win32::System::Console::SetConsoleOutputCP;
use windows::Win32::System::Threading::{AvSetMmThreadCharacteristicsW, GetCurrentProcess, GetProcessTimes, CREATE_NO_WINDOW};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

type Res<T> = Result<T, String>;

trait Ctx<T> {
    fn ctx(self, what: &str) -> Res<T>;
}

impl<T> Ctx<T> for windows::core::Result<T> {
    fn ctx(self, what: &str) -> Res<T> {
        self.map_err(|e| format!("{what} : {} (0x{:08X})", e.message(), e.code().0))
    }
}

/// Garde COM ouvert, en mode multifil, jusqu'à la fin du programme. Sans cela, Windows le ferme avec
/// le dernier fil qui s'en sert, et les objets gardés en mémoire pointent dans le vide.
fn com() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let _ = CoIncrementMTAUsage();
    });
}

/// Fait passer ce fil avant ceux du jeu, comme le font les programmes de son : il travaille une fraction de
/// milliseconde par image, mais ne doit pas attendre son tour quand le jeu occupe tout le processeur.
fn urgent() {
    let mut task = 0;
    unsafe {
        if let Err(e) = AvSetMmThreadCharacteristicsW(w!("Capture"), &mut task) {
            crate::log!("priorité normale ({})", e.message());
        }
    }
}

/// Réglages du programme à faire avant tout le reste.
pub fn prepare() {
    com();
    unsafe {
        let _ = SetConsoleOutputCP(65001);
        // Sans cela, Windows donnerait des tailles de fenêtre fausses sur un écran agrandi.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn choices(kind: SourceKind) -> Option<Vec<Choice>> {
    let list = target::list(kind);
    (kind == SourceKind::Window || list.len() > 1).then_some(list)
}

/// L'écran principal. Les fenêtres passent par [`choices`] et [`take`].
pub fn choose(_: SourceKind) -> Res<(SavedSource, Option<Thumbnail>)> {
    keep(Target::primary())
}

pub fn take(id: u64) -> Res<(SavedSource, Option<Thumbnail>)> {
    keep(Target::from_id(id).ok_or("cette fenêtre n'existe plus")?)
}

fn keep(t: Target) -> Res<(SavedSource, Option<Thumbnail>)> {
    // Une image manquante n'empêche pas d'enregistrer.
    let image = video::thumbnail(t).inspect_err(|e| crate::log!("pas d'aperçu : {e}")).ok();
    Ok((SavedSource { kind: t.kind(), token: Some(t.token()), name: t.name() }, image))
}

pub fn open(saved: &mut SavedSource, shape: Shape, _: impl FnMut(String), failed: impl Fn(String) + Clone + Send + 'static) -> Res<video::Capture> {
    let t = Target::find(saved.kind, saved.token.as_deref())?;
    (saved.token, saved.name) = (Some(t.token()), t.name());
    video::Capture::start(t, shape, failed)
}

/// Temps de processeur déjà utilisé par le programme, en secondes.
pub fn cpu_seconds() -> f64 {
    let mut t = [FILETIME::default(); 4];
    let [a, b, k, u] = &mut t;
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), a, b, k, u);
    }
    let f = |x: &FILETIME| ((x.dwHighDateTime as u64) << 32 | x.dwLowDateTime as u64) as f64 / 1e7;
    f(&t[2]) + f(&t[3])
}

/// Ce qu'il faut savoir du PC pour comprendre un échec.
pub fn describe(mut line: impl FnMut(String)) {
    let run = |c: &str, a: &[&str]| {
        let o = Command::new(c).args(a).creation_flags(CREATE_NO_WINDOW.0).output().ok();
        o.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
    };
    line(run("cmd", &["/c", "ver"]));
    // Certaines versions d'Adrenalin ont des défauts connus avec la vidéo.
    let key = r"HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let v = parse_reg(&run("reg", &["query", key, "/s", "/v", "RadeonSoftwareVersion"]));
    line(format!("Pilote AMD : {}", v.unwrap_or_else(|| "version inconnue".into())));
}

pub fn parse_reg(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.split_once("REG_SZ")).map(|(_, v)| v.trim().to_string())
}

/// Windows fait la liste de tous les programmes à chaque lecture : à réserver à « Tester mon PC ».
pub const GPU_TIME_IS_CHEAP: bool = false;

/// Temps passé par la carte pour nous, d'après le même compteur que le gestionnaire des tâches.
pub fn gpu_time() -> Option<GpuTime> {
    let mine = format!("pid_{}_", std::process::id());
    let mut t = None::<GpuTime>;
    unsafe {
        let mut query = Default::default();
        if PdhOpenQueryW(None, 0, &mut query) != 0 {
            return None;
        }
        let mut counter = Default::default();
        let mut buffer: Vec<u64> = vec![];
        let (mut size, mut count) = (0u32, 0u32);
        if PdhAddEnglishCounterW(query, w!(r"\GPU Engine(*)\Running Time"), 0, &mut counter) == 0 && PdhCollectQueryData(query) == 0 {
            // Le premier appel donne la taille, le second remplit.
            PdhGetRawCounterArrayW(counter, &mut size, &mut count, None);
            buffer.resize(size as usize / 8 + 1, 0);
            let items = buffer.as_mut_ptr() as *mut PDH_RAW_COUNTER_ITEM_W;
            if size > 0 && PdhGetRawCounterArrayW(counter, &mut size, &mut count, Some(items)) == 0 {
                for i in std::slice::from_raw_parts(items, count as usize) {
                    let name = i.szName.to_string().unwrap_or_default();
                    if let Some((_, kind)) = name.strip_prefix(&mine).and_then(|n| n.split_once("engtype_")) {
                        let t = t.get_or_insert_default();
                        let s = i.RawValue.FirstValue as f64 / 1e7;
                        if kind.starts_with("Video") { t.video += s } else { t.draw += s }
                    }
                }
            }
        }
        PdhCloseQuery(query);
    }
    t
}

/// La carte qui filmera, et ce qu'elle sait encoder.
pub fn gpu() -> api::Gpu {
    com();
    let (name, codecs) = match video::card() {
        Ok(c) => c,
        Err(e) => return api::Gpu { problem: Some(format!("Sillage ne peut pas filmer sur ce PC : {e}.")), ..Default::default() },
    };
    let problem = codecs.is_empty().then(|| format!("Sillage ne gère que les cartes AMD pour l'instant, avec leur pilote à jour. Carte trouvée : {name}."));
    api::Gpu { name, codecs, problem }
}

pub fn screen_height() -> Option<u32> {
    Target::primary().height()
}
