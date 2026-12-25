//! Sillage : enregistre un jeu avec la puce vidéo AMD et mesure ce que ça coûte en FPS.
//! Windows : app.rs, capture.rs, amf.rs. Linux : linux.rs.
#![cfg_attr(not(windows), allow(dead_code))]

mod bench;
mod bits;
mod common;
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

#[cfg(test)]
mod tests;

/// Affiche une ligne et la garde dans rapport.txt.
#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::log_line(&format!($($a)*)) };
}

pub fn log_line(s: &str) {
    use std::io::Write;
    println!("{s}");
    if cfg!(test) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(home().join("rapport.txt")) {
        let _ = writeln!(f, "{s}");
    }
}

/// Dossier du programme.
pub fn home() -> std::path::PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Into::into)).unwrap_or_default()
}

fn main() {
    #[cfg(windows)]
    app::main();
    #[cfg(target_os = "linux")]
    linux::main();
}
