//! Lecteur de l'écran Vidéos : on regarde, on choisit un passage sur la frise, et on le garde ou on l'allège.

use super::motion;
use super::theme::{self, icon};
use super::widgets::*;
use super::{capitalize, system, App};
use crate::cut::Video;
use crate::engine::api::{Command, Thumbnail};
use crate::engine::play::{strip, Player, Status};
use crate::engine::share_video::{forecast, Plan};
use eframe::egui::{self, pos2, vec2, Align, Color32, Key, Layout, Rect, Sense, Stroke, StrokeKind, Ui};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// Limite d'envoi de Discord sans abonnement.
pub const DISCORD_MB: u32 = 10;
/// Vignettes de la frise.
const STILLS: usize = 14;
/// Passage le plus court, en secondes.
const SHORTEST: f32 = 0.5;

/// Prêt à dessiner, lu depuis un autre fil.
enum Loaded {
    Video(Box<Video>),
    Still(Thumbnail),
}

#[derive(Clone, Copy, PartialEq)]
enum Held {
    Start,
    End,
    Cursor,
}

/// Une vidéo ouverte dans la fenêtre.
pub struct Viewer {
    path: PathBuf,
    name: String,
    player: Player,
    status: Status,
    picture: Option<egui::TextureHandle>,
    loading: mpsc::Receiver<Loaded>,
    video: Option<Box<Video>>,
    stills: Vec<egui::TextureHandle>,
    /// Passage choisi, en secondes.
    keep: [f32; 2],
    held: Option<Held>,
    /// Endroit demandé, montré sans attendre le décodeur.
    asked: Option<f64>,
    /// Ce que donnerait la version légère, et le passage pour lequel on l'a calculé.
    forecast: Option<([f32; 2], Result<Plan, String>)>,
    /// Ouvert, ou sur le chemin du retour vers sa vignette.
    open: bool,
    grown: f32,
    /// Sa vignette, en attendant la première image.
    still: Option<egui::TextureHandle>,
    /// Volume remis en rouvrant le son.
    muted: Option<f32>,
}

fn color_image(t: &Thumbnail) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied([t.width as usize, t.height as usize], &t.rgba)
}

