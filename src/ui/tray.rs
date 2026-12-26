//! Icône près de l'horloge : elle rappelle ce qui tourne et rouvre la fenêtre.

use super::{Shared, Wish};
use crate::engine::api::{Command, State};
use std::sync::Arc;

/// Ce que montre l'icône.
#[derive(Default, Clone, Copy, PartialEq)]
struct Look {
    recording: bool,
    replay: bool,
    live: bool,
    source: bool,
}

impl Look {
    fn of(s: &State) -> Look {
        Look { recording: s.recording.is_some(), replay: s.replay.is_some(), live: s.stream.is_some(), source: s.source.is_some() }
    }

    fn title(self) -> &'static str {
        match self {
            Look { live: true, recording: true, .. } => "Sillage : en direct, enregistrement en cours",
            Look { live: true, .. } => "Sillage : en direct",
            Look { recording: true, .. } => "Sillage : enregistrement en cours",
            Look { replay: true, .. } => "Sillage : derniers instants gardés",
            _ => "Sillage",
        }
    }

    /// Icône de l'app, avec une pastille rouge pendant l'enregistrement ou le direct. Pixels RGBA.
    fn icon(self) -> (Vec<u8>, u32) {
        const N: u32 = 32;
        let png = image::load_from_memory_with_format(include_bytes!("../../appimage/sillage.png"), image::ImageFormat::Png);
        let mut i = png.map(|i| i.resize_exact(N, N, image::imageops::FilterType::Triangle).to_rgba8()).unwrap_or_else(|_| image::RgbaImage::new(N, N));
        if self.recording || self.live {
            for (x, y, p) in i.enumerate_pixels_mut() {
                let d = ((x as f32 - 23.0).powi(2) + (y as f32 - 23.0).powi(2)).sqrt();
                if d < 8.5 {
                    *p = image::Rgba(if d < 7.0 { [0xe0, 0x47, 0x4c, 255] } else { [0x1d, 0x1e, 0x20, 255] });
                }
            }
        }
        (i.into_raw(), N)
    }

    /// Lignes du menu : identifiant, texte, utilisable.
    fn menu(self) -> [Option<(&'static str, &'static str, bool)>; 7] {
        [
            Some(("ouvrir", "Ouvrir Sillage", true)),
            None,
            Some(("enregistrer", if self.recording { "Arrêter l'enregistrement" } else { "Enregistrer" }, self.recording || self.source)),
            Some(("clips", if self.replay { "Désactiver les derniers instants" } else { "Activer les derniers instants" }, self.replay || self.source)),
            Some(("clip", "Garder un clip", self.replay)),
            None,
            Some(("quitter", "Quitter", true)),
        ]
    }
}

fn act(shared: &Shared, look: Look, id: &str) {
    match id {
        "ouvrir" => shared.wish(Wish::Show),
        "quitter" => shared.wish(Wish::Quit),
        "enregistrer" => shared.engine().send(if look.recording { Command::StopRecording } else { Command::StartRecording }),
        "clips" => shared.engine().send(Command::SetReplay(!look.replay)),
        "clip" => shared.engine().send(Command::SaveClip(None)),
        _ => {}
    }
}

