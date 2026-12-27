//! Le sillage : les derniers instants de la partie, en images. On y choisit un passage, et il part vers Vidéos.

use super::motion::{self, between, part};
use super::theme::{self, icon};
use super::widgets::*;
use super::{App, Tab};
use crate::engine::api::*;
use crate::engine::play::Glimpses;
use crate::hold::Hold;
use eframe::egui::epaint::RectShape;
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, FontId, Id, Layout, Painter, Rect, Sense, Stroke, StrokeKind, TextureHandle, Ui};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Images visibles à la fois quand la frise est pleine.
const STILLS: u32 = 8;

#[derive(Default)]
pub struct Trail {
    /// De la plus ancienne à la plus récente, avec le moment où elles ont été filmées.
    stills: VecDeque<(Instant, TextureHandle)>,
    /// Relit les images en mémoire, pour cette durée de frise.
    eye: Option<(u32, Glimpses)>,
    asked: Option<Instant>,
    flight: Option<Flight>,
    count: u32,
    landed: Option<Instant>,
    kept: f32,
}

/// Un passage gardé, en route vers Vidéos.
struct Flight {
    id: Id,
    from: Rect,
    /// Images et leur place dans le passage, de 0 à 1.
    tiles: Vec<([f32; 2], TextureHandle)>,
    asked: Instant,
    last: Option<PathBuf>,
}

/// Une image rognée pour remplir sa place, sans être déformée.
pub fn cover(p: &Painter, t: &TextureHandle, place: Rect, radius: impl Into<egui::CornerRadius>) {
    let (ours, theirs) = (place.aspect_ratio(), t.aspect_ratio());
    let seen = if ours > theirs { vec2(1.0, theirs / ours) } else { vec2(ours / theirs, 1.0) };
    p.add(RectShape::filled(place, radius, Color32::WHITE).with_texture(t.id(), Rect::from_center_size(pos2(0.5, 0.5), seen)));
}

impl Trail {
    fn look(&mut self, engine: &crate::engine::Engine, ctx: &egui::Context, total: u32, front: bool) {
        if self.eye.as_ref().is_none_or(|e| e.0 != total) {
            let c = ctx.clone();
            let step = Duration::from_secs_f32(total as f32 / STILLS as f32);
            self.eye = Some((total, engine.glimpses(step, move || c.request_repaint())));
            self.stills.clear();
        }
        let Some((_, eye)) = &self.eye else { return };
        // Derrière un jeu, rien n'est relu : tout l'est au retour.
        if front && self.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            self.asked = Some(Instant::now());
            let _ = eye.ask.send(());
        }
        for g in eye.out.try_iter() {
            let image = egui::ColorImage::from_rgba_premultiplied([g.image.width as usize, g.image.height as usize], &g.image.rgba);
            self.stills.push_back((g.taken, ctx.load_texture("sillage", image, egui::TextureOptions::LINEAR)));
        }
        // La plus ancienne sert encore tant que la suivante n'est pas arrivée au bord.
        while self.stills.get(1).is_some_and(|s| s.0.elapsed().as_secs_f32() > total as f32) {
            self.stills.pop_front();
        }
    }

    /// Agrandissement de « Vidéos » quand un clip s'y pose.
    pub fn bump(&mut self, ctx: &egui::Context) -> f32 {
        let t = self.landed.map_or(1.0, |t| t.elapsed().as_secs_f32() / motion::STANDARD);
        if t >= 1.0 {
            self.landed = None;
            return 1.0;
        }
        ctx.request_repaint();
        1.0 + 0.15 * (t * std::f32::consts::PI).sin()
    }
}

