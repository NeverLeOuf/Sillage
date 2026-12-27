//! Sillage : enregistre, garde des clips et streame un jeu avec la puce vidéo AMD.
//! Tout le travail est dans engine/ ; cli.rs sert aux essais et aux raccourcis.

// Sous Windows, pas de console derrière la fenêtre.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod bits;
mod cli;
mod cut;
mod engine;
mod hold;
mod mp4;
mod ui;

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

/// Dossier des réglages : une AppImage ne peut pas écrire à côté d'elle-même, et sous Windows ce
/// dossier n'est lisible que par l'utilisateur.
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
    #[cfg(windows)]
    if let Some(d) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Sillage")) {
        if std::fs::create_dir_all(&d).is_ok() {
            return d;
        }
    }
    std::env::current_exe().ok().and_then(|p| p.parent().map(Into::into)).unwrap_or_default()
}

fn main() {
    cli::main();
}