#[cfg(target_os = "linux")]
pub use linux::Tray;
#[cfg(windows)]
pub use windows::Tray;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ksni::blocking::{Handle, TrayMethods};
    use std::sync::Mutex;

    struct Item {
        shared: Arc<Shared>,
        look: Look,
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "sillage".into()
        }
        fn title(&self) -> String {
            self.look.title().into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            let (rgba, n) = self.look.icon();
            // Le bureau attend l'ordre ARGB.
            let data = rgba.chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
            vec![ksni::Icon { width: n as i32, height: n as i32, data }]
        }
        fn activate(&mut self, _: i32, _: i32, _: Option<String>) {
            act(&self.shared, self.look, "ouvrir");
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            let line = |l: Option<(&'static str, &'static str, bool)>| match l {
                None => ksni::MenuItem::Separator,
                Some((id, text, enabled)) => ksni::menu::StandardItem {
                    label: text.into(),
                    enabled,
                    activate: Box::new(move |t: &mut Self, _| act(&t.shared, t.look, id)),
                    ..Default::default()
                }
                .into(),
            };
            self.look.menu().into_iter().map(line).collect()
        }
    }

    pub struct Tray {
        handle: Option<Handle<Item>>,
        look: Mutex<Look>,
    }

    impl Tray {
        pub fn new(shared: Arc<Shared>) -> Tray {
            let handle = Item { shared, look: Look::default() }.spawn();
            let handle = handle.inspect_err(|e| crate::log!("pas d'icône près de l'horloge : {e}")).ok();
            Tray { handle, look: Default::default() }
        }

        /// Faux si le bureau n'affiche pas ces icônes, comme GNOME : fermer la fenêtre doit alors quitter.
        pub fn present(&self) -> bool {
            self.handle.is_some()
        }

        pub fn update(&self, s: &State) {
            let look = Look::of(s);
            if std::mem::replace(&mut *self.look.lock().unwrap(), look) != look {
                if let Some(h) = &self.handle {
                    h.update(|t| t.look = look);
                }
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::sync::{mpsc, Mutex};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use ::windows::Win32::Foundation::{LPARAM, WPARAM};
    use ::windows::Win32::System::Threading::GetCurrentThreadId;
    use ::windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG, WM_APP};

    pub struct Tray {
        look: Arc<Mutex<Look>>,
        /// Fil de l'icône : Windows exige que tout s'y passe.
        thread: Option<u32>,
    }

    fn menu(look: Look) -> Menu {
        let m = Menu::new();
        for l in look.menu() {
            let _ = match l {
                None => m.append(&PredefinedMenuItem::separator()),
                Some((id, text, enabled)) => m.append(&MenuItem::with_id(id, text, enabled, None)),
            };
        }
        m
    }

    fn icon(look: Look) -> Option<Icon> {
        let (rgba, n) = look.icon();
        Icon::from_rgba(rgba, n, n).ok()
    }

    impl Tray {
        pub fn new(shared: Arc<Shared>) -> Tray {
            let look: Arc<Mutex<Look>> = Default::default();
            let (tx, rx) = mpsc::channel();
            let l = look.clone();
            std::thread::spawn(move || {
                let (s, k) = (shared.clone(), l.clone());
                MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
                    let look = *k.lock().unwrap();
                    act(&s, look, e.id().as_ref());
                })));
                TrayIconEvent::set_event_handler(Some(move |e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        shared.wish(Wish::Show);
                    }
                }));
                let mut b = TrayIconBuilder::new().with_tooltip("Sillage").with_menu(Box::new(menu(Look::default()))).with_menu_on_left_click(false);
                if let Some(i) = icon(Look::default()) {
                    b = b.with_icon(i);
                }
                let tray = match b.build() {
                    Ok(t) => t,
                    Err(e) => {
                        crate::log!("pas d'icône près de l'horloge : {e}");
                        let _ = tx.send(None);
                        return;
                    }
                };
                let _ = tx.send(Some(unsafe { GetCurrentThreadId() }));
                let mut m = MSG::default();
                while unsafe { GetMessageW(&mut m, None, 0, 0) }.0 > 0 {
                    if m.hwnd.is_invalid() && m.message == WM_APP {
                        let look = *l.lock().unwrap();
                        let _ = tray.set_tooltip(Some(look.title()));
                        let _ = tray.set_icon(icon(look));
                        tray.set_menu(Some(Box::new(menu(look))));
                        continue;
                    }
                    unsafe {
                        let _ = TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                }
            });
            Tray { look, thread: rx.recv().ok().flatten() }
        }

        pub fn present(&self) -> bool {
            self.thread.is_some()
        }

        pub fn update(&self, s: &State) {
            let look = Look::of(s);
            if std::mem::replace(&mut *self.look.lock().unwrap(), look) != look {
                if let Some(t) = self.thread {
                    let _ = unsafe { PostThreadMessageW(t, WM_APP, WPARAM(0), LPARAM(0)) };
                }
            }
        }
    }
}
