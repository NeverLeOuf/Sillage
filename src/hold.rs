//! Verrous qui survivent à une panne. Si un fil s'arrête brutalement en tenant un verrou, Rust refuse ensuite
//! l'accès à tous les autres : une erreur dans l'aperçu arrêterait l'enregistrement. Les données protégées
//! ici restent utilisables, donc on continue.

use std::sync::{Mutex, MutexGuard, PoisonError};

pub trait Hold<T: ?Sized> {
    fn hold(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> Hold<T> for Mutex<T> {
    fn hold(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
