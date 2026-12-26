//! Scènes : ce qui se superpose dans la vidéo, et où. Les textes et les images sont dessinés une seule
//! fois ; la carte graphique les assemble ensuite avec la capture.

use super::api::{Layer, LayerKind, Scene, Thumbnail};
use super::platform::camera;
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Au-delà, les calques du dessus sont ignorés.
pub const MAX_LAYERS: usize = 6;

type Latest = Arc<Mutex<Option<Arc<Thumbnail>>>>;

/// Une caméra ouverte. Elle se ferme quand plus aucun calque ne s'en sert.
pub struct Camera {
    latest: Latest,
    _source: camera::Source,
}

#[derive(Clone)]
pub enum Content {
    Capture,
    Picture(Arc<Thumbnail>),
    Camera(Arc<Camera>),
}

/// Un calque prêt à dessiner. Position et taille en proportion de la vidéo.
#[derive(Clone)]
pub struct Placed {
    pub content: Content,
    pub rect: [f32; 4],
}

impl Placed {
    /// Image à dessiner. `None` pour la capture, ou une caméra qui n'a encore rien donné.
    pub fn picture(&self) -> Option<Arc<Thumbnail>> {
        match &self.content {
            Content::Capture => None,
            Content::Picture(t) => Some(t.clone()),
            Content::Camera(c) => c.latest.lock().unwrap().clone(),
        }
    }

    /// Place une image de taille `size` dans le calque, centrée et sans la déformer : x, y, largeur, hauteur.
    pub fn fit(&self, size: (u32, u32), out: (u32, u32)) -> (i32, i32, i32, i32) {
        let [x, y, w, h] = self.rect;
        let (ow, oh) = (out.0 as f32, out.1 as f32);
        let (x, y, w, h) = (x * ow, y * oh, w * ow, h * oh);
        let k = (w / size.0.max(1) as f32).min(h / size.1.max(1) as f32);
        // Dimensions paires : la couleur de la vidéo est codée par blocs de 2 pixels.
        let even = |v: f32| ((v / 2.0).round() as i32 * 2).max(2);
        let (dw, dh) = (even(size.0 as f32 * k), even(size.1 as f32 * k));
        (((x + (w - dw as f32) / 2.0) / 2.0).round() as i32 * 2, ((y + (h - dh as f32) / 2.0) / 2.0).round() as i32 * 2, dw, dh)
    }
}

/// Les calques affichés, du dessous au-dessus. Partagés entre le moteur et la capture.
#[derive(Clone, Default)]
pub struct Stage(Arc<Mutex<Vec<Placed>>>);

