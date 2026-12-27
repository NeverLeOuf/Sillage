//! Écran principal : l'aperçu, les derniers instants et les commandes.

use crate::hold::Hold;
use super::theme::{self, icon};
use super::widgets::*;
use super::{App, Tab};
use crate::bits::Codec;
use crate::engine::api::*;
use eframe::egui::{self, pos2, vec2, Align, Align2, Button, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Au-delà, une demande restée sans effet est considérée comme refusée.
const PATIENCE: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Capture {
    /// Ouvre les images restées sur la carte. `None` : elles passent par la mémoire.
    pub importer: Option<super::gpu::Importer>,
    texture: Option<egui::TextureHandle>,
    /// Ce qui est affiché, et sa taille.
    view: Option<(egui::TextureId, u32, u32)>,
    /// Dernière image reçue, sans la retenir : le moteur la réutilise.
    received: Weak<PreviewFrame>,
    /// L'image affichée est celle du direct, pas un souvenir.
    live: bool,
    /// Source pour laquelle l'aperçu a été demandé, et quand. `None` : à demander.
    asked: Option<Instant>,
    /// Images par seconde demandées.
    rate: Option<u32>,
    off_sent: Option<Instant>,
    search: String,
    stop_stream: Option<Instant>,
}

const MODES: [(Mode, &str, &str, &str); 3] = [
    (Mode::Competitive, icon::LIGHTNING, "Compétitif", "Le plus léger"),
    (Mode::Balanced, icon::SCALES, "Équilibré", "Recommandé"),
    (Mode::Quality, icon::CLAPPER, "Qualité", "Montage et YouTube"),
];

pub const QUALITIES: [(Quality, &str, &str); 5] = [
    (Quality::Low, "Légère", "Petits fichiers. Les scènes rapides perdent des détails."),
    (Quality::Medium, "Moyenne", "Bonne pour partager sans retoucher."),
    (Quality::High, "Haute", "Nette même dans l'action."),
    (Quality::VeryHigh, "Très haute", "Pour le montage. Les fichiers sont gros."),
    (Quality::Custom, "Débit fixe", "Vous choisissez le débit, et donc la taille des fichiers."),
];

pub fn codec_name(c: Codec) -> &'static str {
    match c {
        Codec::Av1 => "AV1",
        Codec::Hevc => "HEVC",
        Codec::H264 => "H.264",
    }
}

impl Capture {
    fn upload(&mut self, ctx: &egui::Context, image: &Thumbnail) {
        let size = [image.width as usize, image.height as usize];
        if image.rgba.len() != size[0] * size[1] * 4 {
            return;
        }
        // L'image est opaque : aucune conversion de transparence à faire.
        let pixels = egui::ColorImage::from_rgba_premultiplied(size, &image.rgba);
        let texture = match &mut self.texture {
            Some(t) => {
                t.set(pixels, egui::TextureOptions::LINEAR);
                t.id()
            }
            None => self.texture.insert(ctx.load_texture("aperçu", pixels, egui::TextureOptions::LINEAR)).id(),
        };
        self.view = Some((texture, image.width, image.height));
    }
}

impl App {
    /// Demande l'aperçu une seule fois : sous Linux, chaque essai peut ouvrir la fenêtre du bureau.
    pub fn ask_preview(&mut self, ctx: &egui::Context) {
        if self.shared.paused.swap(false, Ordering::Relaxed) {
            self.capture.asked = None;
        }
        let shown = self.prefs.preview && self.tab == Tab::Capture && self.state.source.is_some();
        // Fluide quand on le regarde. Derrière un jeu il ne coûte rien, sauf si on l'a voulu sur un second écran.
        let rate = match (shown, self.front()) {
            (false, _) => None,
            (true, true) => Some(30),
            (true, false) => self.prefs.second_screen.then_some(5),
        };
        if rate.is_some() {
            let new = self.capture.asked.is_none() && !self.state.busy;
            if new || self.state.preview && self.capture.rate != rate {
                self.capture.asked.get_or_insert_with(Instant::now);
                self.capture.rate = rate;
                self.send(Command::SetPreview(rate.map(|fps| Preview { fps, gpu: self.capture.importer.is_some() })));
            }
            return;
        }
        self.capture.asked = None;
        if self.state.preview && self.capture.off_sent.is_none_or(|t| t.elapsed() > PATIENCE) {
            self.capture.off_sent = Some(Instant::now());
            self.send(Command::SetPreview(None));
            ctx.request_repaint_after(PATIENCE);
        } else if !self.state.preview {
            self.capture.off_sent = None;
        }
    }