impl Viewer {
    pub fn open(ctx: &egui::Context, path: PathBuf, name: String, volume: f32, still: Option<egui::TextureHandle>) -> Viewer {
        let c = ctx.clone();
        // Plus grand que la fenêtre, le surplus serait décodé puis jeté.
        let wide = ctx.content_rect().width() * ctx.pixels_per_point() > 1500.0;
        let max = if wide { (1920, 1080) } else { (1280, 720) };
        let player = Player::open(&path, max, volume, move || c.request_repaint());
        let (tx, loading) = mpsc::channel();
        let (p, c) = (path.clone(), ctx.clone());
        std::thread::spawn(move || {
            let Ok(v) = Video::open(&p) else { return };
            let _ = tx.send(Loaded::Video(Box::new(v)));
            c.request_repaint();
            let r = strip(&p, STILLS, 64, |t| {
                let open = tx.send(Loaded::Still(t)).is_ok();
                c.request_repaint();
                open
            });
            if let Err(e) = r {
                crate::log!("vignettes de la frise : {e}");
            }
        });
        Viewer {
            path,
            name,
            player,
            status: Status::default(),
            picture: None,
            loading,
            video: None,
            stills: vec![],
            keep: [0.0, 0.0],
            held: None,
            asked: None,
            forecast: None,
            open: true,
            grown: 0.0,
            still,
            muted: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 0 : à la place de la vignette. 1 : toute la page.
    pub fn grow(&mut self, ctx: &egui::Context) -> f32 {
        self.grown = motion::glide_from(ctx, egui::Id::unique("lecteur").with(&self.path), self.grown, self.open as u8 as f32, motion::LARGE);
        self.grown
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let (status, image) = self.player.look();
        self.status = status;
        if let Some(t) = image {
            let i = color_image(&t);
            match &mut self.picture {
                Some(p) => p.set(i, egui::TextureOptions::LINEAR),
                None => self.picture = Some(ctx.load_texture("lecteur", i, egui::TextureOptions::LINEAR)),
            }
        }
        for l in self.loading.try_iter() {
            match l {
                Loaded::Video(v) => {
                    self.keep = [0.0, v.seconds as f32];
                    self.video = Some(v);
                }
                Loaded::Still(t) => self.stills.push(ctx.load_texture("frise", color_image(&t), egui::TextureOptions::LINEAR)),
            }
        }
        if self.asked.is_some_and(|t| (t - self.status.at).abs() < 0.001) {
            self.asked = None;
        }
    }

    fn length(&self) -> f32 {
        self.video.as_ref().map_or(0.0, |v| v.seconds as f32)
    }

    fn at(&self) -> f64 {
        self.asked.unwrap_or(self.status.at)
    }

    fn seek(&mut self, t: f64) {
        let t = t.clamp(0.0, self.length() as f64);
        self.asked = Some(t);
        self.player.seek(t);
    }

    /// Dans le passage choisi, la lecture s'arrête à sa fin. À la fin, elle reprend au début.
    fn toggle(&mut self) {
        if self.status.playing {
            return self.player.pause();
        }
        let (at, [start, end]) = (self.at() as f32, self.keep);
        let until = if at < end + 0.02 { end } else { self.length() };
        if at >= until - 0.05 {
            self.seek(if until == end { start } else { 0.0 } as f64);
        }
        self.player.play(until as f64);
    }

    /// Avance ou recule d'un nombre d'images.
    fn step(&mut self, by: isize) {
        let Some(v) = &self.video else { return };
        let now = v.shots.partition_point(|s| s.at <= self.at() + 0.0005) as isize - 1;
        let to = (now + by).clamp(0, v.shots.len() as isize - 1);
        let at = v.shots[to as usize].at;
        self.player.pause();
        self.seek(at);
    }

    fn set_edge(&mut self, edge: Held, t: f32) {
        match edge {
            Held::Start => self.keep[0] = t.min(self.keep[1] - SHORTEST).max(0.0),
            Held::End => self.keep[1] = t.max(self.keep[0] + SHORTEST).min(self.length()),
            Held::Cursor => {}
        }
        // Le passage doit pouvoir être plus court que cela dans une vidéo minuscule.
        self.keep[1] = self.keep[1].max(self.keep[0]);
    }

    fn keys(&mut self, ui: &Ui) -> bool {
        if ui.ctx().egui_wants_keyboard_input() {
            return false;
        }
        let pressed = |k| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        let shift = |k| ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, k));
        if pressed(Key::Space) {
            self.toggle();
        }
        for (key, way) in [(Key::ArrowLeft, -1), (Key::ArrowRight, 1)] {
            if shift(key) {
                self.seek(self.at() + way as f64);
            } else if pressed(key) {
                self.step(way);
            }
        }
        if pressed(Key::I) {
            self.set_edge(Held::Start, self.at() as f32);
        }
        if pressed(Key::O) {
            self.set_edge(Held::End, self.at() as f32);
        }
        pressed(Key::Escape)
    }

