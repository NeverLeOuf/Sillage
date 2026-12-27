//! Couleurs, polices et formes communes. Presque noir, pour ne pas éblouir à côté d'un jeu : le rouge
//! pour ce qui enregistre, le bleu du logo pour ce qui est choisi ou gardé.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x0c, 0x0e, 0x12);
pub const SIDE: Color32 = Color32::from_rgb(0x12, 0x15, 0x1a);
/// Bandes autour de l'écran : navigation et état.
pub const BAR: Color32 = Color32::from_rgb(0x08, 0x0a, 0x0d);
pub const FIELD: Color32 = Color32::from_rgb(0x0a, 0x0c, 0x10);
pub const CONTROL: Color32 = Color32::from_rgb(0x1b, 0x1f, 0x26);
pub const HOVER: Color32 = Color32::from_rgb(0x26, 0x2b, 0x34);
pub const LINE: Color32 = Color32::from_rgb(0x1f, 0x23, 0x2b);
pub const EDGE: Color32 = Color32::from_rgb(0x39, 0x40, 0x4c);
pub const TEXT: Color32 = Color32::from_rgb(0xe9, 0xec, 0xf1);
pub const DIM: Color32 = Color32::from_rgb(0x96, 0x9e, 0xab);
pub const CHOSEN: Color32 = Color32::from_rgb(0x2b, 0x32, 0x3d);
pub const RED: Color32 = Color32::from_rgb(0xd9, 0x3a, 0x3f);
pub const RED_HOVER: Color32 = Color32::from_rgb(0xf0, 0x55, 0x58);
/// Le bleu du logo. Vif pour ce qu'on lit, foncé sous un texte blanc.
pub const ACCENT: Color32 = Color32::from_rgb(0x5b, 0xc4, 0xf5);
pub const KEEP: Color32 = Color32::from_rgb(0x14, 0x6c, 0x99);
pub const KEEP_HOVER: Color32 = Color32::from_rgb(0x1b, 0x80, 0xb3);
pub const KEPT: Color32 = Color32::from_rgb(0x10, 0x35, 0x4a);
/// Niveau d'un son.
pub const METER: Color32 = Color32::from_rgb(0x6d, 0x77, 0x87);
pub const AMBER: Color32 = Color32::from_rgb(0xf2, 0xb8, 0x3f);
pub const GREEN: Color32 = Color32::from_rgb(0x3f, 0xc0, 0x7a);

/// Trois rayons, et `ROUND` pour les pilules. Les écarts sont toujours 4, 8, 12, 16, 24, 32 ou 48.
pub const RADIUS: CornerRadius = CornerRadius::same(8);
pub const CARD: CornerRadius = CornerRadius::same(12);
pub const MODAL: CornerRadius = CornerRadius::same(16);
pub const ROUND: CornerRadius = CornerRadius::same(255);

/// Pictogrammes Phosphor. La police grasse les affiche pleins quand ils existent.
pub mod icon {
    pub const GAME: &str = "\u{E26E}";
    pub const MIC: &str = "\u{E326}";
    pub const MIC_OFF: &str = "\u{E328}";
    pub const SOUND: &str = "\u{E44A}";
    pub const SOUND_OFF: &str = "\u{E45A}";
    pub const VOICE: &str = "\u{E584}";
    pub const SCREEN: &str = "\u{E32E}";
    pub const WINDOW: &str = "\u{E5DA}";
    pub const FOLDER: &str = "\u{E256}";
    pub const PLAY: &str = "\u{E3D0}";
    pub const PAUSE: &str = "\u{E39E}";
    pub const MARK: &str = "\u{E244}";
    pub const PHOTO: &str = "\u{E10E}";
    pub const PLUS: &str = "\u{E3D4}";
    pub const UP: &str = "\u{E13C}";
    pub const CAMERA: &str = "\u{E4DA}";
    pub const IMAGE: &str = "\u{E2CA}";
    pub const TEXT: &str = "\u{E48A}";
    pub const CUT: &str = "\u{EAE0}";
    pub const RECORD: &str = "\u{E3EE}";
    pub const TRASH: &str = "\u{E4A6}";
    pub const PENCIL: &str = "\u{E3B4}";
    pub const DOWN: &str = "\u{E136}";
    pub const CLOSE: &str = "\u{E4F6}";
    pub const WARNING: &str = "\u{E4E0}";
    pub const EYE: &str = "\u{E220}";
    pub const EYE_OFF: &str = "\u{E224}";
    pub const SEARCH: &str = "\u{E30C}";
    pub const LIVE: &str = "\u{E0F2}";
    pub const DISK: &str = "\u{E2A0}";
    pub const FILM: &str = "\u{E792}";
    pub const CLIP: &str = "\u{E1A0}";
    pub const LINK: &str = "\u{E5DE}";
    pub const COPY: &str = "\u{E1CA}";
    pub const GEAR: &str = "\u{E272}";
    pub const LEFT: &str = "\u{E138}";
    pub const RIGHT: &str = "\u{E13A}";
    pub const DISCORD: &str = "\u{E61A}";
    pub const CAPTURE: &str = "\u{E58C}";
}

pub fn bold() -> FontFamily {
    FontFamily::Name("gras".into())
}

pub fn apply(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, data: &'static [u8]| {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(data)));
    };
    add("inter", include_bytes!("../../assets/Inter-Regular.ttf"));
    add("inter-gras", include_bytes!("../../assets/Inter-SemiBold.ttf"));
    add("icones", include_bytes!("../../assets/icones.ttf"));
    add("icones-pleines", include_bytes!("../../assets/icones-pleines.ttf"));
    // Les polices d'egui restent derrière, pour les titres de fenêtres aux caractères rares.
    let rest = fonts.families[&FontFamily::Proportional].clone();
    let family = |first: &[&str]| first.iter().map(|s| s.to_string()).chain(rest.clone()).collect::<Vec<_>>();
    fonts.families.insert(FontFamily::Proportional, family(&["inter", "icones"]));
    fonts.families.insert(bold(), family(&["inter-gras", "icones-pleines", "icones"]));
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(13.0)),
            (TextStyle::Button, FontId::proportional(13.0)),
            (TextStyle::Heading, FontId::new(17.0, bold())),
            (TextStyle::Monospace, FontId::monospace(12.0)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 4.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.icon_spacing = 8.0;
        s.spacing.menu_margin = Margin::same(4);
        s.spacing.slider_rail_height = 4.0;
        s.spacing.combo_width = 60.0;
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.4;
        s.animation_time = super::motion::MICRO;

        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = SIDE;
        v.window_stroke = Stroke::new(1.0, EDGE);
        v.window_corner_radius = MODAL;
        v.menu_corner_radius = CARD;
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = SIDE;
        v.weak_text_color = Some(DIM);
        v.selection.bg_fill = CHOSEN;
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.hyperlink_color = ACCENT;
        v.slider_trailing_fill = true;
        v.handle_shape = egui::style::HandleShape::Circle;
        v.warn_fg_color = AMBER;
        v.error_fg_color = RED_HOVER;
        for (w, fill, line, text) in [
            (&mut v.widgets.noninteractive, BG, LINE, TEXT),
            (&mut v.widgets.inactive, CONTROL, HOVER, TEXT),
            (&mut v.widgets.hovered, HOVER, EDGE, Color32::WHITE),
            (&mut v.widgets.active, CHOSEN, EDGE, Color32::WHITE),
            (&mut v.widgets.open, HOVER, EDGE, Color32::WHITE),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.0, text);
            w.corner_radius = RADIUS;
            w.expansion = 0.0;
        }
    });
}