impl App {
    pub fn trail(&mut self, ui: &mut Ui) {
        let total = self.draft.clip_seconds;
        let mut on = self.state.replay.is_some();
        let kept = self.state.replay.as_ref().map_or(0.0, |r| r.seconds);
        self.prefs.keep = self.prefs.keep.clamp(5, total);
        // La mémoire est repartie de zéro : ses anciennes images aussi.
        if kept < std::mem::replace(&mut self.trail.kept, kept) - 5.0 {
            self.trail.eye = None;
        }
        if on {
            self.trail.look(&self.engine, ui.ctx(), total, self.front());
        } else {
            (self.trail.eye, self.trail.asked) = (None, None);
            self.trail.stills.clear();
        }
        let ready = self.state.source.is_some() && !self.state.busy;
        let mut keep = false;
        ui.horizontal(|ui| {
            ui.set_height(32.0);
            ui.add_enabled_ui(ready, |ui| {
                if switch(ui, &mut on, "Derniers instants").changed() {
                    self.send(Command::SetReplay(on));
                }
            });
            ui.label(title("Derniers instants"));
            let text = match &self.state.replay {
                None => String::new(),
                Some(r) if kept + 1.0 < total as f32 => format!("{} sur {}, {} en mémoire", span(kept as u32), span(total), size(r.bytes)),
                Some(r) => format!("{}, {} en mémoire", span(total), size(r.bytes)),
            };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let shown = motion::glide(ui.ctx(), Id::unique("garder"), on as u8 as f32, motion::STANDARD);
                if shown > 0.0 {
                    ui.scope(|ui| {
                        ui.multiply_opacity(shown);
                        let label = with_icon(icon::CLIP, &format!("Garder {}", span(self.prefs.keep)));
                        keep = strong(ui, label, theme::KEEP, theme::KEEP_HOVER, vec2(144.0, 32.0)).clicked() && on;
                        if let Some(k) = self.state.key(Action::Clip) {
                            ui.label(small(k)).on_hover_text(format!("En jeu, cette touche garde tout : {}.", span(total)));
                        }
                    });
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(small(text)).truncate()));
            });
        });
        let chosen = self.band(ui, total, kept, ready);
        if keep && self.trail.flight.is_none() {
            self.send(Command::SaveClip((self.prefs.keep < total).then_some(self.prefs.keep)));
            self.trail.count += 1;
            // Le passage peut être plus long que ce qui est déjà en mémoire.
            let from = Rect::from_min_max(pos2(chosen.0.left().max(chosen.1), chosen.0.top()), chosen.0.max);
            let place = |x: f32| ((x - from.left()) / from.width().max(1.0)).clamp(0.0, 1.0);
            let tiles = self.trail.tiles(total, chosen.2).map(|(a, b, t)| ([place(a), place(b)], t.clone())).filter(|t| t.0[1] > t.0[0]).collect();
            self.trail.flight = Some(Flight { id: Id::unique("envol").with(self.trail.count), from, tiles, asked: Instant::now(), last: self.state.last_clip.clone() });
        }
    }

    /// Maintenant à droite, le passé à gauche. Rend le passage choisi, le début de la mémoire et toute la bande.
    fn band(&mut self, ui: &mut Ui, total: u32, kept: f32, ready: bool) -> (Rect, f32, Rect) {
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 88.0), Sense::click_and_drag());
        let band = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 16.0));
        let x = |ago: f32| band.right() - band.width() * (ago / total as f32).clamp(0.0, 1.0);
        let on = self.state.replay.is_some();
        if on {
            if let Some(p) = r.interact_pointer_pos() {
                let ago = ((band.right() - p.x) / band.width() * total as f32).round() as i64;
                self.prefs.keep = ago.clamp(5, total as i64) as u32;
            }
            r.clone().on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        } else if ready && r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.send(Command::SetReplay(true));
        }
        let shown = motion::glide(ui.ctx(), Id::unique("sillage"), on as u8 as f32, motion::STANDARD);
        let p = ui.painter_at(band);
        p.rect_filled(band, 0, theme::FIELD);
        let from = x(self.prefs.keep as f32);
        if on {
            for (a, b, t) in self.trail.tiles(total, band) {
                cover(&p, t, Rect::from_x_y_ranges(a..=b, band.y_range()), 0);
            }
            // Le son, au pied des images. Un trait tous les 4 pixels : le plus fort de cet intervalle.
            let foot = Rect::from_min_max(pos2(band.left().max(x(kept)), band.bottom() - 24.0), band.max);
            p.rect_filled(foot, 0, Color32::from_black_alpha(120));
            let waves = self.shared.waves.hold();
            let n = (band.width() / 4.0) as usize;
            let per = total as f32 * 10.0 / n as f32;
            for i in 0..n {
                let (a, b) = ((i as f32 * per) as usize, ((i + 1) as f32 * per).ceil() as usize);
                if a as f32 / 10.0 > kept || a >= waves.levels.len() {
                    break;
                }
                let v = waves.levels.iter().rev().skip(a).take(b - a).fold(0.0f32, |m, v| m.max(*v));
                let px = band.right() - 2.0 - i as f32 * 4.0;
                let h = (v.sqrt() * 10.0).max(1.0);
                let y = foot.center().y;
                p.line_segment([pos2(px, y - h), pos2(px, y + h)], Stroke::new(1.5, Color32::from_white_alpha(130)));
            }
            drop(waves);
            p.rect_filled(Rect::from_min_max(band.min, pos2(from, band.bottom())), 0, theme::BG.gamma_multiply(0.72));
            for m in self.state.replay.iter().flat_map(|r| &r.marks) {
                p.line_segment([pos2(x(*m), band.top()), pos2(x(*m), band.bottom())], Stroke::new(2.0, theme::AMBER));
            }
        }
        // Les coins sont repeints par-dessus les images : une bande arrondie, sans découpe.
        p.rect_stroke(band, theme::CARD, Stroke::new(8.0, theme::BG), StrokeKind::Outside);
        let chosen = Rect::from_min_max(pos2(from, band.top()), band.max);
        if shown > 0.0 && on {
            let accent = theme::ACCENT.gamma_multiply(shown);
            p.rect_stroke(chosen, theme::CARD, Stroke::new(2.0, accent), StrokeKind::Inside);
            let grip = Rect::from_center_size(pos2(from + 6.0, band.center().y), vec2(4.0, 24.0));
            p.rect_filled(grip, theme::ROUND, Color32::WHITE.gamma_multiply(shown));
        }
        if !on {
            p.rect_stroke(band, theme::CARD, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
            let text = if ready { format!("Cliquez pour garder en mémoire les {} qui précèdent.", span(total)) } else { "Choisissez d'abord quoi filmer.".into() };
            centered(&p, band, &text, theme::DIM);
        }
        let p = ui.painter_at(rect);
        let step = [5, 10, 15, 30, 60].into_iter().find(|s| total / s <= 8).unwrap_or(60);
        for t in (0..=total).step_by(step as usize).filter(|_| on) {
            let (align, text) = match t {
                0 => (Align2::RIGHT_BOTTOM, "maintenant".to_string()),
                t if t == total => (Align2::LEFT_BOTTOM, format!("-{}", span(t))),
                t => (Align2::CENTER_BOTTOM, format!("-{}", span(t))),
            };
            p.text(pos2(x(t as f32), rect.bottom()), align, text, FontId::proportional(11.0), theme::DIM.gamma_multiply(shown));
        }
        (chosen, x(kept), band)
    }

    /// Le passage gardé se soulève tout de suite, puis part quand le fichier est vraiment écrit.
    pub fn fly(&mut self, ctx: &egui::Context, home: Rect) {
        let Some(f) = &self.trail.flight else { return };
        let saved = self.state.last_clip != f.last;
        let lost = !saved && f.asked.elapsed() > Duration::from_secs(5);
        let refused = !saved && self.state.alert.as_ref().is_some_and(|a| a.level == Level::Error);
        let lift = motion::glide_from(ctx, f.id.with("envol"), 0.0, !(lost || refused) as u8 as f32, motion::MICRO);
        let go = motion::glide_from(ctx, f.id.with("trajet"), 0.0, saved as u8 as f32, motion::LARGE);
        if (lost || refused) && lift <= 0.0 {
            self.trail.flight = None;
            return;
        }
        if go >= 1.0 {
            self.trail.flight = None;
            self.trail.landed = (!motion::still()).then_some(Instant::now());
            return;
        }
        let rect = between(f.from.expand(4.0 * lift), Rect::from_center_size(home.center() - vec2(0.0, 6.0), vec2(32.0, 18.0)), go);
        let mut p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("envol")));
        p.set_opacity(1.0 - part(go, 0.9, 1.0));
        let radius = egui::lerp(12.0..=4.0, go);
        p.add(egui::epaint::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha((160.0 * lift) as u8) }.as_shape(rect, radius));
        p.rect_filled(rect, radius, theme::KEPT);
        let last = f.tiles.len().saturating_sub(1);
        for (i, ([a, b], t)) in f.tiles.iter().enumerate() {
            let place = Rect::from_x_y_ranges(rect.left() + rect.width() * a..=rect.left() + rect.width() * b, rect.y_range());
            let r = |on: bool| if on { radius as u8 } else { 0 };
            cover(&p, t, place, egui::CornerRadius { nw: r(i == 0), sw: r(i == 0), ne: r(i == last), se: r(i == last) });
        }
        p.rect_stroke(rect, radius, Stroke::new(2.0, theme::ACCENT.gamma_multiply(lift)), StrokeKind::Inside);
    }

    /// Un fichier est arrivé depuis la dernière visite de Vidéos.
    pub fn watch_new(&mut self) {
        let now = [self.state.last_clip.clone(), self.state.last_recording.clone()];
        if self.new_seen != now {
            self.fresh = self.tab != Tab::Videos;
            self.new_seen = now;
        }
        self.fresh &= self.tab != Tab::Videos;
    }
}

impl Trail {
    /// Début, fin et image de chaque moment, en pixels sur la bande.
    fn tiles(&self, total: u32, band: Rect) -> impl Iterator<Item = (f32, f32, &TextureHandle)> {
        let x = move |t: Instant| band.right() - band.width() * (t.elapsed().as_secs_f32() / total as f32);
        (0..self.stills.len()).map(move |i| {
            let end = self.stills.get(i + 1).map_or(band.right(), |s| x(s.0));
            (x(self.stills[i].0), end, &self.stills[i].1)
        })
    }
}
