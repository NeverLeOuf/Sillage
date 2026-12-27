//! Fenêtre de Sillage. Elle ne fait que lire l'état du moteur et lui envoyer des ordres.
//!
//! Fermer la fenêtre libère tout son rendu : pendant le jeu, il ne reste que le moteur et une icône
//! près de l'horloge.

mod capture;
mod gpu;
mod motion;
mod player;
mod scenes;
mod settings;
mod system;
mod theme;
mod thumbs;
mod toast;
mod trail;
mod tray;
mod videos;
mod widgets;

use crate::hold::Hold;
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
    /// Garder un aperçu lent quand une autre fenêtre est devant, pour un second écran.
    second_screen: bool,
    /// Confirmer en jeu, par-dessus tout le reste, ce qu'une touche vient de faire.
    toast: bool,
    /// Volume du lecteur, de 0 à 1.
    volume: f32,
    /// Sans animations, même si le système les accepte.
    calm: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { preview: true, background: true, replay_at_start: false, keep: 30, second_screen: false, toast: true, volume: 0.8, calm: false }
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

/// Une seconde, c'est trop pour suivre un jeu sur un second écran ; trente images, c'est trop pour la carte.
const SLOW_PREVIEW: Duration = Duration::from_millis(200);
/// 60 images par seconde au plus : sans plafond, une souris à 8 000 Hz suffirait à redessiner sans arrêt.
const FASTEST_FRAME: Duration = Duration::from_micros(16_600);
/// Un aller-retour rapide vers une autre fenêtre ne coupe rien.
const GRACE: Duration = Duration::from_millis(500);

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
    /// Faux quand une autre fenêtre est devant : un jeu, presque toujours.
    front: AtomicBool,
    /// Notre fenêtre, pour demander à Windows si une autre la recouvre.
    handle: Mutex<Option<system::Handle>>,
    seen: Mutex<Option<Seen>>,
    toast: OnceLock<toast::Toast>,
    /// Dernier fichier écrit, annoncé quelques secondes dans la fenêtre.
    news: Mutex<Option<(Instant, &'static str, PathBuf)>>,
    /// L'aperçu a été coupé parce que la fenêtre n'était plus visible.
    paused: AtomicBool,
    /// Le système demande de réduire les animations.
    calm: AtomicBool,
    /// Sillage se lance avec la session. Lu à l'ouverture de la fenêtre, sur un autre fil.
    autostart: OnceLock<bool>,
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
    /// Repères posés dans l'enregistrement en cours, s'il y en a un, et s'il est en pause.
    marks: Option<(usize, bool)>,
    muted: bool,
    live: Option<StreamStatus>,
    scene: String,
    error: Option<String>,
}

impl Seen {
    fn of(s: &State) -> Seen {
        Seen {
            shows: s.show_requests,
            clip: s.last_clip.clone(),
            recording: s.last_recording.clone(),
            screenshot: s.last_screenshot.clone(),
            marks: s.recording.as_ref().map(|r| (r.marks.len(), r.paused)),
            muted: s.mic_muted,
            live: s.stream.as_ref().map(|s| s.status),
            scene: s.settings.scenes.get(s.settings.scene).map(|s| s.name.clone()).unwrap_or_default(),
            error: s.alert.as_ref().filter(|a| a.level == Level::Error).map(|a| a.text.clone()),
        }
    }

    /// Ce qui mérite d'être confirmé à quelqu'un qui joue. Le plus grave d'abord.
    fn since(&self, old: &Seen) -> Option<(toast::Kind, String)> {
        use toast::Kind::*;
        let say = |k, t: &str| Some((k, t.to_string()));
        if let Some(e) = self.error.as_ref().filter(|_| self.error != old.error) {
            return Some((Problem, capitalize(e)));
        }
        if self.live != old.live {
            match self.live {
                Some(StreamStatus::Live) => return say(Red, "En direct"),
                Some(StreamStatus::Reconnecting) => return say(Problem, "Direct coupé, nouvelle tentative"),
                Some(StreamStatus::Connecting) => {}
                None => return say(Done, "Direct terminé"),
            }
        }
        if self.clip != old.clip && self.clip.is_some() {
            return say(Done, "Clip gardé");
        }
        if self.recording != old.recording && self.recording.is_some() {
            return say(Done, "Vidéo enregistrée");
        }
        match (old.marks, self.marks) {
            (None, Some(_)) => return say(Red, "Enregistrement lancé"),
            (Some((_, a)), Some((_, b))) if a != b => return say(if b { Done } else { Red }, if b { "Enregistrement en pause" } else { "Enregistrement repris" }),
            (Some((a, _)), Some((b, _))) if b > a => return say(Done, "Repère posé"),
            _ => {}
        }
        if self.screenshot != old.screenshot && self.screenshot.is_some() {
            return say(Done, "Capture d'écran enregistrée");
        }
        if self.muted != old.muted {
            return say(if self.muted { Muted } else { Mic }, if self.muted { "Micro coupé" } else { "Micro ouvert" });
        }
        (self.scene != old.scene).then(|| (Done, format!("Scène {}", self.scene)))
    }
}

