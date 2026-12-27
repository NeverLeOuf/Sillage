//! Ce que la fenêtre demande au bureau : ouvrir un dossier, un lien, se lancer avec la session.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Dossier par défaut. Demandé une seule fois au bureau.
pub fn videos() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(crate::engine::platform::desktop::videos)
}

/// La fenêtre fermée laisse beaucoup de mémoire libre, que la bibliothèque C garderait pour elle.
pub fn give_back_memory() {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Vrai si le système demande de réduire les animations. Peut attendre le bureau : à appeler sur un autre fil.
#[cfg(target_os = "linux")]
pub fn calm() -> bool {
    use ashpd::desktop::settings::{ReducedMotion, Settings};
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return false };
    rt.block_on(async {
        let Ok(s) = Settings::new().await else { return false };
        // KDE règle la vitesse de ses animations : zéro veut dire aucune.
        let kde = s.read::<String>("org.kde.kdeglobals.KDE", "AnimationDurationFactor").await;
        if kde.is_ok_and(|f| f.parse::<f32>().is_ok_and(|f| f < 0.01)) {
            return true;
        }
        if s.reduced_motion().await.is_ok_and(|r| r == ReducedMotion::ReducedMotion) {
            return true;
        }
        s.read::<bool>("org.gnome.desktop.interface", "enable-animations").await.is_ok_and(|on| !on)
    })
}

#[cfg(windows)]
pub fn calm() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
    let mut on = windows::core::BOOL(1);
    let asked = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&raw mut on as *mut _), Default::default()) };
    asked.is_ok() && !on.as_bool()
}

/// Fenêtre de Sillage, telle que Windows la nomme.
pub type Handle = isize;

pub fn handle(cc: &eframe::CreationContext) -> Option<Handle> {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(RawWindowHandle::Win32(h)) = cc.window_handle().map(|h| h.as_raw()) {
            return Some(h.hwnd.get());
        }
    }
    let _ = cc;
    None
}

/// La fenêtre au premier plan cache entièrement la nôtre. Un jeu en plein écran, presque toujours.
#[cfg(windows)]
pub fn covered(ours: &Handle) -> bool {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, IsIconic};
    let ours = HWND(*ours as *mut _);
    let (mut a, mut b) = (RECT::default(), RECT::default());
    unsafe {
        if IsIconic(ours).as_bool() {
            return true;
        }
        let front = GetForegroundWindow();
        if front.is_invalid() || front == ours || GetWindowRect(ours, &mut a).is_err() || GetWindowRect(front, &mut b).is_err() {
            return false;
        }
    }
    b.left <= a.left && b.top <= a.top && b.right >= a.right && b.bottom >= a.bottom
}

/// Sous Linux, le bureau cesse lui-même de demander des images à une fenêtre cachée.
#[cfg(not(windows))]
pub fn covered(_: &Handle) -> bool {
    false
}

/// Ouvre un fichier, un dossier ou un lien avec le programme habituel.
pub fn open(what: impl AsRef<std::ffi::OsStr>) {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    launch(Command::new(program).arg(what));
}

/// Montre un fichier dans son dossier.
pub fn reveal(file: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // L'explorateur veut les guillemets autour du seul chemin.
        launch(Command::new("explorer").raw_arg(format!("/select,\"{}\"", file.display())));
    }
    #[cfg(not(windows))]
    if let Some(d) = file.parent() {
        open(d);
    }
}

fn launch(c: &mut Command) {
    match c.spawn() {
        // Attendre la fin évite de laisser un processus mort derrière soi.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => crate::log!("impossible d'ouvrir : {e}"),
    }
}

/// Programme à relancer : une AppImage n'est pas le fichier qui s'exécute vraiment.
fn program() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())
}

#[cfg(target_os = "linux")]
fn autostart_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let base = base.or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart/sillage.desktop"))
}

#[cfg(target_os = "linux")]
pub fn autostart() -> bool {
    autostart_file().is_some_and(|f| f.exists())
}

#[cfg(target_os = "linux")]
pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let missing = || std::io::Error::other("dossier de configuration introuvable");
    let file = autostart_file().ok_or_else(missing)?;
    if !on {
        return std::fs::remove_file(file);
    }
    let program = program().ok_or_else(missing)?;
    std::fs::create_dir_all(file.parent().ok_or_else(missing)?)?;
    std::fs::write(&file, desktop_entry(&program.to_string_lossy()))
}

/// Entre guillemets, la norme demande d'échapper ces caractères, et de doubler les pourcents.
#[cfg(target_os = "linux")]
fn desktop_entry(program: &str) -> String {
    let mut quoted = String::new();
    for c in program.chars() {
        match c {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => quoted.extend([r"\\", &c.to_string()]),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    format!("[Desktop Entry]\nType=Application\nName=Sillage\nExec=\"{quoted}\" fond\nTerminal=false\n")
}

#[cfg(windows)]
const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
fn reg(args: &[&str]) -> std::io::Result<bool> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    Ok(Command::new("reg").args(args).creation_flags(NO_WINDOW).output()?.status.success())
}

#[cfg(windows)]
pub fn autostart() -> bool {
    reg(&["query", RUN, "/v", "Sillage"]).unwrap_or(false)
}

#[cfg(windows)]
pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let program = program().ok_or_else(|| std::io::Error::other("programme introuvable"))?;
    let value = format!("\"{}\" fond", program.display());
    let done = if on {
        reg(&["add", RUN, "/v", "Sillage", "/t", "REG_SZ", "/d", &value, "/f"])?
    } else {
        reg(&["delete", RUN, "/v", "Sillage", "/f"])?
    };
    if done { Ok(()) } else { Err(std::io::Error::other("Windows a refusé la modification")) }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn autostart_entry_quotes_the_path() {
    assert!(desktop_entry("/home/a b/Sil$lage.AppImage").contains("Exec=\"/home/a b/Sil\\\\$lage.AppImage\" fond\n"));
    assert!(desktop_entry("/x/100%").contains("\"/x/100%%\""));
}
