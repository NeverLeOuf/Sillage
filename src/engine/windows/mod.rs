//! Windows : Windows Graphics Capture, AMF et WASAPI. Rien n'est injecté dans le jeu.

pub mod aac;
pub mod amf;
#[allow(warnings)]
mod amf_sys;
pub mod desktop;
pub mod remote;
pub mod sound;
mod target;
pub mod video;

use super::api::{Choice, SourceKind, Thumbnail};
use super::core::SavedSource;
use super::video::Shape;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Once;
use target::Target;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Console::SetConsoleOutputCP;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, CREATE_NO_WINDOW};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_ALT, MOD_NOREPEAT, VK_F10};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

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

/// Alt+F10, valable partout. `ready` reçoit la touche, ou rien si un autre logiciel l'a déjà prise.
pub fn clip_shortcut(ready: impl FnOnce(Option<String>) + Send + 'static, pressed: impl Fn() + Send + Sync + 'static) {
    std::thread::spawn(move || unsafe {
        if RegisterHotKey(None, 1, MOD_ALT | MOD_NOREPEAT, VK_F10.0 as u32).is_err() {
            return ready(None);
        }
        ready(Some("Alt+F10".into()));
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if m.message == WM_HOTKEY {
                pressed();
            }
        }
    });
}
