//! Une seule app à la fois. Un deuxième lancement transmet son ordre au premier, par un canal
//! nommé que Windows réserve aux programmes de ce PC.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use windows::core::w;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
use windows::Win32::System::Pipes::*;

/// Transmet un mot à l'app déjà ouverte. Faux si aucune ne répond.
pub fn send(word: &str) -> bool {
    let once = || std::fs::OpenOptions::new().write(true).open(r"\\.\pipe\sillage").and_then(|mut p| writeln!(p, "{word}")).is_ok();
    // Entre deux ordres, l'app met un court instant à rouvrir le canal.
    (0..4).any(|_| once() || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        false
    })
}

/// Écoute les ordres. Ne fait rien si une autre app occupe déjà la place.
pub fn listen(on: impl Fn(&str) + Send + 'static) {
    std::thread::spawn(move || loop {
        let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        let pipe: HANDLE = unsafe {
            CreateNamedPipeW(w!(r"\\.\pipe\sillage"), PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE, mode, 1, 256, 256, 0, None)
        };
        if pipe.is_invalid() {
            return;
        }
        // Une erreur ici veut dire que l'autre programme s'est connecté avant l'appel : il y a quand même à lire.
        let _ = unsafe { ConnectNamedPipe(pipe, None) };
        let file = unsafe { std::fs::File::from_raw_handle(pipe.0 as _) };
        let mut word = String::new();
        if BufReader::new(file).read_line(&mut word).is_ok() && !word.trim().is_empty() {
            on(word.trim());
        }
    });
}