    /// Prend la dernière image du moteur, une seule fois, et la lui rend aussitôt.
    pub fn receive_preview(&mut self, ctx: &egui::Context, window: &mut eframe::Frame) {
        let c = &mut self.capture;
        let frame = if self.state.preview { self.engine.preview() } else { None };
        c.live = frame.is_some();
        if let Some(f) = frame.filter(|f| c.received.as_ptr() != Arc::as_ptr(f)) {
            c.received = Arc::downgrade(&f);
            match (&f.image, &mut c.importer) {
                (PreviewImage::Cpu(t), _) => c.upload(ctx, t),
                (PreviewImage::Gpu(shared), Some(i)) => match i.show(window, &f, shared) {
                    Ok(id) => c.view = Some((id, f.width, f.height)),
                    Err(e) => {
                        crate::log!("aperçu par la mémoire : {e}");
                        // Sans lui, la prochaine demande dira au moteur de passer par la mémoire.
                        (c.importer, c.rate) = (None, None);
                        ctx.request_repaint();
                    }
                },
                (PreviewImage::Gpu(_), None) => {}
            }
        }
        if c.view.is_none() {
            if let Some(t) = self.state.source.as_ref().and_then(|s| s.thumbnail.clone()) {
                c.upload(ctx, &t);
            }
        }
    }

    fn choose_source(&mut self, kind: SourceKind) {
        self.capture.asked = None;
        self.capture.view = None;
        self.send(Command::ChooseSource(kind));
    }

