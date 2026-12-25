//! Partage d'écran et raccourci clavier : ce que le bureau accorde par son « portail ».

use crate::engine::api::SourceKind;
use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use futures_util::StreamExt;
use std::os::fd::OwnedFd;

/// Un seul moteur asynchrone pour tout le programme : la connexion D-Bus est partagée et en dépend.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        let mut b = tokio::runtime::Builder::new_multi_thread();
        b.worker_threads(1).enable_all().build().expect("moteur asynchrone")
    })
}

/// Partage en cours. Le bureau arrête d'envoyer des images quand il est abandonné.
pub struct Portal {
    session: Session<Screencast>,
    pub fd: OwnedFd,
    pub node: u32,
    /// À usage unique : à garder pour la prochaine fois, afin que le bureau ne redemande rien.
    pub token: Option<String>,
}

impl Portal {
    /// Avec un jeton valable, aucune fenêtre ne s'ouvre. Sinon le bureau demande quoi partager.
    pub fn open(kind: SourceKind, token: Option<&str>) -> Result<Portal, String> {
        let run = async {
            let p = Screencast::new().await?;
            let session = p.create_session(Default::default()).await?;
            let cursors = p.available_cursor_modes().await.unwrap_or_default();
            let cursor = if cursors.contains(CursorMode::EMBEDDED) { CursorMode::EMBEDDED } else { CursorMode::HIDDEN };
            let kind = match kind {
                SourceKind::Window => SourceType::WINDOW,
                SourceKind::Screen => SourceType::MONITOR,
            };
            let o = SelectSourcesOptions::default()
                .set_cursor_mode(cursor)
                .set_sources(kind)
                .set_multiple(false)
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token);
            p.select_sources(&session, o).await?.response()?;
            let r = p.start(&session, None, Default::default()).await?.response()?;
            let node = r.streams().first().map(|s| s.pipe_wire_node_id());
            let fd = p.open_pipe_wire_remote(&session, Default::default()).await?;
            Ok::<_, ashpd::Error>((session, fd, node, r.restore_token().map(String::from)))
        };
        let (session, fd, node, token) = runtime().block_on(run).map_err(|e| match e {
            ashpd::Error::Response(_) => "rien n'a été choisi".to_string(),
            e => format!("le bureau refuse le partage d'écran : {e}"),
        })?;
        Ok(Portal { session, fd, node: node.ok_or("rien n'a été choisi")?, token })
    }
}

impl Drop for Portal {
    fn drop(&mut self) {
        let _ = runtime().block_on(self.session.close());
    }
}

/// Demande au bureau un raccourci « Sauvegarder le clip ». `ready` reçoit la touche attribuée,
/// ou rien si le bureau ne sait pas faire.
pub fn clip_shortcut(ready: impl FnOnce(Option<String>) + Send + 'static, pressed: impl Fn() + Send + Sync + 'static) {
    runtime().spawn(async move {
        let bind = async {
            let g = GlobalShortcuts::new().await?;
            let session = g.create_session(Default::default()).await?;
            let events = g.receive_activated().await?;
            let s = NewShortcut::new("clip", "Sauvegarder le clip").preferred_trigger("ALT+F10");
            let r = g.bind_shortcuts(&session, &[s], None, BindShortcutsOptions::default()).await?.response()?;
            let key = r.shortcuts().first().map(|s| s.trigger_description().to_string());
            Ok::<_, ashpd::Error>((session, events, key.filter(|k| !k.is_empty())))
        };
        match bind.await {
            Ok((_session, events, key)) => {
                ready(key);
                events.for_each(|_| std::future::ready(pressed())).await;
            }
            Err(_) => ready(None),
        }
    });
}