    /// `from` : la vignette d'où vient l'image, et où elle retourne.
    fn screen(&mut self, ui: &mut Ui, from: Option<Rect>) {
        let area = ui.max_rect();
        let p = ui.painter();
        p.rect_filled(area, 0, Color32::BLACK);
        let fit = |size: egui::Vec2, area: Rect| Rect::from_center_size(area.center(), size * (area.width() / size.x).min(area.height() / size.y));
        if let Some(t) = self.picture.as_ref().or(self.still.as_ref()) {
            let size = t.resolution_vec2();
            let mut p = p.clone();
            let mut from = from.map(|r| fit(size, r));
            match from {
                // C'est la même image d'un bout à l'autre : elle ne s'efface pas, et passe par-dessus la page.
                Some(_) => p.set_opacity(1.0),
                None => from = Some(fit(size, area.scale_from_center(0.9))),
            }
            if self.grown < 1.0 {
                p.set_clip_rect(ui.ctx().content_rect());
            }
            let place = motion::between(from.unwrap_or(area), fit(size, area), self.grown);
            super::trail::cover(&p, t, place, egui::lerp(12.0..=0.0, self.grown));
        }
        if self.grown < 1.0 {
            // Un clic pendant le voyage change d'avis.
            let r = ui.interact(area, ui.scope_id().with("voyage"), Sense::click());
            self.open |= r.clicked();
            return;
        }
        if let Some(e) = &self.status.error {
            let text = capitalize(e);
            ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_center_size(area.center(), vec2(420.0, 80.0))), |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(text);
                    ui.add_space(4.0);
                    if ui.button(with_icon(icon::FILM, "Ouvrir avec un autre lecteur")).clicked() {
                        system::open(&self.path);
                    }
                });
            });
            return;
        }
        if self.picture.is_none() {
            if self.still.is_none() {
                centered(p, area, "Ouverture…", theme::DIM);
            }
            return;
        }
        let r = ui.interact(area, ui.scope_id().with("image"), Sense::click());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Lire ou mettre en pause"));
        if r.clicked() {
            self.toggle();
        }
        if !self.status.playing && self.held.is_none() && r.hovered() {
            p.circle_filled(area.center(), 32.0, Color32::from_black_alpha(150));
            p.text(area.center(), egui::Align2::CENTER_CENTER, icon::PLAY, egui::FontId::new(28.0, theme::bold()), Color32::WHITE);
        }
    }

    fn controls(&mut self, ui: &mut Ui, volume: &mut f32) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if icon_button(ui, icon::LEFT, theme::TEXT, "Image précédente (flèche gauche)").clicked() {
                self.step(-1);
            }
            let (pic, help) = if self.status.playing { (icon::PAUSE, "Pause (espace)") } else { (icon::PLAY, "Lire (espace)") };
            if icon_button(ui, pic, Color32::WHITE, help).clicked() {
                self.toggle();
            }
            if icon_button(ui, icon::RIGHT, theme::TEXT, "Image suivante (flèche droite)").clicked() {
                self.step(1);
            }
            ui.add_space(8.0);
            ui.label(title(precise(self.at())));
            ui.label(dim(format!("/ {}", clock(self.length().round() as u64))));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().slider_width = 90.0;
                let slider = ui.add(egui::Slider::new(volume, 0.0..=1.0).show_value(false));
                slider.widget_info(|| egui::WidgetInfo::slider(true, *volume as f64, "Volume du lecteur"));
                let (pic, help) = if *volume > 0.0 { (icon::SOUND, "Couper le son du lecteur") } else { (icon::SOUND_OFF, "Remettre le son") };
                if icon_button(ui, pic, theme::DIM, help).clicked() {
                    if *volume > 0.0 {
                        self.muted = Some(std::mem::take(volume));
                    } else {
                        *volume = self.muted.take().unwrap_or(0.8);
                    }
                }
            });
        });
    }

    fn timeline(&mut self, ui: &mut Ui) {
        let (outer, r) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::click_and_drag());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, "Frise de la vidéo"));
        // De la place aux bords pour les poignées.
        let rect = outer.shrink2(vec2(8.0, 4.0));
        let length = self.length().max(0.001);
        let x = |t: f32| rect.left() + rect.width() * (t / length).clamp(0.0, 1.0);
        let time = |x: f32| ((x - rect.left()) / rect.width()).clamp(0.0, 1.0) * length;
        // La poignée la plus proche, sinon le curseur.
        let under = |px: f32| {
            let (a, b) = (px - x(self.keep[0]), px - x(self.keep[1]));
            match (a.abs() < 10.0 && a <= 5.0, b.abs() < 10.0 && b >= -5.0) {
                (true, _) => Held::Start,
                (_, true) => Held::End,
                _ => Held::Cursor,
            }
        };
        let hover = r.hover_pos().map(|p| under(p.x));
        if self.video.is_some() {
            if let Some(p) = r.interact_pointer_pos().filter(|_| r.is_pointer_button_down_on()) {
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
                let held = self.held.unwrap_or_else(|| under(origin.x));
                if self.held.is_none() {
                    self.player.pause();
                }
                self.held = Some(held);
                let t = time(p.x);
                self.set_edge(held, t);
                // L'image suit la main : on voit où commence et où finit le passage.
                let to = match held {
                    Held::Start => self.keep[0],
                    Held::End => self.keep[1],
                    Held::Cursor => t,
                } as f64;
                if (self.at() - to).abs() > 0.0005 {
                    self.seek(to);
                }
            } else {
                self.held = None;
            }
        }
        if matches!(self.held.or(hover), Some(Held::Start | Held::End)) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }

        let p = ui.painter_at(outer);
        p.rect_filled(rect, 4, theme::FIELD);
        let width = rect.width() / STILLS as f32;
        for (i, t) in self.stills.iter().enumerate() {
            let place = Rect::from_min_size(pos2(rect.left() + i as f32 * width, rect.top()), vec2(width, rect.height()));
            // Rogné pour remplir sa place, sans déformer.
            let (ours, theirs) = (place.aspect_ratio(), t.aspect_ratio());
            let part = if ours > theirs { vec2(1.0, theirs / ours) } else { vec2(ours / theirs, 1.0) };
            p.image(t.id(), place, Rect::from_center_size(pos2(0.5, 0.5), part), Color32::WHITE);
        }
        let [start, end] = self.keep.map(x);
        let shade = Color32::from_rgba_unmultiplied(0x08, 0x0a, 0x0d, 190);
        p.rect_filled(Rect::from_x_y_ranges(rect.left()..=start, rect.y_range()), 0, shade);
        p.rect_filled(Rect::from_x_y_ranges(end..=rect.right(), rect.y_range()), 0, shade);
        if self.video.is_some() {
            let kept = Rect::from_x_y_ranges(start..=end, rect.y_range());
            p.rect_stroke(kept, 0, Stroke::new(2.0, theme::ACCENT), StrokeKind::Inside);
            for (at, which) in [(start - 4.0, Held::Start), (end + 4.0, Held::End)] {
                let on = self.held.or(hover) == Some(which);
                let handle = Rect::from_center_size(pos2(at, rect.center().y), vec2(8.0, rect.height()));
                p.rect_filled(handle, 4, if on { Color32::WHITE } else { theme::ACCENT });
                p.rect_filled(Rect::from_center_size(handle.center(), vec2(2.0, 16.0)), 1, theme::BAR);
            }
            let at = x(self.at() as f32);
            p.rect_filled(Rect::from_center_size(pos2(at, outer.center().y), vec2(2.0, outer.height())), 1, Color32::WHITE);
        }
    }

    /// Ce que donnerait la version légère du passage choisi.
    fn plan(&mut self) -> Option<Result<Plan, String>> {
        let v = self.video.as_ref()?;
        if self.forecast.as_ref().is_none_or(|f| f.0 != self.keep) {
            // La même marge que l'export lui-même.
            let r = forecast(v, self.keep[0] as f64, self.keep[1] as f64, DISCORD_MB as f64 * 1e6 * 0.96);
            self.forecast = Some((self.keep, r));
        }
        self.forecast.as_ref().map(|f| f.1.clone())
    }
}