    pub fn capture_tab(&mut self, ui: &mut Ui) {
        let side = egui::Frame::new().fill(theme::SIDE).inner_margin(egui::Margin::same(0));
        egui::Panel::right("commandes").exact_size(308.0).resizable(false).frame(side).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 12)).show(ui, |ui| {
                    self.record_box(ui);
                    gap(ui);
                    self.stream_box(ui);
                    gap(ui);
                    self.sound_box(ui);
                    gap(ui);
                    self.layers_box(ui);
                });
            });
        });
        let tool = egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(12, 0));
        egui::Panel::top("source").exact_size(52.0).show_separator_line(false).frame(tool).show(ui, |ui| self.source_bar(ui));
        let strip = egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin { left: 12, right: 12, top: 8, bottom: 10 });
        egui::Panel::bottom("instants").exact_size(108.0).show_separator_line(false).frame(strip).show(ui, |ui| self.replay_box(ui));
        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(theme::BG)).show(ui, |ui| self.preview(ui));
    }

    fn source_name(&self) -> (&'static str, String) {
        match &self.state.source {
            None => (icon::GAME, "Choisir ce qu'il faut filmer".into()),
            Some(s) => {
                let (i, unnamed) = if s.kind == SourceKind::Screen { (icon::SCREEN, "Un écran") } else { (icon::WINDOW, "Une fenêtre") };
                (i, s.name.clone().unwrap_or_else(|| unnamed.into()))
            }
        }
    }

    fn source_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let (i, name) = self.source_name();
            // Le moteur garde la même source tant qu'une vidéo est en cours.
            ui.add_enabled_ui(!self.active() && !self.state.busy, |ui| {
                let text = format!("{}\u{2002}{}", with_icon(i, &name), icon::DOWN);
                let r = ui.menu_button(text, |ui| {
                    ui.set_min_width(240.0);
                    if ui.button(with_icon(icon::WINDOW, "Filmer une fenêtre…")).clicked() {
                        self.choose_source(SourceKind::Window);
                    }
                    if ui.button(with_icon(icon::SCREEN, "Filmer un écran…")).clicked() {
                        self.choose_source(SourceKind::Screen);
                    }
                });
                r.response.on_disabled_hover_text("Arrêtez l'enregistrement, les clips et le direct pour changer de source.");
            });
            ui.add_space(8.0);
            self.scene_tabs(ui);
            if self.state.busy {
                waiting(ui);
                let choosing = cfg!(not(windows)) && self.state.source.is_none();
                ui.label(dim(if choosing { "Choisissez dans la fenêtre du bureau…" } else { "Démarrage de la capture…" }));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (i, help) = if self.prefs.preview { (icon::EYE, "Masquer l'aperçu") } else { (icon::EYE_OFF, "Afficher l'aperçu") };
                if icon_button(ui, i, theme::TEXT, help).clicked() {
                    self.prefs.preview = !self.prefs.preview;
                }
                ui.add_enabled_ui(self.active() || self.state.preview, |ui| {
                    let help = with_key("Prendre une capture d'écran", self.state.key(Action::Screenshot));
                    if icon_button(ui, icon::PHOTO, theme::TEXT, &help).clicked() {
                        self.send(Command::Screenshot);
                    }
                });
            });
        });
    }

    fn preview(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap().shrink2(vec2(12.0, 0.0));
        let live = self.capture.live;
        // En veille, la dernière image vue reste, assombrie.
        let view = self.capture.view.filter(|_| self.prefs.preview && self.state.source.is_some());
        let ratio = view.map_or(16.0 / 9.0, |(_, w, h)| w as f32 / h.max(1) as f32);
        let size = if area.width() / area.height() > ratio { vec2(area.height() * ratio, area.height()) } else { vec2(area.width(), area.width() / ratio) };
        let rect = Rect::from_center_size(area.center(), size);
        ui.painter().rect_filled(area, 8, theme::FIELD);

        if let Some((id, ..)) = view {
            // Une image fixe est assombrie, pour ne pas passer pour le direct.
            let tint = if live { Color32::WHITE } else { Color32::from_gray(90) };
            egui::Image::new((id, rect.size())).corner_radius(8).tint(tint).paint_at(ui, rect);
        }
        if self.state.source.is_none() {
            return self.first_choice(ui, area);
        }
        if !self.prefs.preview {
            centered(ui.painter(), area, "Aperçu masqué", theme::DIM);
        } else if !live && !self.front() {
            centered(ui.painter(), rect, "Aperçu en veille : il ne prend rien au jeu.", theme::TEXT);
        } else if !live {
            let waiting = self.state.busy || self.capture.asked.is_none_or(|t| t.elapsed() < PATIENCE);
            if waiting {
                centered(ui.painter(), rect, "L'aperçu démarre…", theme::TEXT);
                ui.ctx().request_repaint_after(PATIENCE);
            } else {
                let button = Button::new("L'aperçu est arrêté. Relancer");
                if ui.put(Rect::from_center_size(rect.center(), vec2(230.0, 32.0)), button).clicked() {
                    self.capture.asked = None;
                }
            }
        }
        if live {
            self.edit_layers(ui, rect);
        }
        let (width, edge) = if self.state.recording.is_some() { (2.0, theme::RED) } else { (1.0, theme::LINE) };
        ui.painter().rect_stroke(area, 8, Stroke::new(width, edge), StrokeKind::Inside);
        self.news(ui, area);
    }

    /// Annonce le dernier fichier écrit, en bas de l'aperçu.
    fn news(&mut self, ui: &mut Ui, area: Rect) {
        const SHOWN: Duration = Duration::from_secs(6);
        let news = self.shared.news.hold().clone();
        let Some((_, text, path)) = news.filter(|n| n.0.elapsed() < SHOWN) else { return };
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let width = area.width().min(420.0) - 24.0;
        let place = Rect::from_min_size(area.left_bottom() + vec2(12.0, -52.0), vec2(width, 40.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(place), |ui| {
            egui::Frame::new().fill(theme::SIDE).stroke(Stroke::new(1.0, theme::EDGE)).corner_radius(theme::RADIUS).inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(title(text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.link("Ouvrir").clicked() {
                            super::system::open(&path);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(dim(path.file_stem().unwrap_or_default().to_string_lossy())).truncate());
                        });
                    });
                });
            });
        });
    }

    fn first_choice(&mut self, ui: &mut Ui, area: Rect) {
        ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_center_size(area.center(), vec2(460.0, 150.0))), |ui| {
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Que voulez-vous filmer ?").heading().size(20.0));
                ui.add_space(2.0);
                let info = self.state.modes.iter().find(|m| m.mode == self.draft.mode);
                ui.label(dim(match (&self.state.gpu, info) {
                    (Some(g), Some(m)) if g.problem.is_none() => format!("{} reconnue, réglages prêts en {}p.", g.name, m.height),
                    _ => "L'image apparaît ici avant d'enregistrer.".into(),
                }));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!self.state.busy, |ui| {
                        let size = vec2((ui.available_width() - ui.spacing().item_spacing.x) / 2.0, 42.0);
                        if strong(ui, with_icon(icon::WINDOW, "Mon jeu"), theme::KEEP, theme::KEEP_HOVER, size).clicked() {
                            self.choose_source(SourceKind::Window);
                        }
                        if ui.add(wide_button(with_icon(icon::SCREEN, "Tout l'écran"), size)).clicked() {
                            self.choose_source(SourceKind::Screen);
                        }
                    });
                });
            });
        });
    }

    fn replay_box(&mut self, ui: &mut Ui) {
        let total = self.draft.clip_seconds;
        let mut on = self.state.replay.is_some();
        let kept = self.state.replay.as_ref().map_or(0.0, |r| r.seconds);
        self.prefs.keep = self.prefs.keep.clamp(5, total);
        ui.horizontal(|ui| {
            ui.add_enabled_ui(self.state.source.is_some() && !self.state.busy, |ui| {
                if switch(ui, &mut on, "Derniers instants").changed() {
                    self.send(Command::SetReplay(on));
                }
            });
            ui.label(title("Derniers instants"));
            let text = match &self.state.replay {
                None => format!("Désactivés. Une fois activés, Sillage garde en mémoire les {} qui précèdent.", span(total)),
                Some(r) if kept + 1.0 < total as f32 => format!("{} sur {} ({} en mémoire)", span(kept as u32), span(total), size(r.bytes)),
                Some(r) => format!("{} en mémoire ({})", span(total), size(r.bytes)),
            };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if on {
                    let label = with_icon(icon::CLIP, &format!("Garder {}", span(self.prefs.keep)));
                    if strong(ui, label, theme::KEEP, theme::KEEP_HOVER, vec2(130.0, 28.0)).clicked() {
                        self.send(Command::SaveClip((self.prefs.keep < total).then_some(self.prefs.keep)));
                    }
                    if let Some(k) = self.state.key(Action::Clip) {
                        ui.label(small(k)).on_hover_text(format!("En jeu, cette touche garde tout : {}.", span(total)));
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(dim(text)).truncate()));
            });
        });
        self.timeline(ui, total, kept);
    }

    /// La frise : maintenant à droite, le passé à gauche. On y glisse le début du clip.
    fn timeline(&mut self, ui: &mut Ui, total: u32, kept: f32) {
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::click_and_drag());
        let band = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 16.0));
        let x = |ago: f32| band.right() - band.width() * (ago / total as f32).clamp(0.0, 1.0);
        let on = self.state.replay.is_some();
        if on {
            if let Some(p) = r.interact_pointer_pos() {
                let ago = ((band.right() - p.x) / band.width() * total as f32).round() as i64;
                self.prefs.keep = ago.clamp(5, total as i64) as u32;
            }
            r.clone().on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        }
        let p = ui.painter_at(rect.expand(1.0));
        p.rect_filled(band, 6, theme::FIELD);
        if on {
            let from = x(self.prefs.keep as f32);
            let waves = self.shared.waves.hold();
            p.rect_filled(Rect::from_x_y_ranges(from..=band.right(), band.y_range()), 6, theme::KEPT);
            // Un trait tous les 3 pixels : le plus fort des niveaux de cet intervalle.
            let n = (band.width() / 3.0) as usize;
            let per = total as f32 * 10.0 / n as f32;
            for i in 0..n {
                let (a, b) = ((i as f32 * per) as usize, ((i + 1) as f32 * per).ceil() as usize);
                if a as f32 / 10.0 > kept || a >= waves.levels.len() {
                    break;
                }
                let v = waves.levels.iter().rev().skip(a).take(b - a).fold(0.0f32, |m, v| m.max(*v));
                let px = band.right() - 1.5 - i as f32 * 3.0;
                let h = (v.sqrt() * band.height() * 0.42).max(1.0);
                let c = if px >= from { theme::ACCENT } else { theme::EDGE };
                p.line_segment([pos2(px, band.center().y - h), pos2(px, band.center().y + h)], Stroke::new(1.5, c));
            }
            for m in self.state.replay.iter().flat_map(|r| &r.marks) {
                p.line_segment([pos2(x(*m), band.top()), pos2(x(*m), band.bottom())], Stroke::new(1.5, theme::AMBER));
            }
            p.line_segment([pos2(from, band.top()), pos2(from, band.bottom())], Stroke::new(2.0, Color32::WHITE));
            p.rect_filled(Rect::from_center_size(pos2(from, band.center().y), vec2(7.0, 18.0)), 2, Color32::WHITE);
        }
        p.rect_stroke(band, 6, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
        let step = [5, 10, 15, 30, 60].into_iter().find(|s| total / s <= 8).unwrap_or(60);
        for t in (0..=total).step_by(step as usize) {
            let (align, text) = match t {
                0 => (Align2::RIGHT_BOTTOM, "maintenant".to_string()),
                t if t == total => (Align2::LEFT_BOTTOM, format!("-{}", span(t))),
                t => (Align2::CENTER_BOTTOM, format!("-{}", span(t))),
            };
            p.text(pos2(x(t as f32), rect.bottom()), align, text, FontId::proportional(11.0), if on { theme::DIM } else { theme::EDGE });
        }
    }

    fn record_box(&mut self, ui: &mut Ui) {
        let ready = self.state.source.is_some() && !self.state.busy;
        let wide = vec2(ui.available_width(), 44.0);
        let recording = self.state.recording.clone();
        ui.add_enabled_ui(ready || recording.is_some(), |ui| match &recording {
            None => {
                if strong(ui, with_icon(icon::RECORD, "Enregistrer"), theme::RED, theme::RED_HOVER, wide).clicked() {
                    self.send(Command::StartRecording);
                }
            }
            Some(r) => {
                ui.horizontal(|ui| {
                    let small = vec2(46.0, 44.0);
                    let text = with_icon(icon::STOP, &format!("Arrêter  {}", clock(r.seconds as u64)));
                    let main = vec2(ui.available_width() - 2.0 * (small.x + ui.spacing().item_spacing.x), 44.0);
                    if strong(ui, text, theme::CHOSEN, theme::EDGE, main).clicked() {
                        self.send(Command::StopRecording);
                    }
                    let (i, help) = if r.paused { (icon::RECORD, "Reprendre") } else { (icon::PAUSE, "Mettre en pause") };
                    let b = ui.add(wide_button(RichText::new(i).size(16.0).family(theme::bold()), small));
                    if b.on_hover_text(with_key(help, self.state.key(Action::Pause))).clicked() {
                        self.send(Command::Pause(!r.paused));
                    }
                    let b = ui.add(wide_button(RichText::new(icon::MARK).size(16.0), small));
                    if b.on_hover_text(with_key("Poser un repère", self.state.key(Action::Mark))).clicked() {
                        self.send(Command::Mark);
                    }
                });
            }
        });
        if let Some(r) = &recording {
            let name = r.path.file_stem().unwrap_or_default().to_string_lossy();
            let marks = match r.marks.len() {
                0 => String::new(),
                n => format!(", {n} repère{}", plural(n as u64)),
            };
            ui.label(small(format!("{name}, {}{marks}", size(r.bytes))));
        }
        ui.add_space(6.0);
        self.mode_box(ui);
    }

    /// Les réglages d'image, sans jargon. Le détail n'apparaît que si on le demande.
    pub fn mode_box(&mut self, ui: &mut Ui) {
        if let Some(problem) = self.state.gpu.as_ref().and_then(|g| g.problem.as_ref()) {
            ui.label(RichText::new(with_icon(icon::WARNING, problem)).color(theme::AMBER));
            return;
        }
        let d = &self.draft;
        let own = format!("{}, {}, {} images/s", codec_name(d.codec), d.max_height.map_or("taille de la source".into(), |h| format!("{h}p")), d.fps);
        if self.state.recording.is_some() {
            let name = MODES.iter().find(|m| m.0 == d.mode).map_or("Expert", |m| m.2);
            ui.label(small(format!("Mode {name}. Il se change à l'arrêt.")));
            return;
        }
        if self.state.modes.is_empty() {
            ui.label(small("Recherche de la carte graphique…"));
            return;
        }
        let mut chosen = None;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            for (mode, pic, name, tag) in MODES {
                let Some(i) = self.state.modes.iter().find(|i| i.mode == mode) else { continue };
                let detail = format!("{}p, {} images/s, environ {}/h", i.height, i.fps, size(i.mb_per_hour as u64 * 1_000_000));
                if choice_card(ui, d.mode == mode, pic, name, tag, &detail).clicked() {
                    chosen = Some(mode);
                }
            }
            if choice_card(ui, d.mode == Mode::Custom, icon::SLIDERS, "Expert", "", if d.mode == Mode::Custom { &own } else { "Pour tout régler soi-même" }).clicked() {
                chosen = Some(Mode::Custom);
            }
        });
        if let Some(m) = chosen.filter(|m| *m != self.draft.mode) {
            self.draft.mode = m;
            if m == Mode::Custom {
                // Partir de ce que le mode précédent avait choisi.
                let s = &self.state.settings;
                (self.draft.codec, self.draft.quality, self.draft.max_height, self.draft.fps) = (s.codec, s.quality, s.max_height, s.fps);
            }
        }
        if self.state.replay.is_some() {
            ui.label(small("Changer l'image vide les derniers instants."));
        }
        if self.draft.mode == Mode::Custom {
            ui.add_space(4.0);
            self.image_details(ui);
        }
    }

    fn image_details(&mut self, ui: &mut Ui) {
        {
            let line = |ui: &mut Ui, name: &str, add: &mut dyn FnMut(&mut Ui)| {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(vec2(72.0, 26.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_width(72.0);
                        ui.label(dim(name));
                    });
                    add(ui);
                });
            };
            let codecs = self.state.gpu.as_ref().map_or(vec![], |g| g.codecs.clone());
            let d = &mut self.draft;
            line(ui, "Qualité", &mut |ui| {
                let name = QUALITIES.iter().find(|q| q.0 == d.quality).map_or("", |q| q.1);
                select(ui, "qualité", ui.available_width(), name, |ui| {
                    for (q, name, help) in QUALITIES {
                        ui.selectable_value(&mut d.quality, q, name).on_hover_text(help);
                    }
                });
            });
            if d.quality == Quality::Custom {
                line(ui, "Débit", &mut |ui| rate(ui, &mut d.record_kbps));
            }
            line(ui, "Définition", &mut |ui| {
                select(ui, "définition", ui.available_width(), height_name(d.max_height), |ui| {
                    for h in HEIGHTS {
                        ui.selectable_value(&mut d.max_height, h, height_name(h));
                    }
                });
            });
            // Un format que la carte ne sait pas écrire n'est pas un choix.
            let codecs: Vec<_> = Codec::ALL.into_iter().filter(|c| codecs.contains(c) || *c == d.codec).map(|c| (c, codec_name(c))).collect();
            line(ui, "Format", &mut |ui| {
                segments(ui, &mut d.codec, &codecs);
            });
            line(ui, "Images/s", &mut |ui| {
                select(ui, "cadence", ui.available_width(), d.fps.to_string(), |ui| {
                    for f in [30, 60, 90, 120, 144, 165, 240] {
                        ui.selectable_value(&mut d.fps, f, f.to_string());
                    }
                });
            });
            if d.quality != Quality::Custom {
                line(ui, "QP", &mut |ui| {
                    let mut own = d.qp.is_some();
                    if switch(ui, &mut own, "Choisir le QP").on_hover_text("Finesse de l'image. Plus bas : plus net, et des fichiers plus gros. Éteint : selon la qualité choisie.").changed() {
                        d.qp = own.then_some(21);
                    }
                    match &mut d.qp {
                        Some(q) => drop(ui.add(egui::DragValue::new(q).range(0..=51))),
                        None => drop(ui.label(small("Selon la qualité"))),
                    }
                });
            }
            line(ui, "Image clé", &mut |ui| {
                let mut own = d.key_seconds.is_some();
                if switch(ui, &mut own, "Choisir l'intervalle").on_hover_text("Temps entre deux images complètes (GOP). Court : coupe plus précise, fichiers plus gros.").changed() {
                    d.key_seconds = own.then_some(2);
                }
                match &mut d.key_seconds {
                    Some(k) => drop(ui.add(egui::DragValue::new(k).range(1..=10).suffix(" s"))),
                    None => drop(ui.label(small("Automatique"))),
                }
            });
        }
    }

    fn stream_box(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(title("Direct"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.link("Régler").clicked() {
                    self.open_stream_settings();
                }
            });
        });
        let wide = vec2(ui.available_width(), 32.0);
        if let Some(s) = self.state.stream.clone() {
            let (color, text) = match s.status {
                StreamStatus::Live => (theme::GREEN, format!("En direct, {}", mbps(s.kbps))),
                StreamStatus::Connecting => (theme::AMBER, "Connexion en cours".into()),
                StreamStatus::Reconnecting => (theme::AMBER, "Coupure, nouvelle tentative".into()),
            };
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(8.0, 20.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, color);
                ui.label(text);
            });
            // Un clic malheureux ne doit pas couper le direct.
            let sure = self.capture.stop_stream.is_some_and(|t| t.elapsed() < Duration::from_secs(4));
            if sure {
                if strong(ui, "Confirmer l'arrêt du direct", theme::RED, theme::RED_HOVER, wide).clicked() {
                    self.capture.stop_stream = None;
                    self.send(Command::StopStream);
                }
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            } else if ui.add(wide_button("Arrêter le direct", wide)).clicked() {
                self.capture.stop_stream = Some(Instant::now());
            }
            return;
        }
        let service = service_name(self.draft.service);
        let missing = if self.draft.stream_key.is_empty() {
            Some(("la clé", format!("Relier {service}")))
        } else if needs_url(self.draft.service) && self.draft.stream_url.trim().is_empty() {
            Some(("l'adresse", format!("Relier {service}")))
        } else {
            None
        };
        if let Some((what, add)) = missing {
            if ui.add(wide_button(add, wide)).clicked() {
                self.open_stream_settings();
            }
            ui.label(small(format!("Il manque {what} de {service}. À faire une seule fois.")));
            return;
        }
        ui.add_enabled_ui(self.state.source.is_some() && !self.state.busy, |ui| {
            if ui.add(wide_button(with_icon(icon::LIVE, &format!("Passer en direct sur {service}")), wide)).clicked() {
                self.capture.stop_stream = None;
                self.send(Command::StartStream);
            }
        });
        if let Some(p) = &self.state.stream_plan {
            ui.label(small(plan_text(p)));
        }
        if self.draft.stream_auto && self.state.upload.is_none() && ui.link(RichText::new("Adapter à ma connexion").small()).clicked() {
            self.open_stream_settings();
        }
    }

    fn open_stream_settings(&mut self) {
        self.tab = Tab::Settings;
        self.settings.section = super::settings::Section::Stream;
    }

    /// Nom de l'application vocale, tel qu'on l'écrirait.
    fn voice_name(&self) -> Option<String> {
        let app = self.draft.voice_app.as_ref().or(self.state.voice_found.as_ref())?;
        let app = app.strip_suffix(".exe").unwrap_or(app);
        let mut c = app.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect())
    }

    pub fn sound_box(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(title("Son"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, help) = if self.draft.separate_tracks {
                    ("Pistes séparées", "Le fichier contient le mélange, puis chaque source sur sa propre piste. Au montage, on peut retirer Discord sans toucher au jeu.")
                } else {
                    ("Une seule piste", "Tout est mélangé. Les pistes séparées s'activent dans Réglages, Son.")
                };
                ui.label(small(text)).on_hover_text(help);
            });
        });
        let voice = self.voice_name();
        let running = self.active() || self.state.preview;
        let voice_help = match &voice {
            Some(v) => format!("{v} a sa propre piste, séparée du jeu."),
            None => "Discord, TeamSpeak ou Mumble y vont tout seuls dès qu'on les entend.".into(),
        };
        let voice = voice.unwrap_or_else(|| "Discord et vocal".into());
        for (t, name, on_icon, off_icon, help) in [
            (Track::Game, "Jeu et PC", icon::SOUND, icon::SOUND_OFF, "Tout ce que joue le PC, sauf les applications vocales."),
            (Track::Mic, "Micro", icon::MIC, icon::MIC_OFF, "Il se choisit dans Réglages, Son."),
            (Track::Voice, voice.as_str(), icon::VOICE, icon::SOUND_OFF, voice_help.as_str()),
        ] {
            let muted = t == Track::Mic && self.state.mic_muted;
            let a = &mut self.draft.audio[t as usize];
            let level = self.state.levels[t as usize];
            let on = a.enabled && !muted;
            let mut unmute = None;
            ui.horizontal(|ui| {
                let (i, c) = if on { (on_icon, theme::TEXT) } else { (off_icon, theme::RED_HOVER) };
                let act = format!("{} : {name}", if on { "Couper" } else { "Remettre" });
                let key = if t == Track::Mic { self.state.keys.get(&Action::MuteMic).map(String::as_str) } else { None };
                if icon_button(ui, i, c, &with_key(&act, key)).clicked() {
                    // Le micro se coupe aussi par une touche : c'est le moteur qui sait s'il est coupé.
                    if t == Track::Mic && a.enabled {
                        unmute = Some(!muted);
                    } else {
                        a.enabled = !a.enabled;
                    }
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.horizontal(|ui| {
                        ui.set_height(18.0);
                        ui.label(name).on_hover_text(help);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !on {
                                ui.label(small("Coupé").color(theme::RED_HOVER));
                            } else if a.volume != 1.0 {
                                ui.label(small(format!("{:.0} %", a.volume * 100.0)));
                            }
                        });
                    });
                    fader(ui, &mut a.volume, level, on, name).on_hover_text("Volume. Double-clic : revenir au niveau d'origine.");
                });
            });
            if let Some(m) = unmute {
                self.send(Command::MuteMic(m));
            }
            if t == Track::Mic && on && self.draft.push_to_talk {
                match self.state.key(Action::Talk) {
                    Some(k) => ui.label(small(format!("Maintenez {k} pour parler."))),
                    None => ui.label(small("Aucune touche pour parler : choisissez-la dans Réglages, Touches.").color(theme::AMBER)),
                };
            }
        }
        if !running {
            ui.label(small("Les niveaux s'affichent pendant l'aperçu ou l'enregistrement."));
        }
    }

    /// Liste des fenêtres ou des écrans, sous Windows. Sous Linux, le bureau montre la sienne.
    pub fn choices(&mut self, ctx: &egui::Context) {
        let Some(list) = self.state.choices.clone() else {
            self.capture.search.clear();
            return;
        };
        let mut chosen = None;
        let modal = dialog(egui::Id::unique("choix")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new("Que voulez-vous filmer ?").heading());
            let search = egui::TextEdit::singleline(&mut self.capture.search).hint_text("Rechercher").desired_width(f32::INFINITY);
            ui.add(search).request_focus();
            let words = self.capture.search.to_lowercase();
            let found: Vec<_> = list.iter().filter(|c| format!("{} {}", c.title, c.app).to_lowercase().contains(&words)).collect();
            egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for c in &found {
                    let i = if c.app.is_empty() { icon::SCREEN } else { icon::WINDOW };
                    let b = Button::new((with_icon(i, &c.title), egui::Atom::grow(), small(&c.app)));
                    if ui.add(b.truncate().frame_when_inactive(false).min_size(vec2(ui.available_width(), 34.0))).clicked() {
                        chosen = Some(c.id);
                    }
                }
                if found.is_empty() {
                    ui.label(dim("Aucune fenêtre ne correspond. Le jeu doit être ouvert et non réduit."));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.button("Annuler").clicked()).inner
        });
        if chosen.is_some() || modal.inner || modal.should_close() {
            if chosen.is_some() {
                self.capture.asked = None;
            }
            self.send(Command::Choose(chosen));
        }
    }
}

