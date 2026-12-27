//! Mouvements de la fenêtre. Une nouvelle demande repart toujours de la position et de la vitesse du moment,
//! et rien ne se redessine une fois l'arrivée atteinte.

use eframe::egui::{lerp, vec2, Context, Id, Rect, Response, Sense, Ui, UiBuilder};
use eframe::emath::TSTransform;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::OnceLock;

/// Un bouton qui s'enfonce, une couleur qui change.
pub const MICRO: f32 = 0.12;
/// Un sélecteur qui glisse, un message qui arrive.
pub const STANDARD: f32 = 0.24;
/// Une image qui traverse la fenêtre.
pub const LARGE: f32 = 0.42;

const PRESSED: f32 = 0.97;

/// Tout arrive d'un coup : le système ou le joueur le demande, ou bien un jeu est devant.
static STILL: AtomicBool = AtomicBool::new(false);

pub fn set_still(on: bool) {
    STILL.store(on, Relaxed);
}

pub fn still() -> bool {
    STILL.load(Relaxed)
}

/// Pour les essais : tant que le fichier nommé par SILLAGE_FIGE contient 0.35, les mouvements s'arrêtent à 35 %.
fn frozen() -> Option<f32> {
    static FILE: OnceLock<Option<String>> = OnceLock::new();
    let file = FILE.get_or_init(|| std::env::var("SILLAGE_FIGE").ok().filter(|_| cfg!(debug_assertions)));
    std::fs::read_to_string(file.as_ref()?).ok()?.trim().parse().ok()
}

/// Ressort sans rebond.
#[derive(Clone, Copy, Debug, Default)]
struct Spring {
    x: f32,
    speed: f32,
    target: f32,
    /// Chemin à parcourir et temps passé depuis le dernier changement d'arrivée.
    span: f32,
    since: f32,
    /// Dernière image dessinée où il a servi.
    frame: u64,
}

impl Spring {
    fn at(x: f32) -> Spring {
        Spring { x, target: x, ..Default::default() }
    }

    fn aim(&mut self, target: f32) {
        if target != self.target {
            (self.target, self.span, self.since) = (target, (target - self.x).abs(), 0.0);
        }
    }

    /// Avance de `dt`. À `seconds`, il reste moins de 1 % du chemin.
    fn step(&mut self, dt: f32, seconds: f32) {
        let stiff = 6.64 / seconds;
        let gap = self.x - self.target;
        let push = self.speed + stiff * gap;
        let fade = (-stiff * dt).exp();
        self.x = self.target + (gap + push * dt) * fade;
        self.speed = (self.speed - stiff * push * dt) * fade;
        self.since += dt;
        if self.arrived() {
            (self.x, self.speed) = (self.target, 0.0);
        }
    }

    fn arrived(&self) -> bool {
        (self.x - self.target).abs() <= self.span * 0.002 && self.speed.abs() <= self.span * 0.05
    }
}

/// Rejoint `target` en `seconds`. Un élément qui vient d'apparaître est déjà à sa place.
pub fn glide(ctx: &Context, id: Id, target: f32, seconds: f32) -> f32 {
    glide_from(ctx, id, target, target, seconds)
}

/// Comme `glide`, mais un élément qui vient d'apparaître part de `from`.
pub fn glide_from(ctx: &Context, id: Id, from: f32, target: f32, seconds: f32) -> f32 {
    let frame = ctx.cumulative_frame_nr();
    let mut s = ctx.data(|d| d.get_temp::<Spring>(id)).filter(|s| s.frame + 1 >= frame).unwrap_or(Spring::at(from));
    if still() {
        s = Spring::at(target);
    } else if s.frame != frame {
        s.aim(target);
        let dt = ctx.input(|i| i.stable_dt).min(0.05);
        let left = frozen().map_or(dt, |f| (f * seconds - s.since).clamp(0.0, dt));
        if left > 0.0 && !s.arrived() {
            s.step(left, seconds);
        }
        if left > 0.0 && !s.arrived() {
            ctx.request_repaint();
        }
    }
    s.frame = frame;
    ctx.data_mut(|d| d.insert_temp(id, s));
    s.x
}

/// Arrivée d'un élément, de 0 à 1, à partir de la première image où on le dessine.
pub fn enter(ctx: &Context, id: Id, seconds: f32) -> f32 {
    if still() {
        return 1.0;
    }
    let frame = ctx.cumulative_frame_nr();
    let (last, mut t) = ctx.data(|d| d.get_temp::<(u64, f32)>(id)).filter(|s| s.0 + 1 >= frame).unwrap_or((frame, 0.0));
    if last != frame && t < 1.0 {
        t = (t + ctx.input(|i| i.stable_dt).min(0.05) / seconds).min(frozen().unwrap_or(1.0).max(t));
    }
    ctx.data_mut(|d| d.insert_temp(id, (frame, t)));
    if t < frozen().unwrap_or(1.0) {
        ctx.request_repaint();
    }
    curve(t)
}

