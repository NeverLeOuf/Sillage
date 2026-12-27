//! Bibliothèque : les vidéos et les clips du dossier de Sillage.

use super::player::{Viewer, DISCORD_MB};
use super::theme::{self, icon};
use super::widgets::*;
use super::{system, thumbs, App};
use crate::engine::api::Command;
use crate::engine::play::strip;
use eframe::egui::{self, vec2, Align, Button, Color32, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

#[derive(Default)]
pub struct Videos {
    list: Vec<Video>,
    /// Dossier et dernières vidéos au moment de la lecture : s'ils changent, on relit.
    read_for: Option<[Option<PathBuf>; 5]>,
    reading: Option<mpsc::Receiver<Vec<Video>>>,
    /// Vidéos dont la vignette vient d'être faite.
    drawn: Option<mpsc::Receiver<PathBuf>>,
    search: String,
    filter: Filter,
    renaming: Option<(PathBuf, String)>,
    deleting: Option<PathBuf>,
    /// Vidéo ouverte dans le lecteur, à la place de la liste.
    pub open: Option<Viewer>,
    /// Dernière version légère et dernier passage gardé déjà vus.
    pub seen: [Option<PathBuf>; 2],
    /// Fichier tout juste écrit, annoncé jusqu'à ce qu'on ferme le message. Vrai : pour Discord.
    pub written: Option<(bool, PathBuf)>,
    error: Option<String>,
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Filter {
    #[default]
    All,
    Clips,
    Recordings,
}

struct Video {
    path: PathBuf,
    name: String,
    clip: bool,
    modified: SystemTime,
    bytes: u64,
    seconds: Option<f64>,
    image: Image,
}

#[derive(Default)]
enum Image {
    #[default]
    Unread,
    None,
    Ready(egui::TextureHandle),
}

/// Durée écrite dans l'en-tête `mvhd`, sans lire le reste du fichier.
fn duration(path: &Path) -> Option<f64> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut end = f.metadata().ok()?.len();
    let mut at = 0u64;
    while at + 8 <= end {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let (mut size, mut head) = (u32::from_be_bytes(h[..4].try_into().ok()?) as u64, 8);
        if size == 1 {
            f.read_exact(&mut h[8..]).ok()?;
            (size, head) = (u64::from_be_bytes(h[8..].try_into().ok()?), 16);
        } else if size == 0 {
            size = end - at;
        }
        if size < head {
            return None;
        }
        match &h[4..8] {
            b"moov" => (at, end) = (at + head, at + size),
            b"mvhd" => {
                let mut b = [0u8; 32];
                f.read_exact(&mut b).ok()?;
                let n = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as u64;
                let (scale, length) = if b[0] == 1 { (n(20), n(24) << 32 | n(28)) } else { (n(12), n(16)) };
                return (scale > 0).then_some(length as f64 / scale as f64);
            }
            _ => at += size,
        }
    }
    None
}

fn read(dir: &Path, busy: Option<PathBuf>) -> Vec<Video> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut list: Vec<Video> = entries
        .filter_map(|e| {
            let path = e.path();
            // La vidéo en cours d'écriture n'est pas encore lisible.
            if path.extension()? != "mp4" || Some(&path) == busy.as_ref() {
                return None;
            }
            let m = e.metadata().ok()?;
            let name = path.file_stem()?.to_string_lossy().into_owned();
            Some(Video {
                clip: name.starts_with("Clip"),
                name,
                modified: m.modified().ok()?,
                bytes: m.len(),
                seconds: duration(&path),
                image: Image::Unread,
                path,
            })
        })
        .collect();
    list.sort_by_key(|v| std::cmp::Reverse(v.modified));
    list
}

/// « à l'instant », « il y a 3 h », « il y a 12 j ».
fn ago(t: SystemTime) -> String {
    match t.elapsed().unwrap_or(Duration::ZERO).as_secs() {
        0..60 => "à l'instant".into(),
        s @ 60..3600 => format!("il y a {} min", s / 60),
        s @ 3600..86_400 => format!("il y a {} h", s / 3600),
        s => format!("il y a {} j", s / 86_400),
    }
}

/// Nom de fichier accepté par Linux et par Windows.
fn valid(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && !n.starts_with('.') && !n.ends_with('.') && !n.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
}