fn mbps(kbps: u32) -> String {
    format!("{} Mb/s", format!("{:.1}", kbps as f32 / 1000.0).trim_end_matches(".0").replace('.', ","))
}

/// « 1080p, 60 images/s, 6 Mb/s ».
pub fn plan_text(p: &StreamPlan) -> String {
    format!("{}p, {} images/s, {}", p.height, p.fps, mbps(p.kbps))
}

/// Une aide suivie de sa touche, si elle en a une.
fn with_key(text: &str, key: Option<&str>) -> String {
    key.map_or(text.into(), |k| format!("{text} ({k})"))
}

pub const HEIGHTS: [Option<u32>; 4] = [None, Some(1440), Some(1080), Some(720)];

pub fn height_name(h: Option<u32>) -> String {
    h.map_or("Celle de la source".into(), |h| format!("{h}p au plus"))
}

/// Débit d'enregistrement, montré en Mb/s.
pub fn rate(ui: &mut Ui, kbps: &mut u32) {
    let mut mbps = *kbps as f64 / 1000.0;
    if ui.add(egui::DragValue::new(&mut mbps).range(2.0..=200.0).speed(0.5).max_decimals(1).suffix(" Mb/s")).changed() {
        *kbps = (mbps * 1000.0).round() as u32;
    }
    ui.label(small(format!("{} par heure", size(*kbps as u64 * 450_000))));
}

pub fn needs_url(s: Service) -> bool {
    matches!(s, Service::Kick | Service::Custom)
}

pub fn service_name(s: Service) -> &'static str {
    match s {
        Service::Twitch => "Twitch",
        Service::YouTube => "YouTube",
        Service::Kick => "Kick",
        Service::Custom => "votre serveur",
    }
}

fn gap(ui: &mut Ui) {
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(4.0);
}
