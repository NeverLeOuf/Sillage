//! Partage d'écran et raccourci clavier : ce que le bureau accorde par son « portail ».

use crate::engine::api::{Action, SourceKind};
use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use futures_util::stream::{select, StreamExt};
use std::collections::BTreeMap;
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

/// Raccourcis accordés par le bureau. Ils se règlent chez lui : changer les touches ici n'a pas d'effet.
pub struct Shortcuts;

impl Shortcuts {
    pub fn set(&self, _: Keys) {}
}

pub type Keys = BTreeMap<Action, String>;

/// Propose les actions au bureau. `ready` reçoit les touches attribuées, rien si le bureau ne sait pas
/// faire ; `event` reçoit l'action, et si la touche est enfoncée ou relâchée.
pub fn shortcuts(keys: Keys, ready: impl Fn(Keys) + Send + Sync + 'static, event: impl Fn(Action, bool) + Send + Sync + 'static) -> Shortcuts {
    let id = |a: Action| format!("{a:?}").to_lowercase();
    let find = move |name: &str| Action::ALL.into_iter().find(|a| id(*a) == name);
    runtime().spawn(async move {
        let bind = async {
            let g = GlobalShortcuts::new().await?;
            let session = g.create_session(Default::default()).await?;
            let down = g.receive_activated().await?.map(|e| (e.shortcut_id().to_string(), true));
            let up = g.receive_deactivated().await?.map(|e| (e.shortcut_id().to_string(), false));
            let wanted: Vec<NewShortcut> = Action::ALL
                .into_iter()
                .map(|a| NewShortcut::new(id(a), a.name()).preferred_trigger(keys.get(&a).map(|k| k.to_uppercase()).as_deref()))
                .collect();
            let r = g.bind_shortcuts(&session, &wanted, None, BindShortcutsOptions::default()).await?.response()?;
            let given = r.shortcuts().iter().map(|s| (find(s.id()), s.trigger_description().to_string()));
            let given: Keys = given.filter_map(|(a, k)| Some((a?, k))).filter(|(_, k)| !k.is_empty()).collect();
            Ok::<_, ashpd::Error>((session, select(down.boxed(), up.boxed()), given))
        };
        match bind.await {
            Ok((_session, events, given)) => {
                ready(given);
                let each = |(name, pressed): (String, bool)| {
                    find(&name).into_iter().for_each(|a| event(a, pressed));
                    std::future::ready(())
                };
                events.for_each(each).await;
            }
            Err(e) => {
                crate::log_line(&format!("raccourcis indisponibles : {e}"));
                ready(Keys::new());
            }
        }
    });
    Shortcuts
}
