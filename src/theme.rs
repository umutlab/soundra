//! Colours and spacing. The palette follows a backlit VU meter: warm amber on
//! graphite, with the usual green/amber/red level zones.

use eframe::egui::{self, Color32, CornerRadius, FontId, Stroke, TextStyle};

pub const BACKGROUND: Color32 = Color32::from_rgb(0x19, 0x1a, 0x1e);
pub const PANEL: Color32 = Color32::from_rgb(0x22, 0x24, 0x29);
pub const RAISED: Color32 = Color32::from_rgb(0x30, 0x33, 0x3a);
pub const LINE: Color32 = Color32::from_rgb(0x3b, 0x3e, 0x46);
pub const TEXT: Color32 = Color32::from_rgb(0xec, 0xe9, 0xe2);
pub const DIM: Color32 = Color32::from_rgb(0xa3, 0xa3, 0xa6);
pub const AMBER: Color32 = Color32::from_rgb(0xff, 0xb3, 0x47);
pub const GREEN: Color32 = Color32::from_rgb(0x6c, 0xc5, 0x7c);
pub const RED: Color32 = Color32::from_rgb(0xff, 0x73, 0x66);
/// Row and selection background behind normal text.
const AMBER_DARK: Color32 = Color32::from_rgb(0x4d, 0x3a, 0x1e);

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(15.0)),
            (TextStyle::Button, FontId::proportional(14.5)),
            (TextStyle::Heading, FontId::proportional(20.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(11.0, 6.0);
        style.spacing.interact_size.y = 28.0;
        style.interaction.selectable_labels = false;

        let v = &mut style.visuals;
        v.panel_fill = BACKGROUND;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.extreme_bg_color = Color32::from_rgb(0x12, 0x13, 0x16);
        v.faint_bg_color = Color32::from_rgb(0x1e, 0x1f, 0x24);
        v.hyperlink_color = AMBER;
        v.warn_fg_color = AMBER;
        v.error_fg_color = RED;
        v.selection.bg_fill = AMBER_DARK;
        v.selection.stroke = Stroke::new(1.0, AMBER);
        v.slider_trailing_fill = true;
        let radius = CornerRadius::same(5);
        for (w, fill, text) in [
            (&mut v.widgets.noninteractive, PANEL, TEXT),
            (&mut v.widgets.inactive, RAISED, TEXT),
            (&mut v.widgets.hovered, LINE, Color32::WHITE),
            (&mut v.widgets.active, AMBER_DARK, Color32::WHITE),
            (&mut v.widgets.open, LINE, TEXT),
        ] {
            w.corner_radius = radius;
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.fg_stroke = Stroke::new(1.0, text);
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, DIM);
        v.widgets.active.bg_stroke = Stroke::new(1.0, AMBER);
    });
}