/// « 1:05,3 » : au dixième, pour choisir un passage.
fn precise(t: f64) -> String {
    let tenths = (t * 10.0 + 0.001).floor() as u64;
    format!("{},{}", clock(tenths / 10), tenths % 10)
}

/// Lit « 65 », « 1:05,3 » ou « 1:02:03 ».
fn parse_time(text: &str) -> Option<f64> {
    text.split(':').try_fold(0.0, |t, part| Some(t * 60.0 + part.trim().replace(',', ".").parse::<f64>().ok()?))
}

/// Champ de temps, montré et tapé comme « 1:05,3 ».
fn time_field(v: &mut f32) -> egui::DragValue<'_> {
    egui::DragValue::new(v).speed(0.05).custom_formatter(|n, _| precise(n)).custom_parser(parse_time)
}

impl super::videos::Videos {
    /// Met le lecteur en pause.
    pub fn hush(&mut self) {
        if let Some(v) = self.open.as_mut().filter(|v| v.status.playing) {
            v.player.pause();
            v.status.playing = false;
        }
    }
}

impl App {
    /// Avancement de la version légère, puis le fichier écrit.
    pub fn share_line(&mut self, ui: &mut Ui) {
        let share = self.state.share;
        let now = [self.state.last_share.clone(), self.state.last_export.clone()];
        for (i, (new, old)) in now.iter().zip(&self.videos.seen).enumerate() {
            if let Some(p) = new.as_ref().filter(|_| new != old) {
                self.videos.written = Some((i == 0, p.clone()));
            }
        }
        self.videos.seen = now;
        if share.is_none() && self.videos.written.is_none() {
            return;
        }
        let frame = egui::Frame::new().fill(theme::SIDE).inner_margin(egui::Margin::symmetric(16, 0));
        egui::Panel::top("version légère").exact_size(40.0).show_separator_line(false).frame(frame).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let light = share.is_some() || self.videos.written.as_ref().is_some_and(|w| w.0);
                ui.label(title(if light { icon::DISCORD } else { icon::CUT }).size(18.0).color(theme::ACCENT));
                if let Some(part) = share {
                    ui.label(format!("Version légère en cours, {:.0} %", part * 100.0));
                    ui.add(egui::ProgressBar::new(part).desired_height(6.0).desired_width(ui.available_width()).fill(theme::ACCENT));
                    return;
                }
                let Some((_, path)) = self.videos.written.clone() else { return };
                let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
                ui.label(title(format!("{}, {}", if light { "Prêt pour Discord" } else { "Passage gardé" }, tenths(bytes))));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icon::CLOSE, theme::DIM, "Fermer ce message").clicked() {
                        self.videos.written = None;
                    }
                    if ui.button(with_icon(icon::FOLDER, "Montrer dans le dossier")).clicked() {
                        system::reveal(&path);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(dim(file_name(&path))).truncate()));
                });
            });
        });
    }

    /// `t` : opacité de la page, autour de l'image.
    pub fn viewer(&mut self, ui: &mut Ui, t: f32) {
        // Rien ne doit atteindre la liste, encore visible dessous.
        ui.interact(ui.max_rect(), ui.scope_id().with("fond"), Sense::click_and_drag());
        ui.multiply_opacity(t);
        let Some(mut v) = self.videos.open.take() else { return };
        v.receive(ui.ctx());
        let mut close = v.open && v.keys(ui);
        let bar = egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(16, 0));
        egui::Panel::top("titre du lecteur").exact_size(48.0).show_separator_line(false).frame(bar).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                close |= ui.button(with_icon(icon::LEFT, "Vidéos")).on_hover_text("Revenir à la liste (Échap)").clicked();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icon::FOLDER, theme::DIM, "Montrer dans le dossier").clicked() {
                        system::reveal(&v.path);
                    }
                    if icon_button(ui, icon::FILM, theme::DIM, "Ouvrir avec un autre lecteur").clicked() {
                        v.player.pause();
                        system::open(&v.path);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(title(&v.name)).truncate());
                    });
                });
            });
        });
        let below = egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin { left: 16, right: 16, top: 8, bottom: 12 });
        egui::Panel::bottom("commandes du lecteur").show_separator_line(false).frame(below).show(ui, |ui| {
            let before = self.prefs.volume;
            v.controls(ui, &mut self.prefs.volume);
            if self.prefs.volume != before {
                v.player.set_volume(self.prefs.volume);
            }
            v.timeline(ui);
            ui.add_space(4.0);
            self.passage(ui, &mut v);
        });
        egui::CentralPanel::no_frame().show(ui, |ui| v.screen(ui, self.videos.place));
        if close {
            v.open = false;
            v.player.pause();
        }
        if v.open || v.grown > 0.0 {
            self.videos.open = Some(v);
        }
    }

    /// Le passage choisi, et ce qu'on peut en faire.
    fn passage(&mut self, ui: &mut Ui, v: &mut Viewer) {
        let ready = v.video.is_some();
        let whole = v.keep[0] <= 0.0 && v.keep[1] >= v.length();
        ui.horizontal(|ui| {
            ui.add_enabled_ui(ready, |ui| {
                let ([start, end], length) = (v.keep, v.length());
                let (mut from, mut to) = (start, end);
                ui.label("De");
                let a = ui.add(time_field(&mut from).range(0.0..=(end - SHORTEST).max(0.0))).on_hover_text("La touche I met le début ici");
                ui.label("à");
                let b = ui.add(time_field(&mut to).range((start + SHORTEST).min(length)..=length)).on_hover_text("La touche O met la fin ici");
                for (r, t, edge) in [(a, from, Held::Start), (b, to, Held::End)] {
                    if r.changed() {
                        v.set_edge(edge, t);
                        v.seek(t as f64);
                    }
                }
                ui.label(dim(if whole { "toute la vidéo".into() } else { format!("soit {} s", format!("{:.1}", end - start).replace('.', ",")) }));
                if !whole && ui.link("Tout reprendre").clicked() {
                    v.keep = [0.0, length];
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let plan = v.plan();
                let free = ready && self.state.share.is_none();
                let ok = free && matches!(plan, Some(Ok(_)));
                let light = ui.add_enabled_ui(ok, |ui| strong(ui, with_icon(icon::DISCORD, "Version pour Discord"), theme::KEEP, theme::KEEP_HOVER, vec2(184.0, 32.0))).inner;
                let light = match &plan {
                    Some(Err(e)) => light.on_disabled_hover_text(capitalize(e)),
                    _ => light.on_hover_text("Un nouveau fichier de moins de 10 Mo, à glisser dans Discord. L'original reste."),
                };
                if light.clicked() {
                    self.send(Command::Share { path: v.path.clone(), start: v.keep[0], end: v.keep[1], max_mb: DISCORD_MB });
                }
                let cut = ui.add_enabled_ui(ready && !whole && !self.state.exporting, |ui| wide(ui, with_icon(icon::CUT, "Garder ce passage"), vec2(160.0, 32.0))).inner;
                let cut = cut
                    .on_hover_text("Sans perte de qualité, dans un nouveau fichier. L'original reste. Le début peut reculer de 2 secondes au plus.")
                    .on_disabled_hover_text("Tirez une poignée bleue de la frise pour choisir un passage.");
                if cut.clicked() {
                    self.send(Command::Cut { path: v.path.clone(), start: v.keep[0], end: v.keep[1] });
                }
                match &plan {
                    Some(Ok(p)) => ui.label(small(format!("Moins de 10 Mo en {}p, {} images/s", p.height, p.fps))),
                    Some(Err(_)) => ui.label(small("Trop long pour 10 Mo").color(theme::AMBER)),
                    None => return,
                };
            });
        });
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Taille au dixième de Mo : à côté d'une limite de 10 Mo, l'arrondi compte.
fn tenths(bytes: u64) -> String {
    format!("{:.1} Mo", bytes as f64 / 1e6).replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_typed_times() {
        assert_eq!(parse_time("65"), Some(65.0));
        assert_eq!(parse_time("1:05,3"), Some(65.3));
        assert_eq!(parse_time("1:02:03"), Some(3723.0));
        assert_eq!(parse_time("bientôt"), None);
        assert_eq!(precise(65.3), "01:05,3");
        assert_eq!(parse_time(&precise(3723.4)), Some(3723.4));
    }
}
