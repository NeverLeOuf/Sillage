//! Fenêtre de Sillage. Elle ne fait que lire l'état du moteur et lui envoyer des ordres.
//!
//! Fermer la fenêtre libère tout son rendu : pendant le jeu, il ne reste que le moteur et une icône
//! près de l'horloge.

mod capture;
mod scenes;
mod settings;
mod system;
mod theme;
mod thumbs;
mod tray;
mod videos;
mod widgets;

use crate::engine::{api::*, platform::remote, Engine};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use theme::icon;
use widgets::*;

/// Préférences de la fenêtre, à part des réglages du moteur.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    preview: bool,
    /// Fermer la fenêtre laisse Sillage tourner.
    background: bool,
    /// Garder les derniers instants dès l'ouverture de Sillage.
    replay_at_start: bool,
    /// Longueur choisie sur la frise.
    keep: u32,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { preview: true, background: true, replay_at_start: false, keep: 30 }
    }
}

fn prefs_path() -> PathBuf {
    crate::home().join("interface.json")
}

impl Prefs {
    fn load() -> Prefs {
        std::fs::read_to_string(prefs_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save(&self) {
        let r = serde_json::to_string_pretty(self).map_err(|e| e.to_string());
        if let Err(e) = r.and_then(|t| std::fs::write(prefs_path(), t).map_err(|e| e.to_string())) {
            crate::log!("préférences non enregistrées : {e}");
        }
    }
}

/// Ce que se partagent le moteur, l'icône et la fenêtre.
#[derive(Default)]
struct Shared {
    engine: OnceLock<Engine>,
    /// Présent quand la fenêtre est ouverte.
    window: Mutex<Option<egui::Context>>,
    wish: Mutex<Wish>,
    woken: Condvar,
    /// Volume du mélange, dix fois par seconde, pour dessiner la frise.
    waves: Mutex<Waves>,
    painted: Mutex<Option<Instant>>,
    seen: Mutex<Seen>,
    /// Dernier fichier écrit, annoncé quelques secondes dans la fenêtre.
    news: Mutex<Option<(Instant, &'static str, PathBuf)>>,
    /// L'aperçu a été coupé parce que la fenêtre n'était plus visible.
    paused: AtomicBool,
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Wish {
    #[default]
    None,
    Show,
    Quit,
}

#[derive(Default)]
struct Waves {
    levels: VecDeque<f32>,
    last: Option<Instant>,
}

/// Dernières valeurs vues, pour ne réagir qu'aux changements.
#[derive(Default, PartialEq, Clone)]
struct Seen {
    shows: u32,
    clip: Option<PathBuf>,
    recording: Option<PathBuf>,
    screenshot: Option<PathBuf>,
    export: Option<PathBuf>,
}

impl Shared {
    fn engine(&self) -> &Engine {
        self.engine.get().expect("le moteur démarre avant tout le reste")
    }

    fn wish(&self, w: Wish) {
        let mut now = self.wish.lock().unwrap();
        if *now != Wish::Quit {
            *now = w;
        }
        self.woken.notify_all();
        if let Some(c) = &*self.window.lock().unwrap() {
            c.request_repaint();
        }
    }

    /// Appelé par le moteur, depuis son fil, à chaque nouveauté.
    fn changed(&self, tray: &tray::Tray) {
        let Some(engine) = self.engine.get() else { return };
        let s = engine.state();
        if s.replay.is_some() {
            let mut w = self.waves.lock().unwrap();
            if w.last.is_none_or(|t| t.elapsed() >= Duration::from_millis(95)) {
                w.last = Some(Instant::now());
                w.levels.push_back(s.levels.iter().fold(0.0, |a, b| a.max(*b)));
                while w.levels.len() > 3000 {
                    w.levels.pop_front();
                }
            }
        } else {
            self.waves.lock().unwrap().levels.clear();
        }

        let new = Seen { shows: s.show_requests, clip: s.last_clip.clone(), recording: s.last_recording.clone(), screenshot: s.last_screenshot.clone(), export: s.last_export.clone() };
        let old = std::mem::replace(&mut *self.seen.lock().unwrap(), new.clone());
        if new.shows != old.shows {
            self.wish(Wish::Show);
        }
        if let Some(p) = new.screenshot.filter(|p| Some(p) != old.screenshot.as_ref()) {
            *self.news.lock().unwrap() = Some((Instant::now(), "Capture d'écran enregistrée", p));
        }
        for (new, old, text) in [(new.clip, old.clip, "Clip gardé"), (new.recording, old.recording, "Vidéo enregistrée")] {
            if let Some(p) = new.filter(|p| Some(p) != old.as_ref()) {
                *self.news.lock().unwrap() = Some((Instant::now(), text, p.clone()));
                let image = engine.preview().or_else(|| s.source.as_ref().and_then(|s| s.thumbnail.clone()));
                if let Some(i) = image {
                    thumbs::save(&p, &i);
                }
            }
        }

        // Sous Wayland, une fenêtre cachée cesse seulement d'être redessinée : c'est ainsi qu'on le sait.
        let hidden = self.painted.lock().unwrap().is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if s.preview && hidden {
            self.paused.store(true, Ordering::Relaxed);
            engine.send(Command::SetPreview(false));
        }
        tray.update(&s);
        if let Some(c) = &*self.window.lock().unwrap() {
            c.request_repaint();
        }
    }
}

/// Lance l'app. `demo` : moteur simulé. `hidden` : sans ouvrir la fenêtre.
pub fn run(demo: bool, hidden: bool) {
    if !demo && remote::send("ouvrir") {
        return;
    }
    let shared = Arc::new(Shared::default());
    let tray = tray::Tray::new(shared.clone());
    let has_tray = tray.present();
    let s = shared.clone();
    let on_change = move || s.changed(&tray);
    let engine = if demo { Engine::fake(on_change) } else { Engine::start(on_change) };
    let _ = shared.engine.set(engine.clone());
    if Prefs::load().replay_at_start && engine.state().source.is_some() {
        engine.send(Command::SetReplay(true));
    }

    if !hidden || !has_tray {
        shared.wish(Wish::Show);
    }
    loop {
        let wish = {
            let mut w = shared.wish.lock().unwrap();
            while *w == Wish::None {
                w = shared.woken.wait(w).unwrap();
            }
            if *w == Wish::Show {
                *w = Wish::None;
            }
            *w
        };
        if wish == Wish::Quit {
            break;
        }
        let r = window(&shared);
        *shared.window.lock().unwrap() = None;
        *shared.painted.lock().unwrap() = None;
        engine.send(Command::SetPreview(false));
        system::give_back_memory();
        if let Err(e) = r {
            crate::log!("la fenêtre n'a pas pu s'ouvrir : {e}");
            break;
        }
        if !has_tray || !Prefs::load().background {
            break;
        }
    }
    engine.quit();
}

fn window(shared: &Arc<Shared>) -> eframe::Result {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../appimage/sillage.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Sillage")
            .with_app_id("sillage")
            .with_icon(icon)
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([860.0, 560.0]),
        // Attendre l'écran bloquerait le fil quand un jeu recouvre la fenêtre.
        glow_options: eframe::egui_glow::GlowConfiguration { vsync: false, ..Default::default() },
        multisampling: 0,
        ..Default::default()
    };
    let shared = shared.clone();
    eframe::run_native(
        "sillage",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            *shared.window.lock().unwrap() = Some(cc.egui_ctx.clone());
            Ok(Box::new(App::new(shared)))
        }),
    )
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Capture,
    Videos,
    Settings,
}

struct App {
    shared: Arc<Shared>,
    engine: Engine,
    state: State,
    prefs: Prefs,
    tab: Tab,
    /// Réglages affichés. En avance sur ceux du moteur tant qu'on les modifie.
    draft: Settings,
    changed_at: Option<Instant>,
    sent_at: Option<Instant>,
    capture: capture::Capture,
    scenes: scenes::Scenes,
    videos: videos::Videos,
    settings: settings::Page,
}

impl App {
    fn new(shared: Arc<Shared>) -> App {
        let engine = shared.engine().clone();
        let state = engine.state();
        App {
            draft: state.settings.clone(),
            prefs: Prefs::load(),
            tab: Tab::Capture,
            changed_at: None,
            sent_at: None,
            capture: Default::default(),
            scenes: Default::default(),
            videos: Default::default(),
            settings: Default::default(),
            shared,
            engine,
            state,
        }
    }

