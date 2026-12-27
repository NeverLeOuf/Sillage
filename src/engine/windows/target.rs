//! Ce qu'on capture : une fenêtre ou un écran, et comment les retrouver la fois suivante.

use crate::engine::api::{Choice, SourceKind};
use std::ffi::c_void;
use windows::core::{BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Distingue un écran d'une fenêtre dans les numéros donnés à l'interface.
const SCREEN: u64 = 1 << 63;

/// Les poignées de Windows sont de simples numéros : on les garde ainsi pour changer de fil.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Window(isize),
    Screen(isize),
}

impl Target {
    pub fn primary() -> Target {
        Target::Screen(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }.0 as isize)
    }

    pub fn from_id(id: u64) -> Option<Target> {
        let t = if id & SCREEN != 0 { Target::Screen((id & !SCREEN) as isize) } else { Target::Window(id as isize) };
        t.alive().then_some(t)
    }

    pub fn kind(self) -> SourceKind {
        match self {
            Target::Window(_) => SourceKind::Window,
            Target::Screen(_) => SourceKind::Screen,
        }
    }

    pub fn alive(self) -> bool {
        match self {
            Target::Window(h) => unsafe { IsWindow(Some(HWND(h as _))).as_bool() },
            Target::Screen(m) => screen_info(m).is_some(),
        }
    }

    pub fn monitor(self) -> HMONITOR {
        match self {
            Target::Window(h) => unsafe { MonitorFromWindow(HWND(h as _), MONITOR_DEFAULTTOPRIMARY) },
            Target::Screen(m) => HMONITOR(m as _),
        }
    }

    pub fn height(self) -> Option<u32> {
        let (_, r) = screen_info(self.monitor().0 as isize)?;
        u32::try_from(r.bottom - r.top).ok()
    }

    /// Fréquence de l'écran où se trouve la source.
    pub fn refresh(self) -> Option<f64> {
        let (name, _) = screen_info(self.monitor().0 as isize)?;
        let mut d = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        let ok = unsafe { EnumDisplaySettingsW(&HSTRING::from(name), ENUM_CURRENT_SETTINGS, &mut d) }.as_bool();
        // 0 et 1 veulent dire « fréquence par défaut ».
        (ok && d.dmDisplayFrequency > 1).then_some(d.dmDisplayFrequency as f64)
    }

    pub fn token(self) -> String {
        match self {
            Target::Window(h) => format!("{h}|{}", app(h)),
            Target::Screen(m) => screen_info(m).map(|i| i.0).unwrap_or_default(),
        }
    }

    /// Nom à afficher.
    pub fn name(self) -> Option<String> {
        let c = list(self.kind()).into_iter().find(|c| Target::from_id(c.id) == Some(self))?;
        Some(if c.app.is_empty() { c.title } else { format!("{} ({})", c.title, c.app) })
    }

    /// La fenêtre d'un jeu relancé a un nouveau numéro : on la retrouve par le nom du programme.
    pub fn find(kind: SourceKind, token: Option<&str>) -> Result<Target, String> {
        let token = token.unwrap_or("");
        if kind == SourceKind::Screen {
            let same = screens().into_iter().find(|&m| screen_info(m).is_some_and(|i| i.0 == token));
            return Ok(same.map_or_else(Target::primary, Target::Screen));
        }
        let (old, name) = token.split_once('|').ok_or("choisissez d'abord le jeu ou l'écran à enregistrer")?;
        let old = old.parse().unwrap_or(0);
        if Target::Window(old).alive() && app(old) == name {
            return Ok(Target::Window(old));
        }
        let area = |&h: &isize| {
            let mut r = RECT::default();
            let _ = unsafe { GetWindowRect(HWND(h as _), &mut r) };
            (r.right - r.left) as i64 * (r.bottom - r.top) as i64
        };
        let found = windows().into_iter().filter(|&h| app(h) == name).max_by_key(area);
        found.map(Target::Window).ok_or_else(|| format!("{name} n'est pas ouvert"))
    }
}

pub fn list(kind: SourceKind) -> Vec<Choice> {
    if kind == SourceKind::Screen {
        let named = |(i, m): (usize, isize)| {
            let (_, r) = screen_info(m)?;
            let hz = Target::Screen(m).refresh().map_or(String::new(), |f| format!(", {f:.0} Hz"));
            let title = format!("Écran {} ({}x{}{hz})", i + 1, r.right - r.left, r.bottom - r.top);
            Some(Choice { id: m as u64 | SCREEN, title, app: String::new() })
        };
        return screens().into_iter().enumerate().filter_map(named).collect();
    }
    windows().into_iter().map(|h| Choice { id: h as u64, title: title(h), app: app(h) }).collect()
}

unsafe extern "system" fn add_window(h: HWND, list: LPARAM) -> BOOL {
    (*(list.0 as *mut Vec<isize>)).push(h.0 as isize);
    true.into()
}

unsafe extern "system" fn add_screen(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
    (*(list.0 as *mut Vec<isize>)).push(m.0 as isize);
    true.into()
}

/// Fenêtres qu'un utilisateur reconnaîtrait : visibles, avec un titre, comme dans la barre des tâches.
fn windows() -> Vec<isize> {
    let mut all: Vec<isize> = vec![];
    unsafe {
        let _ = EnumWindows(Some(add_window), LPARAM(&mut all as *mut _ as isize));
        all.retain(|&n| {
            let h = HWND(n as _);
            let (mut pid, mut cloaked) = (0u32, 0u32);
            GetWindowThreadProcessId(h, Some(&mut pid));
            // Les applications du Windows Store en pause restent « visibles » mais masquées.
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut c_void, 4);
            let tool = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            let owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.0.is_null());
            IsWindowVisible(h).as_bool() && cloaked == 0 && !tool && !owned && pid != std::process::id() && !title(n).is_empty()
        });
    }
    all
}

fn screens() -> Vec<isize> {
    let mut all: Vec<isize> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add_screen), LPARAM(&mut all as *mut _ as isize));
    }
    all
}

fn text(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())])
}

fn screen_info(m: isize) -> Option<(String, RECT)> {
    let mut i = MONITORINFOEXW::default();
    i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe { GetMonitorInfoW(HMONITOR(m as _), &mut i as *mut _ as *mut MONITORINFO) };
    ok.as_bool().then(|| (text(&i.szDevice), i.monitorInfo.rcMonitor))
}

fn title(h: isize) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetWindowTextW(HWND(h as _), &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

/// Nom du programme qui possède la fenêtre, en minuscules.
fn app(h: isize) -> String {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(HWND(h as _), Some(&mut pid));
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        if !ok {
            return String::new();
        }
        String::from_utf16_lossy(&b[..n as usize]).rsplit('\\').next().unwrap_or("").to_lowercase()
    }
}
