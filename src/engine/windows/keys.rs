//! Raccourcis valables partout, même dans un jeu.

use crate::engine::api::Action;
use std::collections::BTreeMap;
use std::sync::mpsc;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub type Keys = BTreeMap<Action, String>;

pub struct Shortcuts(mpsc::Sender<Keys>);

impl Shortcuts {
    pub fn set(&self, keys: Keys) {
        let _ = self.0.send(keys);
    }
}

/// Lit « Ctrl+Alt+F10 ». Rend les touches à maintenir, puis la touche principale.
pub fn parse(text: &str) -> Option<(HOT_KEY_MODIFIERS, u16)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in text.split('+').map(|p| p.trim().to_uppercase()) {
        let one = part.chars().next().filter(|c| part.len() == 1 && c.is_ascii_alphanumeric());
        match part.as_str() {
            "CTRL" => mods |= MOD_CONTROL,
            "ALT" => mods |= MOD_ALT,
            "SHIFT" | "MAJ" => mods |= MOD_SHIFT,
            "WIN" => mods |= MOD_WIN,
            "SPACE" | "ESPACE" => key = Some(VK_SPACE.0),
            "PRINT" | "IMPR" => key = Some(VK_SNAPSHOT.0),
            "INSERT" | "INSER" => key = Some(VK_INSERT.0),
            "HOME" => key = Some(VK_HOME.0),
            "END" => key = Some(VK_END.0),
            "PAGEUP" => key = Some(VK_PRIOR.0),
            "PAGEDOWN" => key = Some(VK_NEXT.0),
            "PAUSE" => key = Some(VK_PAUSE.0),
            "CAPSLOCK" => key = Some(VK_CAPITAL.0),
            "MOUSE4" => key = Some(VK_XBUTTON1.0),
            "MOUSE5" => key = Some(VK_XBUTTON2.0),
            p => {
                let f = p.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=24).contains(n));
                key = Some(f.map(|n| VK_F1.0 + n - 1).or(one.map(|c| c as u16))?);
            }
        }
    }
    key.map(|k| (mods, k))
}

/// `ready` reçoit les touches obtenues, à chaque changement : une touche déjà prise par un autre
/// logiciel en est absente. `event` reçoit l'action, et si la touche est enfoncée ou relâchée.
pub fn shortcuts(keys: Keys, ready: impl Fn(Keys) + Send + Sync + 'static, event: impl Fn(Action, bool) + Send + Sync + 'static) -> Shortcuts {
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(keys);
    std::thread::spawn(move || unsafe {
        let mut held = vec![];
        // Celle-ci n'est que regardée : le jeu et l'application vocale doivent la recevoir aussi.
        let mut talk: Option<u16> = None;
        let mut talking = false;
        loop {
            match rx.try_recv() {
                Ok(keys) => {
                    held.drain(..).for_each(|id| drop(UnregisterHotKey(None, id)));
                    let mut given = Keys::new();
                    talk = None;
                    for (a, text) in keys {
                        let Some((mods, key)) = parse(&text) else { continue };
                        let id = a as i32 + 1;
                        if a == Action::Talk {
                            talk = Some(key);
                        } else if RegisterHotKey(None, id, mods | MOD_NOREPEAT, key as u32).is_ok() {
                            held.push(id);
                        } else {
                            continue;
                        }
                        given.insert(a, text);
                    }
                    ready(given);
                }
                Err(mpsc::TryRecvError::Disconnected) => return,
                Err(_) => {}
            }
            MsgWaitForMultipleObjects(None, false, if talk.is_some() { 15 } else { 300 }, QS_ALLINPUT);
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                if let Some(a) = Action::ALL.into_iter().find(|a| m.message == WM_HOTKEY && m.wParam.0 == *a as usize + 1) {
                    event(a, true);
                }
            }
            let down = talk.is_some_and(|k| GetAsyncKeyState(k as i32) < 0);
            if down != talking {
                talking = down;
                event(Action::Talk, down);
            }
        }
    });
    Shortcuts(tx)
}
