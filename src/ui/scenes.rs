//! Scènes : ce que montre la vidéo. On place les calques directement sur l'aperçu.

use super::theme::{self, icon};
use super::widgets::*;
use super::App;
use crate::engine::api::*;
use eframe::egui::{self, pos2, vec2, Align, Align2, Button, Color32, CursorIcon, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};
use std::path::PathBuf;
use std::sync::mpsc;

/// Limite du moteur, en plus de la capture.
const MAX_LAYERS: usize = 6;
const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
/// Marge laissée au bord par les emplacements tout prêts.
const EDGE: f32 = 0.02;

#[derive(Default)]
pub struct Scenes {
    selected: Option<usize>,
    /// Coin tiré, ou déplacement entier, et rectangle au début du geste.
    grab: Option<(Option<usize>, [f32; 4], Pos2)>,
    renaming: Option<(usize, String)>,
    image: Option<mpsc::Receiver<Option<PathBuf>>>,
}

fn layer_name(k: &LayerKind, cameras: &[Device]) -> (&'static str, String) {
    match k {
        LayerKind::Capture => (icon::GAME, "Jeu".into()),
        LayerKind::Camera(id) => (icon::CAMERA, cameras.iter().find(|c| c.id == *id).map_or("Caméra".into(), |c| c.name.clone())),
        LayerKind::Image(p) => (icon::IMAGE, p.file_name().unwrap_or_default().to_string_lossy().into_owned()),
        LayerKind::Text { text, .. } => (icon::TEXT, if text.trim().is_empty() { "Texte".into() } else { text.replace('\n', " ") }),
    }
}

/// Place un rectangle de cette taille dans un coin : 0 et 2 à gauche, 0 et 1 en haut.
fn corner(n: usize, [_, _, w, h]: [f32; 4]) -> [f32; 4] {
    // La marge verticale compte plus sur une image large : on garde la même en pixels.
    let (mx, my) = (EDGE, EDGE * 16.0 / 9.0);
    [if n.is_multiple_of(2) { mx } else { 1.0 - w - mx }, if n < 2 { my } else { 1.0 - h - my }, w, h]
}

/// Rectangle déplacé, collé aux bords et au centre quand il en est proche. `near` : distance, par axe.
fn moved([x, y, w, h]: [f32; 4], by: Vec2, near: Vec2) -> [f32; 4] {
    let snap = |v: f32, size: f32, near: f32| {
        let v = [0.0, (1.0 - size) / 2.0, 1.0 - size].into_iter().find(|t| (v - t).abs() < near).unwrap_or(v);
        // Il en reste toujours un morceau dans l'image, pour pouvoir le rattraper.
        v.clamp(0.05 - size, 0.95)
    };
    [snap(x + by.x, w, near.x), snap(y + by.y, h, near.y), w, h]
}

/// Rectangle agrandi depuis un coin, en gardant ses proportions et le coin opposé en place.
fn resized([x, y, w, h]: [f32; 4], n: usize, by: Vec2) -> [f32; 4] {
    let (sx, sy) = (if n.is_multiple_of(2) { -1.0 } else { 1.0 }, if n < 2 { -1.0 } else { 1.0 });
    let grow = ((w + sx * by.x) / w).max((h + sy * by.y) / h).clamp(0.04 / w.min(h), 1.0 / w.max(h));
    let (nw, nh) = (w * grow, h * grow);
    [if sx < 0.0 { x + w - nw } else { x }, if sy < 0.0 { y + h - nh } else { y }, nw, nh]
}

impl App {
    fn scene_mut(&mut self) -> Option<&mut Scene> {
        self.draft.scenes.get_mut(self.draft.scene)
    }

