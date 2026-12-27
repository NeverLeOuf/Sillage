//! Petits éléments partagés par les écrans.

use super::theme::*;
use eframe::egui::{self, pos2, vec2, Align, Align2, Button, Color32, CornerRadius, FontId, Layout, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};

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

/// Écran de la navigation : le pictogramme au-dessus du nom.
pub fn rail_button(ui: &mut Ui, icon: &str, name: &str, on: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, name));
    let active = r.hovered() || r.has_focus();
    let p = ui.painter();
    if on || active {
        p.rect_filled(rect, 8, if on { CONTROL } else { SIDE });
    }
    let (pic, text) = if on { (ACCENT, Color32::WHITE) } else if active { (TEXT, TEXT) } else { (DIM, DIM) };
    let family = if on { bold() } else { egui::FontFamily::Proportional };
    p.text(rect.center_top() + vec2(0.0, 21.0), Align2::CENTER_CENTER, icon, FontId::new(21.0, family), pic);
    p.text(rect.center_bottom() - vec2(0.0, 12.0), Align2::CENTER_CENTER, name, FontId::proportional(11.0), text);
    r
}

/// Choix d'un mode : un nom clair, et en dessous ce qu'il donne sur ce PC.
pub fn choice_card(ui: &mut Ui, on: bool, icon: &str, name: &str, tag: &str, detail: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click());
    let enabled = ui.is_enabled();
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, enabled, on, format!("{name}, {detail}")));
    let active = r.hovered() || r.has_focus();
    let (fill, edge) = if on { (KEPT, ACCENT) } else if active { (HOVER, EDGE) } else { (CONTROL, CONTROL) };
    let p = ui.painter();
    p.rect(rect, 8, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
    let family = if on { bold() } else { egui::FontFamily::Proportional };
    p.text(pos2(rect.left() + 23.0, rect.center().y), Align2::CENTER_CENTER, icon, FontId::new(19.0, family), if on { ACCENT } else { DIM });
    let left = rect.left() + 46.0;
    let name = p.text(pos2(left, rect.top() + 16.0), Align2::LEFT_CENTER, name, FontId::new(13.0, bold()), TEXT);
    p.text(pos2(name.right() + 8.0, name.center().y), Align2::LEFT_CENTER, tag, FontId::proportional(11.0), if on { ACCENT } else { DIM });
    p.text(pos2(left, rect.top() + 33.0), Align2::LEFT_CENTER, detail, FontId::proportional(11.5), if on { TEXT } else { DIM });
    r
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
            let round = |b: bool| if b { 6 } else { 0 };
            let radius = CornerRadius { nw: round(first), sw: round(first), ne: round(last), se: round(last) };
            let text = RichText::new(*name).color(if on { Color32::WHITE } else { TEXT });
            let b = Button::new(text).fill(if on { CHOSEN } else { CONTROL }).stroke(Stroke::new(1.0, HOVER)).corner_radius(radius);
            if ui.add(b.selected(on)).clicked() {
                *value = *v;
            }
        }
    });
    *value != before
}

pub fn dialog(id: egui::Id) -> egui::Modal {
    let frame = egui::Frame::new().fill(SIDE).stroke(Stroke::new(1.0, EDGE)).corner_radius(CornerRadius::same(10)).inner_margin(20);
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
    p.circle_filled(pos2(x, rect.center().y), 6.0, if *on { Color32::WHITE } else { DIM });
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

/// Volume d'une piste, avec son niveau dessiné dans le rail : on règle là où l'on regarde.
pub fn fader(ui: &mut Ui, volume: &mut f32, level: f32, on: bool, name: &str) -> Response {
    const MAX: f32 = 1.5;
    let (rect, mut r) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), if on { Sense::click_and_drag() } else { Sense::hover() });
    let rail = Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 6.0));
    let before = *volume;
    if r.double_clicked() {
        *volume = 1.0;
    } else if let Some(p) = r.interact_pointer_pos().filter(|_| r.dragged() || r.clicked()) {
        let v = ((p.x - rail.left()) / rail.width()).clamp(0.0, 1.0) * MAX;
        // Le niveau d'origine se retrouve sans viser.
        *volume = if (v - 1.0).abs() < 0.03 { 1.0 } else { v };
    }
    if r.has_focus() {
        let step = ui.input(|i| i.num_presses(egui::Key::ArrowRight) as f32 - i.num_presses(egui::Key::ArrowLeft) as f32);
        *volume = (*volume + step * 0.05).clamp(0.0, MAX);
    }
    if *volume != before {
        r.mark_changed();
    }
    let value = *volume as f64 * 100.0;
    r.widget_info(|| egui::WidgetInfo::slider(on, value, name));

    // Le niveau monte tout de suite et redescend doucement, pour rester lisible.
    let id = r.id.with("niveau");
    let last = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let now = scale(level).max(last - ui.input(|i| i.stable_dt).min(0.1) * 0.9);
    ui.data_mut(|d| d.insert_temp(id, now));
    let p = ui.painter();
    p.rect_filled(rail, 3, CONTROL);
    if on {
        // Orange au-dessus de -20 dB, rouge au-dessus de -9 dB, comme dans OBS.
        for (from, to, c) in [(0.0, 40.0 / 60.0, GREEN), (40.0 / 60.0, 51.0 / 60.0, AMBER), (51.0 / 60.0, 1.0, RED_HOVER)] {
            if now > from {
                let x = |a: f32| rail.left() + rail.width() * a;
                let round = |b: bool| if b { 3 } else { 0 };
                let end = now <= to;
                let radius = CornerRadius { nw: round(from == 0.0), sw: round(from == 0.0), ne: round(end), se: round(end) };
                p.rect_filled(Rect::from_x_y_ranges(x(from)..=x(now.min(to)), rail.y_range()), radius, c);
            }
        }
        let x = rail.left() + rail.width() * *volume / MAX;
        let active = r.hovered() || r.dragged() || r.has_focus();
        p.circle(pos2(x, rail.center().y), if active { 7.5 } else { 6.5 }, Color32::WHITE, Stroke::new(2.0, SIDE));
    }
    r
}

/// Attente. Le rond d'egui se redessinerait sans arrêt, donc aux dépens du jeu : celui-ci suffit à dix images par seconde.
pub fn waiting(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    let step = (ui.input(|i| i.time) * 10.0) as usize % 8;
    for i in 0..8 {
        let a = std::f32::consts::TAU * i as f32 / 8.0;
        let age = (step + 8 - i) % 8;
        ui.painter().circle_filled(rect.center() + egui::Vec2::angled(a) * 5.5, 1.4, TEXT.gamma_multiply(1.0 - age as f32 * 0.12));
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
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
