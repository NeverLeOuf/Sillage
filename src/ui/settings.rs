//! Écran des réglages.

use super::motion;
use super::theme::{self, icon};
use super::widgets::*;
use super::{system, App};
use crate::engine::api::*;
use eframe::egui::{self, vec2, Button, RichText, Ui};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Default, PartialEq, Clone, Copy)]
pub enum Section {
    #[default]
    Video,
    Sound,
    Clips,
    Stream,
    Keys,
    App,
    Check,
}

#[derive(Default)]
pub struct Page {
    pub section: Section,
    show_key: bool,
    /// Tel qu'on vient de le changer ici.
    autostart: Option<bool>,
    error: Option<String>,
    listed: Option<Instant>,
    /// Action dont on attend la nouvelle touche.
    key: Option<Action>,
    folder: Option<mpsc::Receiver<Option<PathBuf>>>,
}

impl App {
    pub fn settings_tab(&mut self, ui: &mut Ui) {
        let side = egui::Frame::new().fill(theme::SIDE).inner_margin(egui::Margin::same(8));
        egui::Panel::left("rubriques").exact_size(184.0).show_separator_line(false).resizable(false).frame(side).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let slider = Slider::new(ui, "rubrique");
            let mut place = egui::Rect::NOTHING;
            for (s, name) in [
                (Section::Video, "Image"),
                (Section::Sound, "Son"),
                (Section::Clips, "Clips"),
                (Section::Stream, "Direct"),
                (Section::Keys, "Touches"),
                (Section::App, "Application"),
                (Section::Check, "Tester mon PC"),
            ] {
                let on = self.settings.section == s;
                let color = theme::DIM.lerp_to_gamma(theme::TEXT, lit(ui, ui.scope_id().with(name), on));
                let b = Button::new((RichText::new(name).color(color), egui::Atom::grow())).fill(egui::Color32::TRANSPARENT).stroke(egui::Stroke::NONE).min_size(vec2(ui.available_width(), 32.0));
                let r = motion::press(ui, |ui| {
                    ui.spacing_mut().button_padding.x = 12.0;
                    ui.add(b)
                });
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, name));
                if r.clicked() {
                    self.settings.section = s;
                    self.settings.show_key = false;
                }
                if self.settings.section == s {
                    place = r.rect;
                }
            }
            slider.show(ui, ui.max_rect().min, place, theme::RADIUS, theme::CONTROL);
        });
        let page = egui::Frame::new().inner_margin(egui::Margin::symmetric(32, 24));
        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(theme::BG)).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                page.show(ui, |ui| {
                    ui.set_max_width(700.0);
                    match self.settings.section {
                        Section::Video => self.video_settings(ui),
                        Section::Sound => self.sound_settings(ui),
                        Section::Clips => self.clip_settings(ui),
                        Section::Stream => self.stream_settings(ui),
                        Section::Keys => self.key_settings(ui),
                        Section::App => self.app_settings(ui),
                        Section::Check => self.check_page(ui),
                    }
                });
            });
        });
    }

    fn video_settings(&mut self, ui: &mut Ui) {
        ui.heading("Image");
        if self.active() {
            ui.label(small("Ces réglages s'appliqueront au prochain démarrage de la capture."));
        }
        ui.add_space(8.0);
        ui.scope(|ui| {
            ui.set_max_width(460.0);
            self.mode_box(ui);
        });
        ui.add_space(12.0);
        ui.label(small("Compétitif demande le moins de travail à la carte graphique. AV1 et HEVC donnent des fichiers plus petits que H.264 pour la même image, mais H.264 se lit partout."));
    }

    fn sound_settings(&mut self, ui: &mut Ui) {
        ui.heading("Son");
        ui.add_space(8.0);
        // Les micros et les programmes changent : la liste est relue tant que cette page est ouverte.
        if self.settings.listed.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            self.settings.listed = Some(Instant::now());
            self.send(Command::ListSound);
        }
        ui.ctx().request_repaint_after(Duration::from_secs(3));
        let d = &mut self.draft;
        setting(ui, "Micro", "", |ui| {
            let name = match &d.mic {
                None => "Celui du système".into(),
                Some(id) => self.state.mics.iter().find(|m| m.id == *id).map_or("Micro débranché".into(), |m| m.name.clone()),
            };
            select(ui, "micro", 250.0, name, |ui| {
                ui.selectable_value(&mut d.mic, None, "Celui du système");
                for m in &self.state.mics {
                    ui.selectable_value(&mut d.mic, Some(m.id.clone()), &m.name);
                }
            });
        });
        setting(ui, "Réduire le bruit du micro", "Retire le ventilateur et le clavier.", |ui| switch(ui, &mut d.mic_denoise, "Réduire le bruit du micro"));
        let help = "Le micro reste fermé tant que la touche « Maintenir pour parler » n'est pas enfoncée.";
        setting(ui, "Appuyer pour parler", help, |ui| switch(ui, &mut d.push_to_talk, "Appuyer pour parler"));
        let help = "Le programme placé sur la piste Discord. Il doit jouer un son pour apparaître ici.";
        setting(ui, "Application vocale", help, |ui| {
            const AUTO: &str = "Reconnue toute seule";
            let shown = d.voice_app.clone().unwrap_or(AUTO.into());
            select(ui, "voix", 250.0, shown, |ui| {
                ui.selectable_value(&mut d.voice_app, None, AUTO);
                for a in &self.state.sound_apps {
                    ui.selectable_value(&mut d.voice_app, Some(a.clone()), a);
                }
            });
        });
        let help = "Le mélange reste la première piste. Les autres servent au montage, par exemple pour retirer Discord.";
        setting(ui, "Une piste par source dans le fichier", help, |ui| switch(ui, &mut self.draft.separate_tracks, "Pistes séparées"));
        ui.add_space(8.0);
        ui.scope(|ui| {
            ui.set_max_width(380.0);
            self.sound_box(ui);
        });
    }

    fn clip_settings(&mut self, ui: &mut Ui) {
        ui.heading("Clips");
        ui.add_space(8.0);
        setting(ui, "Durée gardée en mémoire", "Rien n'est écrit sur le disque tant que vous ne gardez pas un clip.", |ui| {
            select(ui, "durée", 110.0, span(self.draft.clip_seconds), |ui| {
                for s in [15, 30, 60, 120, 180, 300] {
                    ui.selectable_value(&mut self.draft.clip_seconds, s, span(s));
                }
            });
        });
        setting(ui, "Touche pour garder un clip", "Marche dans le jeu, sans rien y injecter.", |ui| {
            if ui.link("Changer").clicked() {
                self.settings.section = Section::Keys;
            }
            match self.state.key(Action::Clip) {
                Some(k) => ui.label(title(k)),
                None => ui.label(RichText::new("Aucune").color(theme::AMBER)),
            }
        });
        setting(ui, "Activer les derniers instants à l'ouverture", "Utilise la dernière source choisie.", |ui| {
            switch(ui, &mut self.prefs.replay_at_start, "Activer à l'ouverture")
        });
    }

    fn stream_settings(&mut self, ui: &mut Ui) {
        ui.heading("Direct");
        ui.add_space(8.0);
        let d = &mut self.draft;
        setting(ui, "Plateforme", "", |ui| {
            segments(ui, &mut d.service, &[(Service::Twitch, "Twitch"), (Service::YouTube, "YouTube"), (Service::Kick, "Kick"), (Service::Custom, "Autre serveur")], None)
        });
        if super::capture::needs_url(d.service) {
            let help = if d.service == Service::Kick { "Kick la donne à côté de la clé." } else { "Elle commence par rtmp:// ou rtmps://" };
            setting(ui, "Adresse du serveur", help, |ui| {
                ui.add(egui::TextEdit::singleline(&mut d.stream_url).desired_width(300.0))
            });
        }
        let page = match d.service {
            Service::Twitch => Some("https://dashboard.twitch.tv/settings/stream"),
            Service::YouTube => Some("https://studio.youtube.com/channel/UC/livestreaming"),
            Service::Kick => Some("https://dashboard.kick.com/channel/stream"),
            Service::Custom => None,
        };
        setting(ui, "Clé de stream", "Gardée sur ce PC seulement. Ne la montrez à personne.", |ui| {
            let (i, help) = if self.settings.show_key { (icon::EYE_OFF, "Cacher la clé") } else { (icon::EYE, "Montrer la clé") };
            if icon_button(ui, i, theme::DIM, help).clicked() {
                self.settings.show_key = !self.settings.show_key;
            }
            ui.add(egui::TextEdit::singleline(&mut d.stream_key).password(!self.settings.show_key).desired_width(270.0));
        });
        // Une clé collée arrive souvent avec un espace ou un retour à la ligne.
        if d.stream_key.contains(char::is_whitespace) {
            d.stream_key.retain(|c| !c.is_whitespace());
        }
        if let Some(p) = page {
            if ui.link(with_icon(icon::LINK, "Trouver ma clé")).clicked() {
                system::open(p);
            }
            ui.add_space(8.0);
        }
        let help = match &self.state.stream_plan {
            Some(p) if d.stream_auto => format!("Choisi pour vous : {}.", super::capture::plan_text(p)),
            _ => "Sillage choisit la taille et le débit selon la plateforme et votre connexion.".into(),
        };
        setting(ui, "Réglage automatique", &help, |ui| switch(ui, &mut d.stream_auto, "Réglage automatique"));
        if d.stream_auto {
            self.upload_test(ui);
            if self.draft.service == Service::Twitch {
                self.stream_test(ui);
            }
            return;
        }
        let help = match d.service {
            Service::Twitch => "6 000 kb/s recommandés, en H.264. Gardez une marge : la moitié de votre débit montant au plus.",
            Service::YouTube => "12 000 kb/s recommandés en 1080p, avec l'encodeur choisi dans Image.",
            Service::Kick => "8 000 kb/s au plus, en H.264. Gardez une marge : la moitié de votre débit montant au plus.",
            Service::Custom => "En H.264. Demandez au serveur le débit qu'il accepte.",
        };
        setting(ui, "Débit", help, |ui| ui.add(egui::DragValue::new(&mut d.stream_kbps).range(500..=50_000).speed(50).suffix(" kb/s")));
        if self.draft.service == Service::Twitch {
            self.stream_test(ui);
        }
    }

    fn upload_test(&mut self, ui: &mut Ui) {
        let up = self.state.upload.clone().unwrap_or_default();
        let help = "Dix secondes. Envoie des données vides à un serveur public de Cloudflare.";
        setting(ui, "Mesurer ma connexion", help, |ui| {
            if ui.add_enabled(!up.running && !self.active(), Button::new("Mesurer")).on_disabled_hover_text("À faire quand rien ne tourne.").clicked() {
                self.send(Command::TestUpload);
            }
            if up.running {
                waiting(ui);
            }
            match &up.error {
                Some(e) => ui.label(small(e).color(theme::AMBER)),
                None if up.kbps > 0 => ui.label(title(format!("{:.0} Mb/s en envoi", up.kbps as f32 / 1000.0))),
                None => ui.label(small("Jamais mesurée")),
            };
        });
    }

    fn stream_test(&mut self, ui: &mut Ui) {
        let test = self.state.stream_test.clone();
        let running = test.as_ref().is_some_and(|t| t.running);
        let ready = !running && !self.draft.stream_key.is_empty() && self.state.source.is_some() && self.state.stream.is_none() && !self.state.busy;
        setting(ui, "Tester la connexion", "Envoie 15 secondes à Twitch sans passer en direct : personne ne voit rien.", |ui| {
            if ui.add_enabled(ready, Button::new("Tester")).on_disabled_hover_text("Il faut une clé, une source, et aucun direct en cours.").clicked() {
                self.send(Command::TestStream);
            }
            if running {
                waiting(ui);
            }
        });
        if let Some(t) = test {
            let (color, text) = if t.running {
                (theme::DIM, format!("Envoi en cours, {} kb/s", t.kbps))
            } else if t.ok {
                (theme::GREEN, format!("La connexion suit : {} kb/s, sans perte.", t.kbps))
            } else {
                (theme::AMBER, format!("La connexion ne suit pas : {} kb/s, {} image{} non envoyée{}. Baissez le débit.", t.kbps, t.dropped, plural(t.dropped), plural(t.dropped)))
            };
            ui.label(RichText::new(text).color(color));
        }
    }

    fn key_settings(&mut self, ui: &mut Ui) {
        ui.heading("Touches");
        let text = if cfg!(windows) {
            "Elles marchent dans les jeux. Cliquez sur une touche pour la changer, Échap pour annuler."
        } else {
            "Elles marchent dans les jeux. Elles se changent dans les raccourcis de votre bureau, à la ligne Sillage."
        };
        ui.label(dim(text));
        ui.add_space(8.0);
        for a in Action::ALL {
            let works = self.state.key(a).map(String::from);
            if cfg!(not(windows)) {
                setting(ui, a.name(), "", |ui| match works {
                    Some(k) => ui.label(title(k)),
                    None => ui.label(small("Aucune")),
                });
                continue;
            }
            let wanted = self.draft.keys.get(&a).cloned();
            let waiting = self.settings.key == Some(a);
            let taken = wanted.is_some() && works.is_none() && !waiting;
            setting(ui, a.name(), if taken { "Déjà prise par un autre logiciel : choisissez-en une autre." } else { "" }, |ui| {
                let text = if waiting { "Appuyez, par exemple Alt+F8" } else { wanted.as_deref().unwrap_or("Aucune") };
                let color = if waiting { theme::ACCENT } else if taken { theme::AMBER } else { theme::TEXT };
                if wide(ui, RichText::new(text).color(color), vec2(180.0, 28.0)).clicked() {
                    self.settings.key = Some(a);
                }
                if wanted.is_some() && icon_button(ui, icon::CLOSE, theme::DIM, "Retirer cette touche").clicked() {
                    self.draft.keys.remove(&a);
                }
            });
            if waiting {
                match ui.input(|i| pressed(i, a)) {
                    Some(None) => self.settings.key = None,
                    Some(Some(k)) => {
                        // Une touche ne sert qu'à une action : la dernière choisie l'emporte.
                        self.draft.keys.retain(|_, v| *v != k);
                        self.draft.keys.insert(a, k);
                        self.settings.key = None;
                    }
                    None => {}
                }
            }
        }
        #[cfg(not(windows))]
        ui.label(small("Vous pouvez aussi associer une touche du bureau aux commandes « sillage clip », « sillage enregistrer » et « sillage stream »."));
    }

    fn app_settings(&mut self, ui: &mut Ui) {
        ui.heading("Application");
        ui.add_space(8.0);
        if let Some(rx) = &self.settings.folder {
            match rx.try_recv() {
                Ok(f) => {
                    if f.is_some() {
                        self.draft.folder = f;
                    }
                    self.settings.folder = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.settings.folder = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let folder = self.folder();
        setting(ui, "Dossier des vidéos", &folder.display().to_string(), |ui| {
            if ui.add_enabled(self.settings.folder.is_none(), Button::new("Changer…")).clicked() {
                let (tx, rx) = mpsc::channel();
                self.settings.folder = Some(rx);
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = tx.send(rfd::FileDialog::new().set_title("Dossier des vidéos").set_directory(folder).pick_folder());
                    ctx.request_repaint();
                });
            }
            if self.draft.folder.is_some() && ui.button("Par défaut").clicked() {
                self.draft.folder = None;
            }
        });
        let mut limited = self.draft.max_gb.is_some();
        let help = "Au-delà, Sillage efface pour de bon les vidéos les plus anciennes, clips compris. Celles que vous avez renommées sont gardées.";
        setting(ui, "Limiter la place des vidéos", help, |ui| {
            if switch(ui, &mut limited, "Limiter la place").changed() {
                self.draft.max_gb = limited.then_some(200);
            }
            if let Some(gb) = &mut self.draft.max_gb {
                ui.add(egui::DragValue::new(gb).range(5..=100_000).suffix(" Go"));
            }
        });
        let help = "L'icône près de l'horloge permet de rouvrir la fenêtre ou de quitter. La fenêtre fermée n'utilise ni le processeur ni la carte graphique.";
        setting(ui, "Continuer quand je ferme la fenêtre", help, |ui| switch(ui, &mut self.prefs.background, "Continuer en fond"));
        let help = if cfg!(windows) {
            "Un mot en haut de l'écran pendant deux secondes, quand une touche a marché. Rien n'est injecté dans le jeu, et la vidéo ne le montre pas. Invisible en plein écran exclusif."
        } else {
            "Un mot affiché par le bureau pendant deux secondes, quand une touche a marché. Rien n'est injecté dans le jeu. Une vidéo de tout l'écran le montre."
        };
        setting(ui, "Confirmer en jeu", help, |ui| switch(ui, &mut self.prefs.toast, "Confirmer en jeu"));
        let help = "Pour surveiller l'image sur un second écran. Cinq images par seconde : la carte graphique travaille un peu plus pendant le jeu.";
        setting(ui, "Garder l'aperçu pendant le jeu", help, |ui| switch(ui, &mut self.prefs.second_screen, "Garder l'aperçu pendant le jeu"));
        let system = self.shared.calm.load(std::sync::atomic::Ordering::Relaxed);
        let help = if system { "Votre système le demande déjà : les animations sont coupées." } else { "Tout s'affiche d'un coup. Sillage suit aussi le réglage de votre système." };
        ui.add_enabled_ui(!system, |ui| {
            let mut calm = self.prefs.calm || system;
            if setting(ui, "Réduire les animations", help, |ui| switch(ui, &mut calm, "Réduire les animations")).changed() {
                self.prefs.calm = calm;
            }
        });
        let mut auto = self.settings.autostart.or(self.shared.autostart.get().copied()).unwrap_or(false);
        let r = setting(ui, "Lancer Sillage avec ma session", "Il démarre sans ouvrir de fenêtre.", |ui| switch(ui, &mut auto, "Lancer avec la session"));
        if r.changed() {
            match system::set_autostart(auto) {
                Ok(()) => (self.settings.autostart, self.settings.error) = (Some(auto), None),
                Err(e) => self.settings.error = Some(format!("Réglage refusé : {e}")),
            }
        }
        if let Some(e) = &self.settings.error {
            ui.label(RichText::new(e).color(theme::AMBER));
        }
        ui.add_space(8.0);
        ui.label(small(format!("Sillage {}", env!("CARGO_PKG_VERSION"))));
    }

    fn check_page(&mut self, ui: &mut Ui) {
        ui.heading("Tester mon PC");
        ui.label(dim("Essaie chaque encodeur sur votre carte graphique, pendant environ 40 secondes."));
        ui.add_space(8.0);
        let running = self.state.check.as_ref().is_some_and(|c| c.running);
        ui.horizontal(|ui| {
            if ui.add_enabled(!running && !self.active() && !self.state.busy, Button::new("Lancer le test")).clicked() {
                self.send(Command::Check);
            }
            if let Some(c) = self.state.check.as_ref().filter(|c| !c.running && !c.lines.is_empty()) {
                if ui.button(with_icon(icon::COPY, "Copier le résultat")).clicked() {
                    ui.ctx().copy_text(c.lines.join("\n"));
                }
            }
            if running {
                waiting(ui);
            }
            if self.active() {
                ui.label(small("Arrêtez d'abord l'enregistrement, les clips et le direct."));
            }
        });
        if let Some(c) = &self.state.check {
            ui.add_space(8.0);
            egui::Frame::new().fill(theme::FIELD).inner_margin(12).corner_radius(theme::CARD).show(ui, |ui| {
                ui.set_width(ui.available_width());
                for l in &c.lines {
                    ui.label(RichText::new(l).monospace());
                }
            });
        }
    }
}