    pub fn scene_tabs(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut remove = None;
        for i in 0..self.draft.scenes.len() {
            let on = i == self.draft.scene;
            let r = ui.add(Button::new(&self.draft.scenes[i].name).frame_when_inactive(on).selected(on));
            if r.clicked() {
                self.draft.scene = i;
                self.scenes.selected = None;
            }
            if r.double_clicked() {
                self.scenes.renaming = Some((i, self.draft.scenes[i].name.clone()));
            }
            r.context_menu(|ui| {
                if ui.button(with_icon(icon::PENCIL, "Renommer…")).clicked() {
                    self.scenes.renaming = Some((i, self.draft.scenes[i].name.clone()));
                }
                if ui.add_enabled(self.draft.scenes.len() > 1, Button::new(with_icon(icon::TRASH, "Supprimer"))).clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.draft.scenes.remove(i);
            if self.draft.scene >= i {
                self.draft.scene = self.draft.scene.saturating_sub(1);
            }
            self.scenes.selected = None;
        }
        let plus = Button::new(RichText::new(icon::PLUS).size(15.0).color(theme::DIM)).frame_when_inactive(false);
        let (r, _) = egui::containers::menu::MenuButton::from_button(plus).ui(ui, |ui| {
            let copy = self.scene_mut().map(|s| s.layers.clone()).unwrap_or_default();
            let new = if ui.button("Copie de cette scène").clicked() {
                Some(("Scène", copy))
            } else if ui.button("Scène de pause").clicked() {
                let kind = LayerKind::Text { text: "Je reviens".into(), color: [255; 4] };
                Some(("Pause", vec![Layer { kind, rect: [0.2, 0.4, 0.6, 0.2], visible: true }]))
            } else {
                None
            };
            if let Some((name, layers)) = new {
                let free = |n: &String| self.draft.scenes.iter().all(|s| s.name != *n);
                let name = std::iter::once(name.to_string()).chain((2..).map(|i| format!("{name} {i}"))).find(free).unwrap_or_default();
                self.draft.scenes.push(Scene { name, layers });
                self.draft.scene = self.draft.scenes.len() - 1;
                self.scenes.selected = None;
            }
        });
        r.on_hover_text("Ajouter une scène");
        self.rename_scene(ui.ctx());
    }

    fn rename_scene(&mut self, ctx: &egui::Context) {
        let Some((i, mut name)) = self.scenes.renaming.take() else { return };
        let mut done = false;
        let modal = dialog(egui::Id::unique("nom de scène")).show(ctx, |ui| {
            ui.set_width(320.0);
            ui.label(RichText::new("Renommer la scène").heading());
            ui.add(egui::TextEdit::singleline(&mut name).char_limit(30).desired_width(f32::INFINITY)).request_focus();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ok = !name.trim().is_empty();
                done = ui.add_enabled(ok, Button::new("Renommer")).clicked() || ok && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.button("Annuler").clicked()
            })
            .inner
        });
        if done {
            if let Some(s) = self.draft.scenes.get_mut(i) {
                s.name = name.trim().into();
            }
        } else if !modal.inner && !modal.should_close() {
            self.scenes.renaming = Some((i, name));
        }
    }

    fn add_layer(&mut self, kind: LayerKind, rect: [f32; 4]) {
        let Some(s) = self.scene_mut() else { return };
        let layer = Layer { kind, rect, visible: true };
        // Le jeu se met dessous, le reste par-dessus.
        let at = if layer.kind == LayerKind::Capture { 0 } else { s.layers.len() };
        s.layers.insert(at, layer);
        self.scenes.selected = Some(at);
    }

