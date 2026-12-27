//! Écritures qui passent après celles du jeu.

use std::fs::File;
use std::os::fd::AsRawFd;

/// Fait passer ce fil après le jeu, pour le disque et, si `deep`, pour le processeur.
pub fn after_the_game(deep: bool) {
    unsafe {
        // Classe « best effort », dernier rang. Zéro : ce fil.
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 2 << 13 | 7);
        if deep {
            libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        }
    }
}

/// Envoie ce morceau au disque maintenant, et oublie le précédent : garder la vidéo en mémoire en chasserait
/// les données du jeu.
pub fn settle(f: &File, from: u64, len: u64) {
    let (fd, from, len) = (f.as_raw_fd(), from as i64, len as i64);
    unsafe {
        libc::sync_file_range(fd, from, len, libc::SYNC_FILE_RANGE_WRITE);
        let old = from - len;
        if old >= 0 {
            let wait = libc::SYNC_FILE_RANGE_WAIT_BEFORE | libc::SYNC_FILE_RANGE_WRITE | libc::SYNC_FILE_RANGE_WAIT_AFTER;
            libc::sync_file_range(fd, old, len, wait);
            libc::posix_fadvise(fd, old, len, libc::POSIX_FADV_DONTNEED);
        }
    }
}

/// Mémoire du PC, en octets.
pub fn memory() -> u64 {
    let get = |n| unsafe { libc::sysconf(n) }.max(0) as u64;
    get(libc::_SC_PHYS_PAGES) * get(libc::_SC_PAGESIZE)
}