    fn send(&self, c: Command) {
        self.engine.send(c);
    }

    fn folder(&self) -> PathBuf {
        self.draft.folder.clone().unwrap_or_else(|| system::videos().clone())
    }

    fn active(&self) -> bool {
        self.state.recording.is_some() || self.state.replay.is_some() || self.state.stream.is_some()
    }

    /// Envoie les réglages modifiés, sans écrire le fichier à chaque lettre tapée ou pixel glissé.
    fn sync(&mut self, before: &Settings, ctx: &egui::Context) {
        if self.draft != *before {
            self.changed_at.get_or_insert_with(Instant::now);
        }
        const PAUSE: Duration = Duration::from_millis(150);
        match self.changed_at {
            Some(t) if t.elapsed() >= PAUSE => {
                self.send(Command::SetSettings(self.draft.clone()));
                (self.changed_at, self.sent_at) = (None, Some(Instant::now()));
            }
            Some(_) => ctx.request_repaint_after(PAUSE),
            None if self.sent_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) => self.draft = self.state.settings.clone(),
            None => ctx.request_repaint_after(Duration::from_secs(1)),
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (tab, name) in [(Tab::Capture, "Capture"), (Tab::Videos, "Vidéos"), (Tab::Settings, "Réglages")] {
                let on = self.tab == tab;
                let text = egui::RichText::new(name).color(if on { egui::Color32::WHITE } else { theme::DIM });
                let r = ui.add(egui::Button::new(text).frame_when_inactive(on).min_size(egui::vec2(84.0, 30.0)).selected(on));
                if r.clicked() {
                    self.tab = tab;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                if let Some(r) = &self.state.recording {
                    let (i, color, help) = if r.paused {
                        (icon::PAUSE, theme::AMBER, "Enregistrement en pause")
                    } else {
                        (icon::RECORD, theme::RED_HOVER, "Enregistrement en cours")
                    };
                    ui.label(title(with_icon(i, &clock(r.seconds as u64))).color(color)).on_hover_text(help);
                }
                if let Some(s) = &self.state.stream {
                    let (color, text) = match (s.status, s.since) {
                        (StreamStatus::Live, Some(t)) => (theme::RED_HOVER, format!("DIRECT {}", clock(t.elapsed().as_secs()))),
                        (StreamStatus::Reconnecting, _) => (theme::AMBER, "Reconnexion…".into()),
                        _ => (theme::AMBER, "Connexion…".into()),
                    };
                    ui.label(title(with_icon(icon::LIVE, &text)).color(color));
                }
            });
        });
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            if let Some(s) = &self.state.source {
                if let Some((w, h)) = s.size {
                    let hz = s.max_fps.map_or(String::new(), |f| format!(" à {f:.0} Hz"));
                    ui.label(small(format!("Source {w} × {h}{hz}")));
                }
                match s.direct {
                    Some(true) => {
                        ui.label(small("Image directe")).on_hover_text("L'image reste sur la carte graphique, le processeur ne la copie pas.");
                    }
                    Some(false) => {
                        ui.label(small(with_icon(icon::WARNING, "Image copiée")).color(theme::AMBER))
                            .on_hover_text("Le processeur copie chaque image, ce qui peut coûter des FPS en jeu.");
                    }
                    None => {}
                }
            }
            if let Some(s) = self.state.stats {
                let n = |v: f32| format!("{v:.1}").replace('.', ",");
                ui.label(small(format!("Processeur {} %", n(s.cpu)))).on_hover_text("Ce que Sillage utilise, sur tout le processeur.");
                if let Some(e) = s.encoder {
                    ui.label(small(format!("Encodeur {e:.0} %"))).on_hover_text("Part du circuit vidéo de la carte graphique utilisée par Sillage.");
                }
                if s.fps > 0.0 {
                    ui.label(small(format!("{:.0} images/s", s.fps)));
                }
            }
            if let Some(r) = self.state.recording.as_ref().filter(|r| r.lost > 0) {
                let text = format!("{} image{} perdue{}", r.lost, plural(r.lost), plural(r.lost));
                ui.label(small(text).color(theme::AMBER)).on_hover_text("L'encodeur n'a pas pu les traiter à temps.");
            }
            if let Some(s) = &self.state.stream {
                ui.label(small(format!("Direct {} kb/s, {} image{} non envoyée{}", s.kbps, s.dropped, plural(s.dropped), plural(s.dropped))));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(free) = self.state.free_disk {
                    let mut text = format!("{} libres", size(free));
                    // Une estimation honnête demande quelques secondes d'enregistrement.
                    if let Some(r) = self.state.recording.as_ref().filter(|r| r.seconds > 10.0 && r.bytes > 0) {
                        let left = free as f64 / (r.bytes as f64 / r.seconds as f64);
                        text += &format!(", soit {:.0} h d'enregistrement", left / 3600.0);
                    }
                    let low = free < 10_000_000_000;
                    let label = small(with_icon(icon::DISK, &text));
                    ui.label(if low { label.color(theme::AMBER) } else { label });
                }
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        *self.shared.painted.lock().unwrap() = Some(Instant::now());
        self.state = self.engine.state();
        let wish = *self.shared.wish.lock().unwrap();
        match wish {
            Wish::Show => {
                *self.shared.wish.lock().unwrap() = Wish::None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            // La demande reste en place : elle arrête aussi la boucle de `run`.
            Wish::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Wish::None => {}
        }
        self.ask_preview(&ctx);
        let (settings, prefs) = (self.draft.clone(), self.prefs.clone());

        let bar = |m: i8| egui::Frame::new().fill(theme::BAR).inner_margin(egui::Margin::symmetric(m, 0));
        egui::Panel::top("entête").exact_size(40.0).frame(bar(14)).show(ui, |ui| self.header(ui));
        egui::Panel::bottom("état").exact_size(26.0).frame(bar(12)).show(ui, |ui| self.status(ui));
        if let Some(a) = self.state.alert.clone() {
            let (i, c) = match a.level {
                Level::Info => (icon::INFO, theme::KEEP_HOVER),
                Level::Warning => (icon::WARNING, theme::AMBER),
                Level::Error => (icon::WARNING, theme::RED_HOVER),
            };
            let closed = egui::Panel::top("alerte").frame(egui::Frame::new()).show(ui, |ui| banner(ui, i, c, &capitalize(&a.text))).inner;
            if closed {
                self.send(Command::DismissAlert);
            }
        }
        match self.tab {
            Tab::Capture => self.capture_tab(ui),
            Tab::Videos => self.videos_tab(ui),
            Tab::Settings => self.settings_tab(ui),
        }
        self.choices(&ctx);

        self.sync(&settings, &ctx);
        if self.prefs != prefs {
            self.prefs.save();
        }
        // Les durées affichées avancent chaque seconde, même si le moteur n'a rien de neuf.
        if self.state.recording.is_some() || self.state.stream.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }
}

/// Les messages du moteur commencent en minuscule, pour pouvoir être cités dans une phrase.
fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    let mut s: String = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    if !s.ends_with(['.', '!', '?', '…']) {
        s.push('.');
    }
    s
}
