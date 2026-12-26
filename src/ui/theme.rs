//! Couleurs, polices et formes communes. Un outil sobre : des gris neutres, le rouge pour ce qui
//! enregistre, le bleu pour ce qu'on garde.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Stroke, TextStyle};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x1d, 0x1e, 0x20);
pub const BAR: Color32 = Color32::from_rgb(0x2a, 0x2b, 0x2e);
pub const SIDE: Color32 = Color32::from_rgb(0x24, 0x25, 0x28);
pub const FIELD: Color32 = Color32::from_rgb(0x18, 0x19, 0x1b);
pub const CONTROL: Color32 = Color32::from_rgb(0x34, 0x36, 0x3a);
pub const HOVER: Color32 = Color32::from_rgb(0x3f, 0x41, 0x46);
pub const LINE: Color32 = Color32::from_rgb(0x3a, 0x3c, 0x41);
pub const EDGE: Color32 = Color32::from_rgb(0x4a, 0x4d, 0x53);
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe7, 0xe9);
pub const DIM: Color32 = Color32::from_rgb(0xa7, 0xaa, 0xb0);
pub const CHOSEN: Color32 = Color32::from_rgb(0x4a, 0x54, 0x60);
pub const RED: Color32 = Color32::from_rgb(0xc9, 0x36, 0x3b);
pub const RED_HOVER: Color32 = Color32::from_rgb(0xd9, 0x45, 0x4a);
pub const KEEP: Color32 = Color32::from_rgb(0x2a, 0x64, 0x96);
pub const KEEP_HOVER: Color32 = Color32::from_rgb(0x33, 0x75, 0xad);
pub const KEPT: Color32 = Color32::from_rgb(0x23, 0x4a, 0x6b);
pub const AMBER: Color32 = Color32::from_rgb(0xe8, 0xb3, 0x39);
pub const GREEN: Color32 = Color32::from_rgb(0x4c, 0xaf, 0x6a);

pub const RADIUS: CornerRadius = CornerRadius::same(4);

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
    pub const STOP: &str = "\u{E46C}";
    pub const RECORD: &str = "\u{E3EE}";
    pub const TRASH: &str = "\u{E4A6}";
    pub const PENCIL: &str = "\u{E3B4}";
    pub const DOWN: &str = "\u{E136}";
    pub const CLOSE: &str = "\u{E4F6}";
    pub const WARNING: &str = "\u{E4E0}";
    pub const INFO: &str = "\u{E2CE}";
    pub const EYE: &str = "\u{E220}";
    pub const EYE_OFF: &str = "\u{E224}";
    pub const SEARCH: &str = "\u{E30C}";
    pub const LIVE: &str = "\u{E0F2}";
    pub const DISK: &str = "\u{E2A0}";
    pub const FILM: &str = "\u{E792}";
    pub const CLIP: &str = "\u{E1A0}";
    pub const LINK: &str = "\u{E5DE}";
    pub const COPY: &str = "\u{E1CA}";
}

pub fn bold() -> FontFamily {
    FontFamily::Name("gras".into())
}

pub fn apply(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, data: &'static [u8]| {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(data)));
    };
    add("noto", include_bytes!("../../assets/NotoSans-Regular.ttf"));
    add("noto-gras", include_bytes!("../../assets/NotoSans-Bold.ttf"));
    add("icones", include_bytes!("../../assets/icones.ttf"));
    add("icones-pleines", include_bytes!("../../assets/icones-pleines.ttf"));
    // Les polices d'egui restent derrière, pour les titres de fenêtres aux caractères rares.
    let rest = fonts.families[&FontFamily::Proportional].clone();
    let family = |first: &[&str]| first.iter().map(|s| s.to_string()).chain(rest.clone()).collect::<Vec<_>>();
    fonts.families.insert(FontFamily::Proportional, family(&["noto", "icones"]));
    fonts.families.insert(bold(), family(&["noto-gras", "icones-pleines", "icones"]));
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Body, FontId::proportional(13.0)),
            (TextStyle::Button, FontId::proportional(13.0)),
            (TextStyle::Heading, FontId::new(15.0, bold())),
            (TextStyle::Monospace, FontId::monospace(12.0)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.icon_spacing = 8.0;
        s.spacing.menu_margin = Margin::same(4);
        s.spacing.slider_rail_height = 4.0;
        s.spacing.combo_width = 60.0;
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.4;
        s.animation_time = 0.08;

        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = SIDE;
        v.window_stroke = Stroke::new(1.0, EDGE);
        v.window_corner_radius = CornerRadius::same(6);
        v.menu_corner_radius = RADIUS;
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = SIDE;
        v.weak_text_color = Some(DIM);
        v.selection.bg_fill = CHOSEN;
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.hyperlink_color = Color32::from_rgb(0x7f, 0xb4, 0xe0);
        v.slider_trailing_fill = true;
        v.handle_shape = egui::style::HandleShape::Circle;
        v.warn_fg_color = AMBER;
        v.error_fg_color = RED_HOVER;
        for (w, fill, line, text) in [
            (&mut v.widgets.noninteractive, BG, LINE, TEXT),
            (&mut v.widgets.inactive, CONTROL, LINE, TEXT),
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
