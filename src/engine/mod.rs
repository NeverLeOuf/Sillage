//! Moteur de Sillage : capture, son, enregistrement, clips et stream.
//! L'interface ne parle qu'à [`Engine`], avec les types de [`api`].

pub mod api;
#[cfg(target_os = "linux")]
pub mod audio;
#[cfg(target_os = "linux")]
mod core;
mod fake;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod live;
#[cfg(target_os = "linux")]
pub mod output;

use api::{Command, State};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;

#[cfg(target_os = "linux")]
use self::core::Msg;
#[cfg(not(target_os = "linux"))]
pub enum Msg {
    User(Command),
}

/// Poignée légère : on peut la cloner et l'appeler depuis le fil de la fenêtre, elle ne bloque jamais.
#[derive(Clone)]
pub struct Engine {
    tx: mpsc::Sender<Msg>,
    state: Arc<Mutex<State>>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Engine {
    /// Lance le moteur. `on_change` est appelé, depuis un autre fil, quand il y a du nouveau à afficher.
    #[cfg(target_os = "linux")]
    pub fn start(on_change: impl Fn() + Send + 'static) -> Engine {
        self::core::start(on_change)
    }

    /// Moteur simulé : il ne capture rien, mais répond comme le vrai. Pour dessiner l'interface.
    pub fn fake(on_change: impl Fn() + Send + 'static) -> Engine {
        fake::start(on_change)
    }

    pub fn send(&self, c: Command) {
        let _ = self.tx.send(Msg::User(c));
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// À appeler avant de quitter le programme : attend que les vidéos soient terminées.
    pub fn quit(&self) {
        self.send(Command::Quit);
        let thread = self.thread.lock().unwrap().take();
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
}