/// cubic-bezier(.22, .8, .2, 1) : part vite, se pose doucement.
fn curve(t: f32) -> f32 {
    let on = |a: f32, b: f32, s: f32| 3.0 * (1.0 - s) * (1.0 - s) * s * a + 3.0 * (1.0 - s) * s * s * b + s * s * s;
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..16 {
        let s = (low + high) / 2.0;
        if on(0.22, 0.2, s) < t { low = s } else { high = s }
    }
    if t >= 1.0 { 1.0 } else { on(0.8, 1.0, (low + high) / 2.0) }
}

pub fn between(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_min_max(a.min + (b.min - a.min) * t, a.max + (b.max - a.max) * t)
}

/// Part de `t` comprise entre `a` et `b`, ramenée de 0 à 1.
pub fn part(t: f32, a: f32, b: f32) -> f32 {
    ((t - a) / (b - a)).clamp(0.0, 1.0)
}

/// Échelle d'un bouton : il s'enfonce sous le doigt.
pub fn sink(ui: &Ui, r: &Response) -> f32 {
    lerp(1.0..=PRESSED, glide(ui.ctx(), r.id.with("appui"), r.is_pointer_button_down_on() as u8 as f32, MICRO))
}

pub fn press(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> Response) -> Response {
    scaled(ui, |ui| {
        let r = add(ui);
        let scale = sink(ui, &r);
        (r, scale)
    })
}

/// Dessine `add`, puis lui donne autour de son centre l'échelle qu'il rend.
pub fn scaled(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> (Response, f32)) -> Response {
    let layer = ui.layer_id();
    let next = |ui: &Ui| ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
    let start = next(ui);
    let (r, scale) = add(ui);
    if (scale - 1.0).abs() > 0.0005 {
        let end = next(ui);
        let t = TSTransform::new(r.rect.center().to_vec2() * (1.0 - scale), scale);
        ui.ctx().graphics_mut(|g| g.entry(layer).transform_range(start, end, t));
    }
    r
}

/// Déplie ou replie une zone : ce qui suit est poussé, sans saut.
pub fn unfold(ui: &mut Ui, name: &str, open: bool, add: impl FnOnce(&mut Ui)) {
    let id = ui.scope_id().with(name);
    let t = glide(ui.ctx(), id, open as u8 as f32, STANDARD);
    if t <= 0.0 {
        return;
    }
    if t >= 1.0 {
        let r = ui.scope(add).response;
        ui.data_mut(|d| d.insert_temp(id.with("hauteur"), r.rect.height()));
        return;
    }
    let tall = ui.data(|d| d.get_temp::<f32>(id.with("hauteur"))).unwrap_or(0.0);
    let place = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), tall * t));
    let mut inner = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_size(place.min, vec2(place.width(), f32::INFINITY))));
    inner.set_clip_rect(place.intersect(ui.clip_rect()));
    inner.multiply_opacity(t);
    add(&mut inner);
    let tall = inner.min_rect().height();
    ui.data_mut(|d| d.insert_temp(id.with("hauteur"), tall));
    ui.allocate_rect(place, Sense::hover());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spring_arrives_on_time_at_any_frame_rate() {
        for fps in [30, 60, 144] {
            let mut s = Spring::at(0.0);
            s.aim(100.0);
            for _ in 0..(STANDARD * fps as f32).round() as usize {
                let before = s.x;
                s.step(1.0 / fps as f32, STANDARD);
                assert!(s.x >= before && s.x <= 100.0, "à {fps} : {s:?}");
            }
            assert!(s.x > 98.5, "à {fps} : {s:?}");
        }
    }

    #[test]
    fn changing_its_mind_keeps_place_and_speed() {
        let mut s = Spring::at(0.0);
        s.aim(100.0);
        (0..5).for_each(|_| s.step(0.016, STANDARD));
        let (x, speed) = (s.x, s.speed);
        s.aim(0.0);
        assert_eq!((s.x, s.speed), (x, speed));
        s.step(0.001, STANDARD);
        assert!((s.x - x).abs() < 2.0);
        (0..60).for_each(|_| s.step(0.016, STANDARD));
        assert_eq!((s.x, s.speed), (0.0, 0.0));
    }

    #[test]
    fn entries_start_fast_and_land_softly() {
        assert!(curve(0.0) < 0.001 && curve(1.0) == 1.0);
        assert!(curve(0.35) > 0.75 && curve(0.7) > 0.95);
        assert!((0..100).all(|i| curve(i as f32 / 100.0) <= curve((i + 1) as f32 / 100.0)));
    }
}