/// Touche enfoncée, écrite comme le moteur la lit. `Some(None)` : abandon.
fn pressed(i: &egui::InputState, a: Action) -> Option<Option<String>> {
    let (key, m) = i.events.iter().find_map(|e| match e {
        egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
        _ => None,
    })?;
    if key == egui::Key::Escape {
        return Some(None);
    }
    // Seule, une lettre deviendrait impossible à taper partout ailleurs.
    let typed = key.name().len() == 1 || key == egui::Key::Space;
    if typed && a != Action::Talk && !m.ctrl && !m.alt {
        return None;
    }
    combo(key, m).map(Some)
}

fn combo(key: egui::Key, m: egui::Modifiers) -> Option<String> {
    let name = key.name();
    // Seule la touche principale a besoin d'un nom que le moteur connaît.
    let known = ["Space", "Insert", "Home", "End", "PageUp", "PageDown"].contains(&name);
    let letter = name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric());
    let function = name.strip_prefix('F').is_some_and(|n| n.parse::<u32>().is_ok());
    if !(known || letter || function) {
        return None;
    }
    let parts = [(m.ctrl, "Ctrl"), (m.alt, "Alt"), (m.shift, "Maj")];
    Some(parts.iter().filter(|p| p.0).map(|p| p.1).chain([name]).collect::<Vec<_>>().join("+"))
}

#[cfg(test)]
#[test]
fn keys_are_written_as_the_engine_reads_them() {
    use egui::{Key, Modifiers};
    assert_eq!(combo(Key::F10, Modifiers::ALT).as_deref(), Some("Alt+F10"));
    assert_eq!(combo(Key::Num5, Modifiers::CTRL | Modifiers::SHIFT).as_deref(), Some("Ctrl+Maj+5"));
    assert_eq!(combo(Key::Enter, Modifiers::NONE), None);
}
