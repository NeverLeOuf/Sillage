//! Petits services de Windows : dossier des vidéos, heure locale, place disque, sons d'avertissement.

use std::path::{Path, PathBuf};
use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Diagnostics::Debug::Beep;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

pub fn videos() -> PathBuf {
    let dir = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok().and_then(|p| {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as _));
            s.map(PathBuf::from)
        })
    };
    dir.unwrap_or_else(crate::home).join("Sillage")
}

/// « 2026-12-25 21-46-03 », à l'heure locale.
pub fn stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

pub fn free_disk(dir: &Path) -> Option<u64> {
    // Le dossier n'existe pas encore au premier lancement : on interroge son parent.
    let dir = dir.ancestors().find(|d| d.is_dir())?;
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir.as_os_str()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

pub fn beep(freq: u32, times: u32) {
    std::thread::spawn(move || {
        for _ in 0..times {
            unsafe {
                let _ = Beep(freq, 100);
            }
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    });
}