impl Shared {
    fn engine(&self) -> &Engine {
        self.engine.get().expect("le moteur démarre avant tout le reste")
    }

    fn wish(&self, w: Wish) {
        let mut now = self.wish.hold();
        if *now != Wish::Quit {
            *now = w;
        }
        self.woken.notify_all();
        if let Some(c) = &*self.window.hold() {
            c.request_repaint();
        }
    }

    /// Appelé par le moteur, depuis son fil, à chaque nouveauté.
    fn changed(&self, tray: &tray::Tray) {
        let Some(engine) = self.engine.get() else { return };
        let s = engine.state();
        if s.replay.is_some() {
            let mut w = self.waves.hold();
            if w.last.is_none_or(|t| t.elapsed() >= Duration::from_millis(95)) {
                w.last = Some(Instant::now());
                w.levels.push_back(s.levels.iter().fold(0.0, |a, b| a.max(*b)));
                while w.levels.len() > 3000 {
                    w.levels.pop_front();
                }
            }
        } else {
            self.waves.hold().levels.clear();
        }

        let new = Seen::of(&s);
        let old = self.seen.hold().replace(new.clone()).unwrap_or_else(|| new.clone());
        if new.shows != old.shows {
            self.wish(Wish::Show);
        }
        let front = self.front.load(Ordering::Relaxed);
        if !front {
            if let (Some((kind, text)), Some(t)) = (new.since(&old), self.toast.get()) {
                t.show(kind, text);
            }
        }
        if let Some(p) = new.screenshot.filter(|p| Some(p) != old.screenshot.as_ref()) {
            *self.news.hold() = Some((Instant::now(), "Capture d'écran enregistrée", p));
        }
        for (new, old, text) in [(new.clip, old.clip, "Clip gardé"), (new.recording, old.recording, "Vidéo enregistrée")] {
            if let Some(p) = new.filter(|p| Some(p) != old.as_ref()) {
                *self.news.hold() = Some((Instant::now(), text, p.clone()));
                let image = engine.last_image();
                if let Some(i) = image {
                    thumbs::save(&p, &i);
                }
            }
        }

        // Sous Wayland, une fenêtre cachée cesse seulement d'être redessinée : c'est ainsi qu'on le sait.
        let hidden = self.painted.hold().is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if s.preview && hidden {
            self.paused.store(true, Ordering::Relaxed);
            engine.send(Command::SetPreview(None));
        }
        tray.update(&s);
        // Recouverte par un jeu, la fenêtre ne dessine plus rien. Wayland s'en charge ; Windows, non.
        if !front && self.handle.hold().as_ref().is_some_and(system::covered) {
            return;
        }
        // À côté d'un jeu, rien ne presse : la fenêtre ne se redessine plus à chaque niveau de son.
        let pace = if front { Duration::from_millis(1) } else if s.preview { SLOW_PREVIEW } else { Duration::from_secs(1) };
        let wait = pace.saturating_sub(self.painted.hold().map_or(pace, |t| t.elapsed()));
        // Un délai nul ferait dessiner deux images par nouveauté : egui en ajoute une pour finir la mise en page.
        let wait = wait.max(Duration::from_millis(1));
        if let Some(c) = &*self.window.hold() {
            c.request_repaint_after(wait);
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
    let prefs = Prefs::load();
    let _ = shared.toast.set(toast::Toast::new(prefs.toast));
    if prefs.replay_at_start && engine.state().source.is_some() {
        engine.send(Command::SetReplay(true));
    }

    if !hidden || !has_tray {
        shared.wish(Wish::Show);
    }
    loop {
        let wish = {
            let mut w = shared.wish.hold();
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
        *shared.window.hold() = None;
        *shared.painted.hold() = None;
        *shared.handle.hold() = None;
        shared.front.store(false, Ordering::Relaxed);
        engine.send(Command::SetPreview(None));
        system::give_back_memory();
        if let Err(e) = r {
            crate::log!("la fenêtre n'a pas pu s'ouvrir : {e}");
            // Sans pilote OpenGL, rien ne peut se dessiner : le système affiche le message à notre place.
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Sillage")
                .set_description("La fenêtre n'a pas pu s'ouvrir : la carte graphique ne répond pas. Installez ou mettez à jour son pilote, puis relancez Sillage.")
                .show();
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
            .with_inner_size([1200.0, 780.0])
            .with_min_inner_size([900.0, 560.0]),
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
            *shared.window.hold() = Some(cc.egui_ctx.clone());
            *shared.handle.hold() = system::handle(cc);
            let (s, c) = (shared.clone(), cc.egui_ctx.clone());
            std::thread::spawn(move || {
                let _ = s.autostart.set(system::autostart());
                s.calm.store(system::calm(), Ordering::Relaxed);
                c.request_repaint();
            });
            let mut app = App::new(shared);
            app.capture.importer = cc.get_proc_address.as_ref().and_then(|load| gpu::Importer::new(&**load));
            Ok(Box::new(app))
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
    /// Depuis quand une autre fenêtre est devant.
    behind: Option<Instant>,
    last_frame: Option<Instant>,
    capture: capture::Capture,
    trail: trail::Trail,
    /// Derniers fichiers vus, et s'il y en a un que Vidéos n'a pas encore montré.
    new_seen: [Option<PathBuf>; 2],
    fresh: bool,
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
            behind: None,
            last_frame: None,
            capture: Default::default(),
            trail: Default::default(),
            new_seen: [state.last_clip.clone(), state.last_recording.clone()],
            fresh: false,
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
                let image = |s: &Settings| (s.mode, s.codec, s.quality, s.record_kbps, s.max_height, s.fps, s.qp, s.key_seconds);
                // L'image des derniers instants ne change pas en route : ils repartent de zéro.
                let restart = self.state.replay.is_some() && self.state.recording.is_none() && image(&self.draft) != image(&self.state.settings);
                if restart && ctx.input(|i| i.pointer.any_down()) {
                    return ctx.request_repaint_after(PAUSE);
                }
                if restart {
                    self.send(Command::SetReplay(false));
                }
                self.send(Command::SetSettings(self.draft.clone()));
                if restart {
                    self.send(Command::SetReplay(true));
                }
                (self.changed_at, self.sent_at) = (None, Some(Instant::now()));
            }
            Some(_) => ctx.request_repaint_after(PAUSE),
            None if self.sent_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) => self.draft = self.state.settings.clone(),
            None => ctx.request_repaint_after(Duration::from_secs(1)),
        }
    }

    /// Note si une autre fenêtre est passée devant.
    fn watch_front(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        // Le choix du bureau passe devant pendant qu'une capture démarre : ce n'est pas un départ.
        if focused || self.state.busy {
            self.behind = None;
        } else {
            self.behind.get_or_insert_with(Instant::now);
        }
        let front = self.behind.is_none_or(|t| t.elapsed() < GRACE);
        if front && !focused {
            ctx.request_repaint_after(GRACE);
        }
        self.shared.front.store(front, Ordering::Relaxed);
    }

    fn front(&self) -> bool {
        self.shared.front.load(Ordering::Relaxed)
    }

    /// Rend la place de « Vidéos », où se posent les clips.
    fn rail(&mut self, ui: &mut egui::Ui) -> egui::Rect {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.add_space(8.0);
        let slider = Slider::new(ui, "écran");
        let grow = self.trail.bump(ui.ctx());
        let mut places = vec![];
        for (tab, pic, name) in [(Tab::Capture, icon::CAPTURE, "Capture"), (Tab::Videos, icon::FILM, "Vidéos"), (Tab::Settings, icon::GEAR, "Réglages")] {
            let r = rail_button(ui, pic, name, self.tab == tab, if tab == Tab::Videos { grow } else { 1.0 });
            if r.clicked() {
                self.tab = tab;
            }
            places.push((tab, r.rect));
        }
        let place = |tab| places.iter().find(|p| p.0 == tab).map_or(egui::Rect::NOTHING, |p| p.1);
        slider.show(ui, ui.max_rect().min, place(self.tab), theme::CARD, theme::CONTROL);
        let home = place(Tab::Videos);
        let dot = lit(ui, egui::Id::unique("nouveau"), self.fresh);
        ui.painter().circle_filled(home.center_top() + egui::vec2(16.0, 12.0), 4.0 * dot, theme::ACCENT);
        // Ce qui tourne reste visible depuis tous les écrans.
        let mut running = vec![];
        if let Some(r) = &self.state.recording {
            let (pic, color, help) = if r.paused { (icon::PAUSE, theme::AMBER, "Enregistrement en pause") } else { (icon::RECORD, theme::RED_HOVER, "Enregistrement en cours") };
            running.push((pic, color, clock(r.seconds as u64), help));
        }
        if let Some(s) = &self.state.stream {
            running.push(match (s.status, s.since) {
                (StreamStatus::Live, Some(t)) => (icon::LIVE, theme::RED_HOVER, clock(t.elapsed().as_secs()), "En direct"),
                _ => (icon::LIVE, theme::AMBER, "…".into(), "Connexion en cours"),
            });
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            ui.add_space(8.0);
            for (pic, color, text, help) in running {
                ui.label(small(text).color(color)).on_hover_text(help);
                ui.label(title(pic).size(18.0).color(color)).on_hover_text(help);
                ui.add_space(8.0);
            }
        });
        home
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            if let Some(g) = &self.state.gpu {
                ui.label(small(&g.name));
            }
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
    fn ui(&mut self, ui: &mut egui::Ui, window: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(t) = self.last_frame {
            std::thread::sleep(FASTEST_FRAME.saturating_sub(t.elapsed()));
        }
        self.last_frame = Some(Instant::now());
        *self.shared.painted.hold() = self.last_frame;
        self.state = self.engine.state();
        self.watch_front(&ctx);
        let wish = *self.shared.wish.hold();
        match wish {
            Wish::Show => {
                *self.shared.wish.hold() = Wish::None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            // La demande reste en place : elle arrête aussi la boucle de `run`.
            Wish::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Wish::None => {}
        }
        // Derrière un jeu, rien ne bouge : chaque changement s'affiche d'un coup.
        motion::set_still(self.prefs.calm || self.shared.calm.load(Ordering::Relaxed) || !self.front());
        self.watch_new();
        self.ask_preview(&ctx);
        self.receive_preview(&ctx, window);
        let (settings, prefs) = (self.draft.clone(), self.prefs.clone());

        // Le lecteur ne tourne que sous les yeux : derrière un jeu ou un autre écran de Sillage, il se met en pause.
        if self.tab != Tab::Videos || !self.front() {
            self.videos.hush();
        }

        let bar = |m: i8| egui::Frame::new().fill(theme::BAR).inner_margin(egui::Margin::symmetric(m, 0));
        egui::Panel::bottom("état").exact_size(24.0).show_separator_line(false).frame(bar(16)).show(ui, |ui| self.status(ui));
        let home = egui::Panel::left("navigation").exact_size(80.0).resizable(false).show_separator_line(false).frame(bar(8)).show(ui, |ui| self.rail(ui)).inner;
        if let Some(a) = self.state.alert.clone() {
            let (i, c) = match a.level {
                Level::Warning => (icon::WARNING, theme::AMBER),
                Level::Error => (icon::WARNING, theme::RED_HOVER),
            };
            let closed = egui::Panel::top("alerte").frame(egui::Frame::new()).show(ui, |ui| banner(ui, i, c, &capitalize(&a.text))).inner;
            if closed {
                self.send(Command::DismissAlert);
            }
        }
        let come = motion::enter(&ctx, egui::Id::unique("écran").with(self.tab as u8), motion::STANDARD);
        ui.multiply_opacity(egui::lerp(0.4..=1.0, come));
        match self.tab {
            Tab::Capture => self.capture_tab(ui),
            Tab::Videos => self.videos_tab(ui),
            Tab::Settings => self.settings_tab(ui),
        }
        self.fly(&ctx, home);
        self.choices(&ctx);

        self.sync(&settings, &ctx);
        if self.prefs != prefs {
            self.prefs.save();
            if let Some(t) = self.shared.toast.get() {
                t.enable(self.prefs.toast);
            }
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

#[cfg(test)]
#[test]
fn a_player_is_told_what_a_key_did() {
    let base = Seen { scene: "Jeu".into(), ..Default::default() };
    let said = |new: &Seen, old: &Seen| new.since(old).map(|t| t.1);
    assert_eq!(said(&base, &base), None);
    let recording = Seen { marks: Some((0, false)), ..base.clone() };
    assert_eq!(said(&recording, &base).as_deref(), Some("Enregistrement lancé"));
    assert_eq!(said(&Seen { marks: Some((1, false)), ..base.clone() }, &recording).as_deref(), Some("Repère posé"));
    assert_eq!(said(&Seen { muted: true, ..recording.clone() }, &recording).as_deref(), Some("Micro coupé"));
    // Une panne passe avant tout le reste, et n'est dite qu'une fois.
    let broken = Seen { error: Some("le disque est plein".into()), recording: Some("a.mp4".into()), ..base.clone() };
    assert_eq!(said(&broken, &recording).as_deref(), Some("Le disque est plein."));
    assert_eq!(said(&broken, &broken), None);
}
