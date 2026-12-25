//! Moteur de Sillage : capture, son, enregistrement, clips et stream. Voir [`api`] pour l'interface.

pub mod api;

use api::{Command, State};
use std::sync::{mpsc, Arc, Mutex};

/// Poignée légère : on peut la cloner et l'appeler depuis le fil de la fenêtre, elle ne bloque jamais.
#[derive(Clone)]
pub struct Engine {
    tx: mpsc::Sender<Command>,
    state: Arc<Mutex<State>>,
}

impl Engine {
    /// Moteur simulé : il ne capture rien, mais répond comme le vrai. Pour dessiner l'interface.
    pub fn fake(on_change: impl Fn() + Send + 'static) -> Engine {
        fake::start(on_change)
    }

    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }
}

mod fake;
