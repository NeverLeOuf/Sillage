//! Écritures qui passent après celles du jeu.

use std::fs::File;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_BELOW_NORMAL};

/// Fait passer ce fil après le jeu. `deep` : pour le disque aussi, au risque d'attendre longtemps.
pub fn after_the_game(deep: bool) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), if deep { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_PRIORITY_BELOW_NORMAL });
    }
}

/// Windows écrit déjà au fur et à mesure.
pub fn settle(_: &File, _: u64, _: u64) {}

/// Mémoire du PC, en octets.
pub fn memory() -> u64 {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m) }.map_or(0, |_| m.ullTotalPhys)
}
