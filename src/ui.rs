//! Fenêtre de Sillage. Les actions tournent sur un autre fil et écrivent leurs lignes ici.

use crate::bits::Codec;
use crate::common::{Options, Quality};
use crate::linux::{diagnostic, free_record, measure, videos, RIVALS};
use crate::log;
use eframe::egui;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(PartialEq, Debug)]
pub enum Wait {
    Clicked,
    /// La condition surveillée est devenue fausse.
    Stopped,
}

struct Question {
    text: String,
    button: String,
    timer: Option<Instant>,
}

#[derive(Default)]
struct State {
    text: String,
    question: Option<Question>,
    copy: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    answered: Condvar,
    ctx: egui::Context,
}

static UI: OnceLock<Shared> = OnceLock::new();

fn edit(f: impl FnOnce(&mut State)) {
    if let Some(ui) = UI.get() {
        f(&mut ui.state.lock().unwrap());
        ui.ctx.request_repaint();
    }
}

pub fn push(line: &str) {
    edit(|s| {
        s.text.push_str(line);
        s.text.push('\n');
    });
}

/// Propose un bouton « Copier » pour cette ligne.
pub fn offer_copy(line: &str) {
    edit(|s| s.copy = Some(line.into()));
}

/// Attend un clic, ou Entrée dans un terminal. `ok` est vérifié deux fois par seconde.
pub fn wait_button(text: &str, button: &str, timer: bool, mut ok: impl FnMut() -> bool) -> Wait {
    let Some(ui) = UI.get() else {
        crate::common::ask(&format!("{text}\nEntrée : {}. ", button.to_lowercase()));
        return Wait::Clicked;
    };
    edit(|s| s.question = Some(Question { text: text.into(), button: button.into(), timer: timer.then(Instant::now) }));
    let mut s = ui.state.lock().unwrap();
    loop {
        if s.question.is_none() {
            return Wait::Clicked;
        }
        s = ui.answered.wait_timeout(s, Duration::from_millis(500)).unwrap().0;
        if s.question.is_some() && !ok() {
            s.question = None;
            ui.ctx.request_repaint();
            return Wait::Stopped;
        }
    }
}

fn answer() {
    edit(|s| s.question = None);
    if let Some(ui) = UI.get() {
        ui.answered.notify_all();
    }
}

struct App {
    options: Options,
    work: Option<JoinHandle<()>>,
}

impl App {
    fn start(&mut self, f: impl FnOnce(&Options) -> Result<(), String> + Send + 'static) {
        let o = Options { ..self.options };
        edit(|s| s.copy = None);
        self.work = Some(std::thread::spawn(move || {
            if let Err(e) = f(&o) {
                log!("ÉCHEC : {e}");
            }
            edit(|_| {});
        }));
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.options;
        let before = (o.codec, o.quality, o.fps);
        ui.horizontal_wrapped(|ui| {
            ui.label("Qualité");
            for (q, name) in [(Quality::Low, "Faible"), (Quality::Medium, "Moyen"), (Quality::High, "Élevé (recommandé)"), (Quality::VeryHigh, "Très élevé")] {
                ui.selectable_value(&mut o.quality, q, name);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Encodeur");
            for (c, name) in [(Codec::Av1, "AV1 (recommandé)"), (Codec::Hevc, "HEVC"), (Codec::H264, "H.264")] {
                ui.selectable_value(&mut o.codec, c, name);
            }
            ui.separator();
            ui.label("Images par seconde");
            for f in [60, 120] {
                ui.selectable_value(&mut o.fps, f, f.to_string());
            }
        });
        if before != (o.codec, o.quality, o.fps) {
            o.save();
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if self.work.as_ref().is_some_and(|w| w.is_finished()) {
            self.work = None;
        }
        let busy = self.work.is_some();
        let Some(shared) = UI.get() else { return };
        let (text, question, copy) = {
            let s = shared.state.lock().unwrap();
            let q = s.question.as_ref().map(|q| (q.text.clone(), q.button.clone(), q.timer));
            (s.text.clone(), q, s.copy.clone())
        };
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Sillage");
            ui.label("Version d'essai : cartes AMD, sans le son.");
            ui.add_space(6.0);
            ui.add_enabled_ui(!busy, |ui| self.settings(ui));
            ui.add_space(6.0);
            let big = |t: &str| egui::Button::new(egui::RichText::new(t).size(16.0)).min_size(egui::vec2(0.0, 34.0));
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.add(big("1. Tester mon PC")).clicked() {
                        self.start(diagnostic);
                    }
                    if ui.add(big("2. Enregistrer")).clicked() {
                        self.start(free_record);
                    }
                    if ui.add(big("3. Mesurer la perte de FPS")).clicked() {
                        self.start(|o| measure(o, None));
                    }
                    ui.menu_button("Comparer à…", |ui| {
                        for name in RIVALS {
                            if ui.button(name).clicked() {
                                self.start(move |o| measure(o, Some(name)));
                                ui.close();
                            }
                        }
                    });
                });
            });
            ui.separator();
            if let Some((text, button, timer)) = question {
                ui.label(egui::RichText::new(text).strong());
                ui.horizontal(|ui| {
                    if ui.add(big(&button)).clicked() {
                        answer();
                    }
                    if let Some(t) = timer {
                        let s = t.elapsed().as_secs();
                        ui.label(egui::RichText::new(format!("{:02}:{:02}", s / 60, s % 60)).size(18.0));
                    }
                });
            } else if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("En cours…");
                });
            }
            ui.horizontal(|ui| {
                if let Some(line) = copy {
                    if ui.button("Copier la ligne pour Steam").clicked() {
                        ui.ctx().copy_text(line);
                    }
                }
                if ui.add_enabled(!text.is_empty(), egui::Button::new("Copier le résultat")).clicked() {
                    ui.ctx().copy_text(text.clone());
                }
                if ui.button("Ouvrir les vidéos").clicked() {
                    let d = videos();
                    let _ = std::fs::create_dir_all(&d);
                    let _ = std::process::Command::new("xdg-open").arg(d).spawn();
                }
            });
            egui::ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                let shown = if text.is_empty() { "Commencez par « Tester mon PC » : 30 secondes, sans jeu." } else { &text };
                ui.add(egui::Label::new(egui::RichText::new(shown).monospace()).selectable(true).wrap());
            });
        });
        if busy {
            // Deux fois par seconde suffit : la fenêtre ne doit rien coûter au jeu.
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }

    /// Fermer la fenêtre arrête l'enregistrement proprement, sans perdre la vidéo.
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        answer();
        let limit = Instant::now() + Duration::from_secs(12);
        while self.work.as_ref().is_some_and(|w| !w.is_finished()) && Instant::now() < limit {
            answer();
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

pub fn run() -> Result<(), String> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../appimage/sillage.png")).map_err(|e| e.to_string())?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([820.0, 560.0]).with_app_id("sillage").with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("Sillage", options, Box::new(|cc| {
        let _ = UI.set(Shared { state: Mutex::default(), answered: Condvar::new(), ctx: cc.egui_ctx.clone() });
        Ok(Box::new(App { options: Options::load(), work: None }))
    }))
    .map_err(|e| e.to_string())
}
