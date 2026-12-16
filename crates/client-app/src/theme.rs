use eframe::egui::{self, Color32, CornerRadius, FontId, Rect, Stroke, Ui};

pub const BG: Color32 = Color32::from_rgb(13, 15, 21);
pub const PANEL: Color32 = Color32::from_rgb(19, 22, 30);
pub const CARD: Color32 = Color32::from_rgb(28, 32, 44);
pub const CARD_HOVER: Color32 = Color32::from_rgb(38, 43, 60);
pub const ACCENT: Color32 = Color32::from_rgb(124, 108, 240);
pub const GREEN: Color32 = Color32::from_rgb(80, 220, 140);
pub const TEXT: Color32 = Color32::from_rgb(230, 232, 240);
pub const MUTED: Color32 = Color32::from_rgb(130, 137, 158);
pub const DANGER: Color32 = Color32::from_rgb(240, 100, 110);

pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = CARD;
    v.extreme_bg_color = BG;
    v.faint_bg_color = CARD;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.window_stroke = Stroke::new(1.0, CARD_HOVER);
    let r = CornerRadius::same(8);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, CARD);
    v.widgets.inactive.bg_fill = CARD;
    v.widgets.inactive.weak_bg_fill = CARD;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.hovered.bg_fill = CARD_HOVER;
    v.widgets.hovered.weak_bg_fill = CARD_HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    v.widgets.active.bg_fill = ACCENT;
    v.widgets.active.weak_bg_fill = ACCENT;
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(14.0, 8.0);
        s.spacing.interact_size.y = 32.0;
    });
}

const PALETTE: [Color32; 8] = [
    Color32::from_rgb(124, 108, 240),
    Color32::from_rgb(88, 166, 255),
    Color32::from_rgb(80, 200, 160),
    Color32::from_rgb(240, 170, 80),
    Color32::from_rgb(235, 110, 150),
    Color32::from_rgb(170, 130, 240),
    Color32::from_rgb(100, 200, 220),
    Color32::from_rgb(210, 200, 90),
];

pub fn color_for(name: &str) -> Color32 {
    let h = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    PALETTE[h as usize % PALETTE.len()]
}

/// Round avatar with the initial; a green ring when `speaking`.
pub fn avatar(ui: &mut Ui, name: &str, size: f32, speaking: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_avatar(ui, rect, name, speaking);
}

pub fn paint_avatar(ui: &Ui, rect: Rect, name: &str, speaking: bool) {
    let p = ui.painter();
    let c = rect.center();
    let r = rect.width() * 0.5;
    p.circle_filled(c, r - 2.0, color_for(name).gamma_multiply(0.85));
    if speaking {
        p.circle_stroke(c, r - 0.5, Stroke::new(2.0, GREEN));
    }
    let initial = name.chars().next().map_or('?', |c| c.to_ascii_uppercase()).to_string();
    p.text(c, egui::Align2::CENTER_CENTER, initial, FontId::proportional(r * 0.95), Color32::WHITE);
}
