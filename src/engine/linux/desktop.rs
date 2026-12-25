//! Petits services du bureau : dossier des vidéos, heure locale, place disque, sons d'avertissement.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn videos() -> PathBuf {
    let out = Command::new("xdg-user-dir").arg("VIDEOS").output().ok();
    let dir = out.map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim())).filter(|d| d.is_dir());
    dir.unwrap_or_else(crate::home).join("Sillage")
}

/// « 2026-12-25 21-46-03 », à l'heure locale.
pub fn stamp() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut l: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut l);
        format!(
            "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
            l.tm_year + 1900, l.tm_mon + 1, l.tm_mday, l.tm_hour, l.tm_min, l.tm_sec
        )
    }
}

pub fn free_disk(dir: &Path) -> Option<u64> {
    // Le dossier n'existe pas encore au premier lancement : on interroge son parent.
    let dir = dir.ancestors().find(|d| d.is_dir())?;
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

/// Joue des bips. Leur nom permet au moteur de les écarter de la vidéo.
pub fn beep(freq: u32, times: u32) {
    let rate = 48_000u32;
    let mut pcm: Vec<u8> = vec![];
    for i in 0..rate / 6 * times {
        let t = i % (rate / 6);
        let on = t < rate / 10;
        // Montée et descente douces, pour éviter les clics.
        let gain = (t.min((rate / 10).saturating_sub(t)) as f32 / 480.0).min(1.0) * 0.2;
        let v = if on { (i as f32 * freq as f32 * std::f32::consts::TAU / rate as f32).sin() * gain } else { 0.0 };
        pcm.extend(((v * 32767.0) as i16).to_le_bytes());
    }
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + pcm.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 2).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((pcm.len() as u32).to_le_bytes());
    wav.extend(pcm);
    std::thread::spawn(move || {
        let p = crate::home().join(format!("bip-{freq}-{times}.wav"));
        if std::fs::write(&p, wav).is_err() {
            return;
        }
        let child = Command::new("pw-play").args(["-P", "{ node.name = sillage-bip }"]).arg(&p).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Ok(mut c) = child {
            // Sans sortie audio, pw-play attendrait pour toujours.
            for _ in 0..30 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if !matches!(c.try_wait(), Ok(None)) {
                    return;
                }
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    });
}
