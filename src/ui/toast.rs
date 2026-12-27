//! Confirmation en jeu : un mot, deux secondes, par-dessus tout. C'est une petite fenêtre du bureau, rien
//! n'entre dans le jeu. Elle n'existe que pendant ces deux secondes : le reste du temps, le jeu garde
//! l'écran pour lui seul, ce dont dépend sa latence.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Quelque chose tourne : enregistrement ou direct.
    Red,
    Done,
    Mic,
    Muted,
    Problem,
}

pub struct Toast {
    tx: mpsc::Sender<(Kind, String)>,
    on: AtomicBool,
}

impl Toast {
    pub fn new(on: bool) -> Toast {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || system::run(rx));
        Toast { tx, on: AtomicBool::new(on) }
    }

    pub fn enable(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    pub fn show(&self, kind: Kind, text: String) {
        if self.on.load(Ordering::Relaxed) {
            let _ = self.tx.send((kind, text));
        }
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;
    use std::collections::HashMap;
    use zbus::Variant as Value;
    use zbus::Connection;

    /// Wayland ne laisse pas une app se placer elle-même au-dessus d'un jeu : c'est le bureau qui affiche.
    pub fn run(rx: mpsc::Receiver<(Kind, String)>) {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        let mut bus = None;
        let mut last = 0;
        while let Ok((kind, text)) = rx.recv() {
            let said = rt.block_on(async {
                if bus.is_none() {
                    bus = Some(Connection::session().await?);
                }
                let Some(c) = &bus else { return Ok(last) };
                match kde(c, kind, &text).await {
                    Ok(()) => Ok(last),
                    Err(_) => notify(c, kind, &text, last).await,
                }
            });
            match said {
                Ok(id) => last = id,
                Err(e) => {
                    crate::log!("confirmation non affichée : {e}");
                    bus = None;
                }
            }
        }
    }

    fn icon(kind: Kind) -> &'static str {
        match kind {
            Kind::Red => "media-record",
            Kind::Done => "dialog-ok",
            Kind::Mic => "microphone-sensitivity-high",
            Kind::Muted => "microphone-sensitivity-muted",
            Kind::Problem => "dialog-warning",
        }
    }

    /// Le même affichage que le volume sous KDE Plasma.
    async fn kde(c: &Connection, kind: Kind, text: &str) -> zbus::Result<()> {
        c.call_method(Some("org.kde.plasmashell"), "/org/kde/osdService", Some("org.kde.osdService"), "showText", &(icon(kind), text)).await?;
        Ok(())
    }

    /// Ailleurs, une notification ordinaire, qui remplace la précédente et ne reste pas dans l'historique.
    async fn notify(c: &Connection, kind: Kind, text: &str, last: u32) -> zbus::Result<u32> {
        let hints = HashMap::from([("transient", Value::from(true)), ("desktop-entry", Value::from("sillage"))]);
        let body = ("Sillage", last, icon(kind), text, "", Vec::<&str>::new(), hints, 2000i32);
        let r = c.call_method(Some("org.freedesktop.Notifications"), "/org/freedesktop/Notifications", Some("org.freedesktop.Notifications"), "Notify", &body).await?;
        r.body().deserialize()
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::*;

    const SHOWN: Duration = Duration::from_millis(1800);

    pub fn run(rx: mpsc::Receiver<(Kind, String)>) {
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: GetModuleHandleW(None).unwrap_or_default().into(), lpszClassName: w!("SillageConfirmation"), ..Default::default() };
            RegisterClassW(&class);
        }
        let mut next = rx.recv().ok();
        while let Some((kind, text)) = next.take() {
            let window = match open(kind, &text) {
                Ok(w) => w,
                Err(e) => {
                    crate::log!("confirmation non affichée : {e}");
                    next = rx.recv().ok();
                    continue;
                }
            };
            // Une nouvelle confirmation remplace aussitôt la précédente.
            let end = Instant::now() + SHOWN;
            while next.is_none() && Instant::now() < end {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&m) };
                }
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(n) => next = Some(n),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            let _ = unsafe { DestroyWindow(window) };
            if next.is_none() {
                next = rx.recv().ok();
            }
        }
    }

    extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// En haut à droite de l'écran où l'on joue. Les clics passent au travers, et elle ne prend jamais la main.
    fn open(kind: Kind, text: &str) -> windows::core::Result<HWND> {
        unsafe {
            let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let (mut dpi, mut dpi_y) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
            let px = |n: i32| n * dpi as i32 / 96;

            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let font = CreateFontW(-px(15), 0, 0, 0, FW_SEMIBOLD.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"));
            let old_font = SelectObject(dc, font.into());
            let mut words: Vec<u16> = text.encode_utf16().take(80).collect();
            let mut measured = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &words, &mut measured);
            let (width, height) = (measured.cx + px(52), px(40));
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let old_bitmap = SelectObject(dc, bitmap.into());

            let all = RECT { left: 0, top: 0, right: width, bottom: height };
            let color = |[r, g, b]: [u8; 3]| COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16);
            let back = CreateSolidBrush(color([0x12, 0x15, 0x1a]));
            FillRect(dc, &all, back);
            let dot = CreateSolidBrush(color(match kind {
                Kind::Red => [0xf0, 0x55, 0x58],
                Kind::Done => [0x5b, 0xc4, 0xf5],
                Kind::Mic => [0x3f, 0xc0, 0x7a],
                Kind::Muted | Kind::Problem => [0xf2, 0xb8, 0x3f],
            }));
            let (old_brush, old_pen) = (SelectObject(dc, dot.into()), SelectObject(dc, GetStockObject(NULL_PEN)));
            let _ = Ellipse(dc, px(16), height / 2 - px(5), px(27), height / 2 + px(6));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, color([0xe9, 0xec, 0xf1]));
            let mut place = RECT { left: px(36), ..all };
            DrawTextW(dc, &mut words, &mut place, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);

            let (x, y) = (info.rcMonitor.right - width - px(24), info.rcMonitor.top + px(24));
            let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let made = CreateWindowExW(style, w!("SillageConfirmation"), &HSTRING::from("Sillage, confirmation"), WS_POPUP, x, y, width, height, None, None, None, None);
            if let Ok(h) = made {
                // Absente des vidéos de l'écran. Les Windows d'avant 2020 y mettraient un carré noir : ils la filment.
                let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
                let round = CreateRoundRectRgn(0, 0, width + 1, height + 1, px(16), px(16));
                SetWindowRgn(h, Some(round), false);
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 240, LWA_ALPHA);
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                let _ = UpdateWindow(h);
                // Windows garde ce dessin tant que la fenêtre existe : il n'y a rien à redessiner.
                let to = GetDC(Some(h));
                let _ = BitBlt(to, 0, 0, width, height, Some(dc), 0, 0, SRCCOPY);
                ReleaseDC(Some(h), to);
            }
            for old in [old_font, old_bitmap, old_brush, old_pen] {
                SelectObject(dc, old);
            }
            for made in [font.into(), bitmap.into(), HGDIOBJ::from(back), dot.into()] {
                let _ = DeleteObject(made);
            }
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            made
        }
    }
}