enum Act {
    Watch(PathBuf, String),
    /// Avec un autre programme.
    Open(PathBuf),
    /// Version légère de toute la vidéo.
    Share(PathBuf, f32),
    Reveal(PathBuf),
    Rename(PathBuf, String),
    Delete(PathBuf),
}

impl App {
    fn load_videos(&mut self, ctx: &egui::Context) {
        let folder = self.folder();
        let s = &self.state;
        let now = [Some(folder.clone()), s.last_clip.clone(), s.last_recording.clone(), s.last_export.clone(), s.last_share.clone()];
        let v = &mut self.videos;
        if let Some(list) = v.reading.as_ref().and_then(|r| r.try_recv().ok()) {
            (v.list, v.reading) = (list, None);
        }
        for path in v.drawn.iter().flat_map(|d| d.try_iter()) {
            v.list.iter_mut().filter(|x| x.path == path).for_each(|x| x.image = Image::Unread);
        }
        if v.reading.is_none() && v.read_for.as_ref() != Some(&now) {
            v.read_for = Some(now);
            let (tx, rx) = mpsc::channel();
            let (done, drawn) = mpsc::channel();
            (v.reading, v.drawn) = (Some(rx), Some(drawn));
            let (ctx, busy) = (ctx.clone(), self.state.recording.as_ref().map(|r| r.path.clone()));
            std::thread::spawn(move || {
                let list = read(&folder, busy);
                let bare: Vec<PathBuf> = list.iter().filter(|v| !thumbs::exists(&v.path)).map(|v| v.path.clone()).collect();
                let _ = tx.send(list);
                ctx.request_repaint();
                // Coupes et versions légères n'ont pas encore de vignette. On s'arrête si la liste est relue.
                for path in bare {
                    let made = strip(&path, 1, 270, |t| {
                        thumbs::save(&path, &t);
                        true
                    });
                    if made.is_ok() && done.send(path).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        }
    }

    pub fn videos_tab(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.load_videos(&ctx);
        if self.videos.open.is_some() {
            return self.viewer(ui);
        }
        let tool = egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(16, 0));
        egui::Panel::top("outils").exact_size(48.0).show_separator_line(false).frame(tool).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let all = [(Filter::All, "Tout"), (Filter::Clips, "Clips"), (Filter::Recordings, "Enregistrements")];
                segments(ui, &mut self.videos.filter, &all);
                ui.add(egui::TextEdit::singleline(&mut self.videos.search).hint_text(with_icon(icon::SEARCH, "Rechercher")).desired_width(220.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(with_icon(icon::FOLDER, "Ouvrir le dossier")).clicked() {
                        let folder = self.folder();
                        let _ = std::fs::create_dir_all(&folder);
                        system::open(folder);
                    }
                    let n = self.videos.list.len();
                    let total = self.videos.list.iter().map(|v| v.bytes).sum();
                    ui.label(small(format!("{n} vidéo{}, {}", if n > 1 { "s" } else { "" }, size(total))));
                });
            });
        });
        self.share_line(ui);
        if let Some(e) = self.videos.error.clone() {
            let closed = egui::Panel::top("erreur").frame(egui::Frame::new()).show(ui, |ui| banner(ui, icon::WARNING, theme::AMBER, &e)).inner;
            if closed {
                self.videos.error = None;
            }
        }
        let mut act = None;
        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(theme::BG)).show(ui, |ui| {
            let v = &mut self.videos;
            let can_share = self.state.share.is_none();
            let words = v.search.to_lowercase();
            let shown: Vec<usize> = (0..v.list.len())
                .filter(|&i| {
                    let x = &v.list[i];
                    (v.filter == Filter::All || (v.filter == Filter::Clips) == x.clip) && x.name.to_lowercase().contains(&words)
                })
                .collect();
            if shown.is_empty() {
                let text = match (v.reading.is_some(), v.list.is_empty()) {
                    (true, _) => "Lecture du dossier…",
                    (_, true) => "Vos enregistrements et vos clips apparaîtront ici.",
                    _ => "Aucune vidéo ne correspond.",
                };
                return centered(ui.painter(), ui.max_rect(), text, theme::DIM);
            }
            let (margin, space) = (16.0, 14.0);
            let width = ui.available_width() - 2.0 * margin - 8.0;
            let columns = ((width + space) / (230.0 + space)).floor().max(1.0) as usize;
            let card = (width - space * (columns - 1) as f32) / columns as f32;
            let height = card * 9.0 / 16.0 + 48.0;
            // Seules les lignes visibles sont dessinées : la liste peut être très longue.
            ui.spacing_mut().item_spacing.y = space;
            egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, height, shown.len().div_ceil(columns), |ui, rows| {
                for row in rows {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = space;
                        ui.add_space(margin);
                        for &i in shown.iter().skip(row * columns).take(columns) {
                            act = show_card(ui, &mut v.list[i], vec2(card, height), can_share).or(act.take());
                        }
                    });
                }
            });
        });
        match act {
            Some(Act::Open(p)) => system::open(p),
            Some(Act::Reveal(p)) => system::reveal(&p),
            Some(Act::Rename(p, n)) => self.videos.renaming = Some((p, n)),
            Some(Act::Delete(p)) => self.videos.deleting = Some(p),
            Some(Act::Watch(p, name)) => self.videos.open = Some(Viewer::open(&ctx, p, name, self.prefs.volume)),
            Some(Act::Share(path, end)) => self.send(Command::Share { path, start: 0.0, end, max_mb: DISCORD_MB }),
            None => {}
        }
        self.rename_box(&ctx);
        self.delete_box(&ctx);
    }

    fn rename_box(&mut self, ctx: &egui::Context) {
        let Some((path, mut name)) = self.videos.renaming.take() else { return };
        let mut done = false;
        let modal = dialog(egui::Id::unique("renommer")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Renommer la vidéo").heading());
            ui.add(egui::TextEdit::singleline(&mut name).desired_width(f32::INFINITY)).request_focus();
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ok = ui.add_enabled(valid(&name), Button::new("Renommer")).clicked();
                done = valid(&name) && (ok || ui.input(|i| i.key_pressed(egui::Key::Enter)));
                ui.button("Annuler").clicked()
            })
            .inner
        });
        if done {
            let new = path.with_file_name(format!("{}.mp4", name.trim()));
            if new == path {
                return;
            }
            let r = if new.exists() { Err("une vidéo porte déjà ce nom".into()) } else { std::fs::rename(&path, &new).map_err(|e| e.to_string()) };
            match r {
                Ok(()) => {
                    thumbs::rename(&path, &new);
                    self.videos.read_for = None;
                }
                Err(e) => self.videos.error = Some(format!("Vidéo non renommée : {e}.")),
            }
        } else if !modal.inner && !modal.should_close() {
            self.videos.renaming = Some((path, name));
        }
    }

    fn delete_box(&mut self, ctx: &egui::Context) {
        let Some(path) = self.videos.deleting.take() else { return };
        let mut sure = false;
        let modal = dialog(egui::Id::unique("supprimer")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Mettre cette vidéo à la corbeille ?").heading());
            ui.label(dim(path.file_name().unwrap_or_default().to_string_lossy()));
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                sure = strong(ui, "Mettre à la corbeille", theme::RED, theme::RED_HOVER, vec2(0.0, 28.0)).clicked();
                ui.button("Annuler").clicked()
            })
            .inner
        });
        if sure {
            match trash::delete(&path) {
                Ok(()) => {
                    thumbs::remove(&path);
                    self.videos.read_for = None;
                }
                Err(e) => self.videos.error = Some(format!("Vidéo non supprimée : {e}.")),
            }
        } else if !modal.inner && !modal.should_close() {
            self.videos.deleting = Some(path);
        }
    }
}