impl Stage {
    pub fn layers(&self) -> Vec<Placed> {
        self.0.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    /// Affiche une scène dans une vidéo de taille `out`. Rend ce qui n'a pas pu être chargé.
    /// `failed` est appelé si une caméra s'arrête ensuite.
    pub fn show(&self, scene: &Scene, out: (u32, u32), failed: impl Fn(String) + Clone + Send + 'static) -> Vec<String> {
        // Une caméra déjà ouverte reste ouverte : la rouvrir prendrait une seconde.
        let open: HashMap<String, Arc<Camera>> = {
            let old = self.0.lock().unwrap();
            old.iter().filter_map(|p| if let Content::Camera(c) = &p.content { Some((c._source.id.clone(), c.clone())) } else { None }).collect()
        };
        let mut errors = vec![];
        let mut new = vec![];
        for l in scene.layers.iter().filter(|l| l.visible && l.rect[2] > 0.0 && l.rect[3] > 0.0) {
            let content = match &l.kind {
                LayerKind::Capture => Ok(Content::Capture),
                LayerKind::Image(p) => load(p, l, out).map(Content::Picture),
                LayerKind::Text { text, color } => match draw_text(text, *color, l, out) {
                    Some(t) => Ok(Content::Picture(Arc::new(t))),
                    None => continue,
                },
                LayerKind::Camera(id) => match open.get(id) {
                    Some(c) => Ok(Content::Camera(c.clone())),
                    None => Camera::open(id, failed.clone()).map(Content::Camera),
                },
            };
            match content {
                Ok(content) => new.push(Placed { content, rect: l.rect }),
                Err(e) => errors.push(e),
            }
        }
        // La capture n'apparaît qu'une fois, et le nombre de calques est limité.
        let mut seen = false;
        new.retain(|p| !matches!(p.content, Content::Capture) || !std::mem::replace(&mut seen, true));
        if new.iter().filter(|p| !matches!(p.content, Content::Capture)).count() > MAX_LAYERS {
            errors.push(format!("une scène contient au plus {MAX_LAYERS} calques en plus du jeu"));
            let mut n = 0;
            new.retain(|p| {
                n += !matches!(p.content, Content::Capture) as usize;
                matches!(p.content, Content::Capture) || n <= MAX_LAYERS
            });
        }
        let old = std::mem::replace(&mut *self.0.lock().unwrap(), new);
        // Les caméras inutiles se ferment ici, sans bloquer la capture.
        drop(old);
        errors
    }
}

impl Camera {
    fn open(id: &str, failed: impl Fn(String) + Send + 'static) -> Result<Arc<Camera>, String> {
        let latest: Latest = Arc::default();
        let l = latest.clone();
        let source = camera::Source::open(id, move |t| *l.lock().unwrap() = Some(Arc::new(t)), failed)?;
        Ok(Arc::new(Camera { latest, _source: source }))
    }
}

/// Rien que la capture, en plein cadre : l'image du jeu va alors directement à l'encodeur.
pub fn plain(scenes: &[Scene]) -> bool {
    let full = |l: &&Layer| l.kind == LayerKind::Capture && l.rect == [0.0, 0.0, 1.0, 1.0];
    scenes.iter().all(|s| {
        let shown: Vec<&Layer> = s.layers.iter().filter(|l| l.visible).collect();
        shown.len() == 1 && shown.iter().all(full)
    })
}

fn load(path: &Path, l: &Layer, out: (u32, u32)) -> Result<Arc<Thumbnail>, String> {
    let i = image::open(path).map_err(|e| format!("image {} illisible : {e}", path.display()))?;
    // Réduite tout de suite à sa taille finale : elle est ensuite envoyée à la carte à chaque image.
    let (w, h) = ((l.rect[2] * out.0 as f32) as u32, (l.rect[3] * out.1 as f32) as u32);
    let i = if i.width() > w || i.height() > h { i.resize(w.max(2), h.max(2), image::imageops::FilterType::Triangle) } else { i };
    let i = i.to_rgba8();
    Ok(Arc::new(Thumbnail { width: i.width(), height: i.height(), rgba: i.into_raw() }))
}

/// Dessine le texte aussi grand que le calque le permet, avec un contour sombre pour rester lisible.
fn draw_text(text: &str, color: [u8; 4], l: &Layer, out: (u32, u32)) -> Option<Thumbnail> {
    let font = FontRef::try_from_slice(include_bytes!("../../assets/DejaVuSans-Bold.ttf")).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    if text.trim().is_empty() {
        return None;
    }
    let (w, h) = (l.rect[2] * out.0 as f32, l.rect[3] * out.1 as f32);
    let width = |line: &str, size: f32| {
        let f = font.as_scaled(PxScale::from(size));
        line.chars().map(|c| f.h_advance(f.glyph_id(c))).sum::<f32>()
    };
    let longest = |size: f32| lines.iter().map(|t| width(t, size)).fold(1.0, f32::max);
    let size = (h / (lines.len() as f32 * 1.2)).min(100.0 * w / (longest(100.0) + 12.0)).clamp(6.0, 1000.0);
    let edge = (size / 16.0).max(1.0);
    let (tw, th) = ((longest(size) + 2.0 * edge).ceil() as usize, (lines.len() as f32 * size * 1.2).ceil() as usize);
    let mut ink = vec![0f32; tw * th];
    let f = font.as_scaled(PxScale::from(size));
    for (n, line) in lines.iter().enumerate() {
        let mut x = (tw as f32 - width(line, size)) / 2.0;
        let y = n as f32 * size * 1.2 + size * 0.1 + f.ascent();
        for c in line.chars() {
            let id = f.glyph_id(c);
            let g = id.with_scale_and_position(size, ab_glyph::point(x, y));
            x += f.h_advance(id);
            if let Some(o) = font.outline_glyph(g) {
                let b = o.px_bounds();
                o.draw(|gx, gy, v| {
                    let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                    if (0..tw as i32).contains(&px) && (0..th as i32).contains(&py) {
                        let i = py as usize * tw + px as usize;
                        ink[i] = (ink[i] + v).min(1.0);
                    }
                });
            }
        }
    }
    // Contour : chaque pixel prend l'encre la plus forte autour de lui, en deux passes.
    let r = edge.round() as i32;
    let spread = |src: &[f32], dx: i32, dy: i32| -> Vec<f32> {
        let at = |x: i32, y: i32| if (0..tw as i32).contains(&x) && (0..th as i32).contains(&y) { src[y as usize * tw + x as usize] } else { 0.0 };
        (0..(tw * th) as i32)
            .map(|i| {
                let (x, y) = (i % tw as i32, i / tw as i32);
                (-r..=r).map(|k| at(x + k * dx, y + k * dy)).fold(0.0, f32::max)
            })
            .collect()
    };
    let around = spread(&spread(&ink, 1, 0), 0, 1);
    let strength = color[3] as f32 / 255.0;
    let rgba = ink
        .iter()
        .zip(&around)
        .flat_map(|(i, a)| {
            let a = a * 0.75;
            let alpha = i + a * (1.0 - i);
            // Noir sous l'encre : la couleur ne garde que la part du texte.
            let c = |v: u8| if alpha > 0.0 { (v as f32 * i / alpha) as u8 } else { 0 };
            [c(color[0]), c(color[1]), c(color[2]), (alpha * strength * 255.0) as u8]
        })
        .collect();
    Some(Thumbnail { width: tw as u32, height: th as u32, rgba })
}
