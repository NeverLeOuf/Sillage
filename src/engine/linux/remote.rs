//! Une seule app à la fois. Un deuxième lancement transmet son ordre au premier :
//! `sillage clip` peut ainsi être associé à n'importe quelle touche dans les réglages du bureau.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

fn path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from).join("sillage.sock")
}

/// Transmet un mot à l'app déjà ouverte. Faux si aucune ne répond.
pub fn send(word: &str) -> bool {
    UnixStream::connect(path()).and_then(|mut s| writeln!(s, "{word}")).is_ok()
}

/// Écoute les ordres. Ne fait rien si une autre app occupe déjà la place.
pub fn listen(on: impl Fn(&str) + Send + 'static) {
    if UnixStream::connect(path()).is_ok() {
        return;
    }
    // Reste d'une app qui s'est mal terminée.
    let _ = std::fs::remove_file(path());
    let Ok(l) = UnixListener::bind(path()) else { return };
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let mut word = String::new();
            if BufReader::new(s).read_line(&mut word).is_ok() {
                on(word.trim());
            }
        }
    });
}