fn show_card(ui: &mut Ui, v: &mut Video, size: egui::Vec2, can_share: bool) -> Option<Act> {
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    if let Image::Unread = v.image {
        v.image = match thumbs::load(&v.path) {
            Some(i) => Image::Ready(ui.ctx().load_texture(&v.name, i, egui::TextureOptions::LINEAR)),
            None => Image::None,
        };
    }
    let name = v.name.clone();
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    let hover = r.hovered() || r.has_focus() || r.context_menu_opened();
    let picture = Rect::from_min_size(rect.min, vec2(size.x, size.x * 9.0 / 16.0));
    let p = ui.painter_at(rect);
    p.rect_filled(picture, 3, theme::FIELD);
    match &v.image {
        Image::Ready(t) => {
            let ratio = t.aspect_ratio();
            let fit = if ratio > 16.0 / 9.0 { vec2(picture.width(), picture.width() / ratio) } else { vec2(picture.height() * ratio, picture.height()) };
            let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            p.image(t.id(), Rect::from_center_size(picture.center(), fit), uv, Color32::WHITE);
        }
        _ => {
            p.text(picture.center(), egui::Align2::CENTER_CENTER, icon::FILM, egui::FontId::proportional(28.0), theme::EDGE);
        }
    }
    if hover {
        p.rect_stroke(picture, 3, Stroke::new(1.0, theme::DIM), StrokeKind::Inside);
        p.circle_filled(picture.center(), 18.0, Color32::from_black_alpha(170));
        p.text(picture.center(), egui::Align2::CENTER_CENTER, icon::PLAY, egui::FontId::new(18.0, theme::bold()), Color32::WHITE);
    }
    if let Some(s) = v.seconds {
        let text = p.layout_no_wrap(clock(s.round() as u64), egui::FontId::proportional(11.5), Color32::WHITE);
        let at = picture.right_bottom() - text.size() - vec2(9.0, 6.0);
        p.rect_filled(Rect::from_min_size(at, text.size()).expand2(vec2(4.0, 1.0)), 2, Color32::from_black_alpha(180));
        p.galley(at, text, Color32::WHITE);
    }
    let mut act = None;
    let below = Rect::from_min_max(picture.left_bottom() + vec2(0.0, 4.0), rect.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(below), |ui| {
        ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            // Les commandes gardent leur place, pour que le titre ne bouge pas au survol.
            let color = if hover || ui.rect_contains_pointer(rect) { theme::DIM } else { theme::EDGE };
            if icon_button(ui, icon::TRASH, color, "Mettre à la corbeille").clicked() {
                act = Some(Act::Delete(v.path.clone()));
            }
            if icon_button(ui, icon::PENCIL, color, "Renommer").clicked() {
                act = Some(Act::Rename(v.path.clone(), v.name.clone()));
            }
            if let Some(s) = v.seconds.filter(|_| can_share) {
                if icon_button(ui, icon::DISCORD, color, "Version légère, moins de 10 Mo, pour Discord").clicked() {
                    act = Some(Act::Share(v.path.clone(), s as f32));
                }
            }
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(&v.name).truncate());
                ui.label(small(format!("{}, {}", ago(v.modified), super::widgets::size(v.bytes))));
            });
        });
    });
    r.context_menu(|ui| {
        if ui.button(with_icon(icon::PLAY, "Lire et couper")).clicked() {
            act = Some(Act::Watch(v.path.clone(), v.name.clone()));
        }
        if let Some(s) = v.seconds.filter(|_| can_share) {
            if ui.button(with_icon(icon::DISCORD, "Version légère pour Discord")).clicked() {
                act = Some(Act::Share(v.path.clone(), s as f32));
            }
        }
        if ui.button(with_icon(icon::FILM, "Ouvrir avec un autre lecteur")).clicked() {
            act = Some(Act::Open(v.path.clone()));
        }
        if ui.button(with_icon(icon::FOLDER, "Montrer dans le dossier")).clicked() {
            act = Some(Act::Reveal(v.path.clone()));
        }
        if ui.button(with_icon(icon::PENCIL, "Renommer…")).clicked() {
            act = Some(Act::Rename(v.path.clone(), v.name.clone()));
        }
        if ui.button(with_icon(icon::TRASH, "Mettre à la corbeille…")).clicked() {
            act = Some(Act::Delete(v.path.clone()));
        }
    });
    if r.clicked() {
        act = Some(Act::Watch(v.path.clone(), v.name.clone()));
    }
    act
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(kind: &[u8], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes(), kind, body].concat()
    }

    #[test]
    fn reads_duration_after_the_images() {
        let mut head = [0u8; 100];
        head[12..16].copy_from_slice(&1000u32.to_be_bytes());
        head[16..20].copy_from_slice(&90_500u32.to_be_bytes());
        let file = [atom(b"ftyp", b"isom"), atom(b"mdat", &[7; 5000]), atom(b"moov", &atom(b"mvhd", &head))].concat();
        let path = std::env::temp_dir().join(format!("sillage-duree-{}.mp4", std::process::id()));
        std::fs::write(&path, file).unwrap();
        assert_eq!(duration(&path), Some(90.5));
        std::fs::write(&path, b"\0\0\0\x02moov").unwrap();
        assert_eq!(duration(&path), None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn refuses_names_windows_cannot_store() {
        assert!(valid("Ace sur Mirage"));
        for n in ["", "  ", "a/b", "quoi ?", ".caché", "fin."] {
            assert!(!valid(n), "{n}");
        }
    }
}