    fn receive_image(&mut self) {
        let Some(rx) = &self.scenes.image else { return };
        let path = match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            r => r.ok().flatten(),
        };
        self.scenes.image = None;
        if let Some(p) = path {
            // Un quart de la largeur, à la bonne forme sur une image 16:9.
            let ratio = image::image_dimensions(&p).map_or(1.0, |(w, h)| h as f32 / w.max(1) as f32);
            let height = 0.25 * ratio * 16.0 / 9.0;
            let fit = (0.9 / height).min(1.0);
            self.add_layer(LayerKind::Image(p), corner(0, [0.0, 0.0, 0.25 * fit, height * fit]));
        }
    }

    /// Calques de la scène, celui du dessus en premier.
    pub fn layers_box(&mut self, ui: &mut Ui) {
        self.receive_image();
        ui.horizontal(|ui| {
            ui.label(title("Calques"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let r = ui.menu_button(with_icon(icon::PLUS, "Ajouter"), |ui| self.add_menu(ui));
                if r.response.clicked() {
                    self.send(Command::ListCameras);
                }
            });
        });
        let Some(scene) = self.draft.scenes.get_mut(self.draft.scene) else { return };
        let (mut remove, mut swap) = (None, None);
        let last = scene.layers.len().saturating_sub(1);
        if scene.layers.is_empty() {
            ui.label(small("Cette scène est vide : la vidéo sera noire."));
        }
        for i in (0..scene.layers.len()).rev() {
            let l = &mut scene.layers[i];
            let (pic, name) = layer_name(&l.kind, &self.state.cameras);
            let on = self.scenes.selected == Some(i);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (e, help) = if l.visible { (icon::EYE, "Cacher ce calque") } else { (icon::EYE_OFF, "Montrer ce calque") };
                    if icon_button(ui, e, theme::DIM, help).clicked() {
                        l.visible = !l.visible;
                    }
                    let color = if l.visible { theme::TEXT } else { theme::EDGE };
                    let b = Button::new((RichText::new(with_icon(pic, &name)).color(color), egui::Atom::grow()));
                    if ui.add(b.frame_when_inactive(on).selected(on).truncate().min_size(vec2(ui.available_width(), 28.0))).clicked() {
                        self.scenes.selected = if on { None } else { Some(i) };
                    }
                });
            });
            if on {
                match layer_options(ui, l, i, last) {
                    Some(Order::Remove) => remove = Some(i),
                    Some(Order::Swap(other)) => swap = Some((i, other)),
                    None => {}
                }
            }
        }
        if let Some((a, b)) = swap {
            scene.layers.swap(a, b);
            self.scenes.selected = Some(b);
        }
        if let Some(i) = remove {
            scene.layers.remove(i);
            self.scenes.selected = None;
        }
    }

    fn add_menu(&mut self, ui: &mut Ui) {
        ui.set_min_width(200.0);
        let layers = self.scene_mut().map(|s| s.layers.clone()).unwrap_or_default();
        let captured = layers.iter().any(|l| l.kind == LayerKind::Capture);
        if !captured && ui.button(with_icon(icon::GAME, "Le jeu")).clicked() {
            self.add_layer(LayerKind::Capture, FULL);
        }
        if layers.len() - captured as usize >= MAX_LAYERS {
            ui.label(small(format!("{MAX_LAYERS} calques au plus, en plus du jeu.")));
            return;
        }
        if self.state.cameras.is_empty() {
            ui.add_enabled(false, Button::new(with_icon(icon::CAMERA, "Aucune caméra trouvée")));
        }
        for c in self.state.cameras.clone() {
            if ui.button(with_icon(icon::CAMERA, &c.name)).clicked() {
                self.add_layer(LayerKind::Camera(c.id), corner(3, [0.0, 0.0, 0.25, 0.25]));
            }
        }
        if ui.button(with_icon(icon::IMAGE, "Une image…")).clicked() && self.scenes.image.is_none() {
            let (tx, rx) = mpsc::channel();
            self.scenes.image = Some(rx);
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(rfd::FileDialog::new().set_title("Image à afficher").add_filter("Images", &["png", "jpg", "jpeg"]).pick_file());
                ctx.request_repaint();
            });
        }
        if ui.button(with_icon(icon::TEXT, "Du texte")).clicked() {
            self.add_layer(LayerKind::Text { text: "Votre texte".into(), color: [255; 4] }, [0.02, 0.04, 0.3, 0.08]);
        }
    }

    /// Cadres et poignées par-dessus l'aperçu.
    pub fn edit_layers(&mut self, ui: &mut Ui, view: Rect) {
        let Some(scene) = self.draft.scenes.get_mut(self.draft.scene) else { return };
        let on_screen = |r: [f32; 4]| Rect::from_min_size(view.min + vec2(r[0], r[1]) * view.size(), vec2(r[2], r[3]) * view.size());
        let r = ui.interact(view, ui.scope_id().with("calques"), Sense::click_and_drag());
        let Some(at) = r.interact_pointer_pos().or(r.hover_pos()) else {
            return self.draw_selection(ui, view);
        };
        // Le jeu en plein cadre ne se prend pas par erreur : on le choisit dans la liste.
        let free = |l: &Layer| l.kind != LayerKind::Capture || l.rect != FULL;
        let under = scene.layers.iter().rposition(|l| l.visible && free(l) && on_screen(l.rect).contains(at));
        let handle = |layers: &[Layer], i: usize, p: Pos2| {
            let b = on_screen(layers.get(i)?.rect);
            [b.left_top(), b.right_top(), b.left_bottom(), b.right_bottom()].iter().position(|c| c.distance(p) < 10.0)
        };
        let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(at);
        if r.drag_started() || r.clicked() {
            let held = self.scenes.selected.and_then(|i| handle(&scene.layers, i, press));
            if held.is_none() {
                self.scenes.selected = scene.layers.iter().rposition(|l| l.visible && free(l) && on_screen(l.rect).contains(press));
            }
            if let Some(i) = self.scenes.selected.filter(|_| r.drag_started()) {
                self.scenes.grab = Some((held, scene.layers[i].rect, press));
            }
        }
        if let (Some(i), Some((held, start, from))) = (self.scenes.selected, self.scenes.grab) {
            if let Some(l) = scene.layers.get_mut(i) {
                let by = (at - from) / view.size();
                l.rect = match held {
                    Some(n) => resized(start, n, by),
                    None => moved(start, by, vec2(8.0, 8.0) / view.size()),
                };
            }
        }
        if !r.dragged() {
            self.scenes.grab = None;
        }
        let grabbed = self.scenes.grab.map(|g| g.0);
        let shape = match grabbed.unwrap_or_else(|| self.scenes.selected.and_then(|i| handle(&scene.layers, i, at))) {
            Some(0 | 3) => CursorIcon::ResizeNwSe,
            Some(_) => CursorIcon::ResizeNeSw,
            None if grabbed.is_some() || under.is_some() => CursorIcon::Move,
            None => CursorIcon::Default,
        };
        ui.ctx().set_cursor_icon(shape);
        if let Some(i) = under.filter(|i| self.scenes.selected != Some(*i)) {
            ui.painter().rect_stroke(on_screen(scene.layers[i].rect), 0, Stroke::new(1.0, theme::DIM), StrokeKind::Inside);
        }
        self.draw_selection(ui, view);
    }

    fn draw_selection(&self, ui: &Ui, view: Rect) {
        let layers = self.draft.scenes.get(self.draft.scene).map(|s| s.layers.as_slice()).unwrap_or_default();
        let Some(l) = self.scenes.selected.and_then(|i| layers.get(i)) else { return };
        let b = Rect::from_min_size(view.min + vec2(l.rect[0], l.rect[1]) * view.size(), vec2(l.rect[2], l.rect[3]) * view.size());
        let p = ui.painter_at(view.expand(5.0));
        p.rect_stroke(b, 0, Stroke::new(1.5, theme::KEEP_HOVER), StrokeKind::Inside);
        for c in [b.left_top(), b.right_top(), b.left_bottom(), b.right_bottom()] {
            p.rect(Rect::from_center_size(c, vec2(9.0, 9.0)), 1, Color32::WHITE, Stroke::new(1.0, theme::KEEP), StrokeKind::Inside);
        }
        let (_, name) = layer_name(&l.kind, &self.state.cameras);
        if b.width() > 60.0 && b.height() > 40.0 {
            let text = p.layout_no_wrap(name.chars().take(24).collect(), FontId::proportional(11.5), Color32::WHITE);
            let at = Align2::LEFT_TOP.anchor_size(pos2(b.left() + 12.0, b.top() + 8.0), text.size());
            p.rect_filled(at.expand2(vec2(8.0, 4.0)), theme::RADIUS, theme::KEEP);
            p.galley(at.min, text, Color32::WHITE);
        }
    }
}

