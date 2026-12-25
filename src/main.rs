//! Sillage : enregistre un jeu avec la puce vidéo AMD et mesure ce que ça coûte en FPS.
//! Windows : app.rs, capture.rs, amf.rs. Linux : linux.rs.
#![cfg_attr(not(windows), allow(dead_code))]

mod bench;
mod bits;
mod common;
mod engine;
mod mp4;

#[cfg(windows)]
mod amf;
#[cfg(windows)]
#[allow(warnings)]
mod amf_sys;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod capture;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod ui;

#[cfg(test)]
mod tests;

/// Affiche une ligne et la garde dans rapport.txt.
#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::log_line(&format!($($a)*)) };
}

/// Affiche une ligne, dans le terminal et dans la fenêtre s'il y en a une.
#[macro_export]
macro_rules! say {
    ($($a:tt)*) => {{
        let line = format!($($a)*);
        println!("{line}");
        #[cfg(target_os = "linux")]
        $crate::ui::push(&line);
    }};
}

pub fn log_line(s: &str) {
    use std::io::Write;
    crate::say!("{s}");
    if cfg!(test) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(home().join("rapport.txt")) {
        let _ = writeln!(f, "{s}");
    }
}

/// Dossier du programme ; une AppImage ne peut pas écrire à côté d'elle-même.
pub fn home() -> std::path::PathBuf {
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPIMAGE").is_some() {
        let base = std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from);
        let base = base.or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")));
        if let Some(d) = base.map(|b| b.join("sillage")) {
            let _ = std::fs::create_dir_all(&d);
            return d;
        }
    }
    std::env::current_exe().ok().and_then(|p| p.parent().map(Into::into)).unwrap_or_default()
}

fn main() {
    #[cfg(windows)]
    app::main();
    #[cfg(target_os = "linux")]
    linux::main();
}
