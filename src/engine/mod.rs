//! Moteur de Sillage : capture, son, enregistrement, clips et stream.
//! L'interface ne parle qu'à [`Engine`], avec les types de [`api`].

pub mod api;
pub mod audio;
pub mod check;
pub mod core;
mod fake;
pub mod live;
pub mod modes;
pub mod output;
pub mod play;
pub mod scene;
pub mod share_video;
pub mod video;

/// Ce qui dépend du système, avec les mêmes fonctions des deux côtés.
#[cfg_attr(windows, path = "windows/mod.rs")]
#[cfg_attr(target_os = "linux", path = "linux/mod.rs")]
pub mod platform;

use crate::hold::Hold;
use api::{Command, PreviewFrame, State, Thumbnail};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use self::core::Msg;

/// Poignée légère : on peut la cloner et l'appeler depuis le fil de la fenêtre, elle ne bloque jamais.
#[derive(Clone)]
pub struct Engine {
    tx: mpsc::Sender<Msg>,
    state: Arc<Mutex<State>>,
    preview: Arc<Mutex<Option<Arc<PreviewFrame>>>>,
    last_image: Arc<Mutex<Option<Arc<Thumbnail>>>>,
    /// Images encore en mémoire. `None` : moteur simulé.
    past: Option<Arc<play::Past>>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Engine {
    /// Lance le moteur. `on_change` est appelé, depuis un autre fil, quand il y a du nouveau à afficher.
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
        self.state.hold().clone()
    }

    /// Dernière image de l'aperçu (960 pixels de large au plus). `on_change` est appelé à
    /// chaque nouvelle image ; `Arc::ptr_eq` dit si elle a changé.
    pub fn preview(&self) -> Option<Arc<PreviewFrame>> {
        self.preview.hold().clone()
    }

    /// Petite image prise à la fin du dernier enregistrement ou du dernier clip, même sans aperçu. Elle est
    /// prête quand `State::last_recording` ou `State::last_clip` change.
    pub fn last_image(&self) -> Option<Arc<Thumbnail>> {
        self.last_image.hold().clone()
    }

    /// Petites images des derniers instants, une tous les `step` au moins, décodées sur un autre fil et
    /// seulement quand on les demande. Rien ne se passe pendant le jeu.
    pub fn glimpses(&self, step: Duration, changed: impl Fn() + Send + 'static) -> play::Glimpses {
        match &self.past {
            Some(p) => play::Glimpses::start(p.clone(), step, changed),
            None => fake::glimpses(step, changed),
        }
    }

    /// À appeler avant de quitter le programme : attend que les vidéos soient terminées.
    pub fn quit(&self) {
        self.send(Command::Quit);
        let thread = self.thread.hold().take();
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
}
