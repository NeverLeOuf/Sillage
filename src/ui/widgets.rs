//! Petits éléments partagés par les écrans.

use super::theme::*;
use eframe::egui::{self, vec2, Align, Align2, Button, Color32, CornerRadius, FontId, Layout, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};

/// Sépare un pictogramme de son texte.
pub fn with_icon(icon: &str, text: &str) -> String {
    format!("{icon}\u{2002}{text}")
}

pub fn title(text: impl Into<String>) -> RichText {
    RichText::new(text).family(bold())
}

pub fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).color(DIM)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).small().color(DIM)
}

/// Bouton d'une couleur franche, pour l'action principale d'une zone.
pub fn strong(ui: &mut Ui, text: impl Into<String>, fill: Color32, hover: Color32, size: Vec2) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (s, c) in [(&mut w.inactive, fill), (&mut w.hovered, hover), (&mut w.active, fill)] {
            (s.weak_bg_fill, s.bg_stroke, s.fg_stroke.color) = (c, Stroke::NONE, Color32::WHITE);
        }
        ui.add(wide_button(RichText::new(text).family(bold()), size))
    })
    .inner
}

/// Bouton au texte centré, même s'il est plus large que lui.
pub fn wide_button(text: impl Into<RichText>, size: Vec2) -> Button<'static> {
    Button::new((egui::Atom::grow(), text.into(), egui::Atom::grow())).gap(0.0).min_size(size)
}

/// Liste déroulante.
pub fn select(ui: &mut Ui, id: &str, width: f32, text: impl Into<String>, add: impl FnOnce(&mut Ui)) {
    let arrow = |ui: &Ui, r: Rect, v: &egui::style::WidgetVisuals, _: bool| {
        ui.painter().text(r.center(), Align2::CENTER_CENTER, icon::DOWN, FontId::proportional(13.0), v.fg_stroke.color);
    };
    egui::ComboBox::from_id_salt(id).width(width).height(360.0).selected_text(text.into()).icon(arrow).truncate().show_ui(ui, add);
}

/// Bouton sans cadre, réduit à un pictogramme. L'aide sert aussi de nom pour les lecteurs d'écran.
pub fn icon_button(ui: &mut Ui, icon: &str, color: Color32, help: &str) -> Response {
    let r = ui.add(Button::new(RichText::new(icon).size(16.0).color(color)).frame_when_inactive(false).min_size(vec2(26.0, 26.0)));
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, help));
    r.on_hover_text(help)
}

/// Choix exclusif montré en entier : on voit toutes les options sans ouvrir de menu.
pub fn segments<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        // Aligné à droite, egui pose les éléments en partant de la fin.
        let reversed = ui.layout().prefer_right_to_left();
        let order = (0..options.len()).map(|i| if reversed { options.len() - 1 - i } else { i });
        for i in order {
            let (v, name) = &options[i];
            let on = *value == *v;
            let (first, last) = (i == 0, i + 1 == options.len());
            let round = |b: bool| if b { 4 } else { 0 };
            let radius = CornerRadius { nw: round(first), sw: round(first), ne: round(last), se: round(last) };
            let text = RichText::new(*name).color(if on { Color32::WHITE } else { TEXT });
            let b = Button::new(text).fill(if on { CHOSEN } else { CONTROL }).stroke(Stroke::new(1.0, LINE)).corner_radius(radius);
            if ui.add(b.selected(on)).clicked() {
                *value = *v;
            }
        }
    });
    *value != before
}

pub fn dialog(id: egui::Id) -> egui::Modal {
    let frame = egui::Frame::new().fill(SIDE).stroke(Stroke::new(1.0, EDGE)).corner_radius(CornerRadius::same(6)).inner_margin(18);
    egui::Modal::new(id).frame(frame)
}