enum Order {
    Remove,
    Swap(usize),
}

/// Emplacements tout prêts, dessinés en petit : l'image, et la place du calque dedans.
fn place_button(ui: &mut Ui, place: [f32; 4], help: &str) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(vec2(26.0, 22.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, help));
    let color = if r.hovered() || r.has_focus() { theme::TEXT } else { theme::DIM };
    let frame = Rect::from_center_size(rect.center(), vec2(20.0, 13.0));
    let p = ui.painter();
    p.rect_stroke(frame, 1, Stroke::new(1.0, color), StrokeKind::Inside);
    let min = frame.min + vec2(place[0], place[1]) * frame.size();
    p.rect_filled(Rect::from_min_size(min, vec2(place[2], place[3]) * frame.size()), 1, color);
    r.on_hover_text(help)
}

fn layer_options(ui: &mut Ui, l: &mut Layer, i: usize, last: usize) -> Option<Order> {
    let mut order = None;
    egui::Frame::new().inner_margin(egui::Margin { left: 8, right: 0, top: 4, bottom: 8 }).show(ui, |ui| {
        if let LayerKind::Text { text, color } = &mut l.kind {
            ui.horizontal(|ui| {
                let color_width = 44.0 + ui.spacing().item_spacing.x;
                ui.add(egui::TextEdit::singleline(text).desired_width(ui.available_width() - color_width));
                ui.color_edit_button_srgba_unmultiplied(color).on_hover_text("Couleur du texte");
            });
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if place_button(ui, FULL, "Plein cadre").clicked() {
                l.rect = FULL;
            }
            // Un calque en plein cadre reprend une taille de vignette avant d'aller dans un coin.
            let size = if l.rect[2] > 0.9 { [0.0, 0.0, 0.25, 0.25] } else { l.rect };
            for (n, help) in ["En haut à gauche", "En haut à droite", "En bas à gauche", "En bas à droite"].into_iter().enumerate() {
                let half = [(n % 2) as f32 * 0.5, (n / 2) as f32 * 0.5, 0.5, 0.5];
                if place_button(ui, half, help).clicked() {
                    l.rect = corner(n, size);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::TRASH, theme::DIM, "Retirer ce calque").clicked() {
                    order = Some(Order::Remove);
                }
                ui.add_enabled_ui(i > 0, |ui| {
                    if icon_button(ui, icon::DOWN, theme::DIM, "Passer dessous").clicked() {
                        order = Some(Order::Swap(i - 1));
                    }
                });
                ui.add_enabled_ui(i < last, |ui| {
                    if icon_button(ui, icon::UP, theme::DIM, "Passer dessus").clicked() {
                        order = Some(Order::Swap(i + 1));
                    }
                });
            });
        });
    });
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn moving_sticks_to_edges_and_center() {
        let near = vec2(0.01, 0.01);
        assert!(close(moved([0.2, 0.2, 0.2, 0.2], vec2(-0.195, 0.205), near), [0.0, 0.4, 0.2, 0.2]));
        assert!(close(moved([0.2, 0.2, 0.2, 0.2], vec2(0.1, 0.05), near), [0.3, 0.25, 0.2, 0.2]));
    }

    #[test]
    fn a_layer_never_leaves_the_picture() {
        let r = moved([0.2, 0.2, 0.2, 0.2], vec2(9.0, -9.0), vec2(0.01, 0.01));
        assert!(r[0] < 1.0 && r[1] + r[3] > 0.0);
    }

    #[test]
    fn resizing_keeps_shape_and_opposite_corner() {
        let r = resized([0.4, 0.4, 0.2, 0.1], 0, vec2(-0.1, 0.0));
        assert!(close(r, [0.3, 0.35, 0.3, 0.15]), "{r:?}");
        let r = resized([0.0, 0.0, 0.5, 0.5], 3, vec2(4.0, 4.0));
        assert!(close(r, FULL), "{r:?}");
        let r = resized([0.0, 0.0, 0.5, 0.5], 3, vec2(-4.0, -4.0));
        assert!(r[2] > 0.03);
    }
}