/// Interrupteur.
pub fn switch(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(34.0, 18.0), Sense::click());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    let value = *on;
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, value, name));
    let t = ui.ctx().animate_bool_responsive(r.id, *on);
    let fill = if *on { KEEP_HOVER } else if r.hovered() { HOVER } else { CONTROL };
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(9), fill, Stroke::new(1.0, if r.has_focus() { TEXT } else { EDGE }), StrokeKind::Inside);
    let x = egui::lerp(rect.left() + 9.0..=rect.right() - 9.0, t);
    p.circle_filled(egui::pos2(x, rect.center().y), 6.0, if *on { Color32::WHITE } else { DIM });
    r
}

/// Ligne de réglage : le nom et son explication à gauche, la commande à droite.
pub fn setting<R>(ui: &mut Ui, name: &str, help: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.add_space(6.0);
    let r = ui
        .horizontal(|ui| {
            let w = (ui.available_width() * 0.5).min(330.0);
            let layout = if help.is_empty() { Layout::left_to_right(Align::Center) } else { Layout::top_down(Align::Min) };
            ui.allocate_ui_with_layout(vec2(w, 28.0), layout, |ui| {
                ui.set_min_width(w);
                ui.set_max_width(w);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(name);
                if !help.is_empty() {
                    ui.label(small(help));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), add).inner
        })
        .inner;
    ui.add_space(6.0);
    ui.separator();
    r
}

/// Position d'un niveau sur l'échelle, de -60 dB à 0 dB.
fn scale(level: f32) -> f32 {
    ((20.0 * level.max(1e-4).log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Niveau d'une piste : vert, orange au-dessus de -20 dB, rouge au-dessus de -9 dB, comme dans OBS.
pub fn meter(ui: &mut Ui, level: f32, on: bool) {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    let p = ui.painter();
    let zones = [(0.0, 40.0 / 60.0, GREEN), (40.0 / 60.0, 51.0 / 60.0, AMBER), (51.0 / 60.0, 1.0, RED_HOVER)];
    // Le niveau monte tout de suite et redescend doucement, pour rester lisible.
    let id = r.id.with("niveau");
    let last = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let now = scale(level).max(last - ui.input(|i| i.stable_dt).min(0.1) * 0.9);
    ui.data_mut(|d| d.insert_temp(id, now));
    for (from, to, c) in zones {
        let part = |a: f32, b: f32| Rect::from_x_y_ranges(rect.left() + rect.width() * a..=rect.left() + rect.width() * b, rect.y_range());
        p.rect_filled(part(from, to), 0, c.gamma_multiply(if on { 0.22 } else { 0.08 }));
        if on && now > from {
            p.rect_filled(part(from, now.min(to)), 0, c);
        }
    }
}

/// Bandeau d'information. Vrai si l'utilisateur le ferme.
pub fn banner(ui: &mut Ui, icon: &str, color: Color32, text: &str) -> bool {
    egui::Frame::new().fill(color.gamma_multiply(0.18)).inner_margin(egui::Margin::symmetric(12, 6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(title(icon).color(color).size(16.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let closed = icon_button(ui, super::theme::icon::CLOSE, DIM, "Fermer ce message").clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(text).wrap()));
                closed
            })
            .inner
        })
        .inner
    })
    .inner
}

pub fn centered(p: &egui::Painter, rect: Rect, text: &str, color: Color32) {
    p.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(13.0), color);
}

/// « 12:34 » ou « 1:02:03 ».
pub fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// « 30 s », « 2 min », « 2 min 30 ».
pub fn span(seconds: u32) -> String {
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s:02}"),
    }
}

pub fn plural(n: u64) -> &'static str {
    if n > 1 { "s" } else { "" }
}

pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    let s = if b >= 1e12 {
        format!("{:.1} To", b / 1e12)
    } else if b >= 1e10 {
        format!("{:.0} Go", b / 1e9)
    } else if b >= 1e9 {
        format!("{:.1} Go", b / 1e9)
    } else {
        format!("{:.0} Mo", (b / 1e6).ceil())
    };
    s.replace('.', ",")
}
