//! Chimcast's look: a neutral graphite base, hairline borders, soft shadows,
//! and one warm gold accent (from the Chimbita brand) saved for what matters:
//! Go Live, the selection, and active states.

use egui::epaint::text::{FontData, FontDefinitions, FontFamily};
use egui::{Color32, CornerRadius, Margin, Shadow, Stroke};

pub const BG: Color32 = Color32::from_rgb(0x0D, 0x0E, 0x12);
/// The left rail, a shade off the background.
pub const RAIL: Color32 = Color32::from_rgb(0x10, 0x11, 0x16);
pub const PANEL: Color32 = Color32::from_rgb(0x13, 0x14, 0x1A);
pub const CARD: Color32 = Color32::from_rgb(0x17, 0x19, 0x20);
pub const RAISED: Color32 = Color32::from_rgb(0x21, 0x23, 0x2C);
pub const HOVER: Color32 = Color32::from_rgb(0x2A, 0x2D, 0x38);
pub const BORDER: Color32 = Color32::from_rgb(0x28, 0x2B, 0x35);
pub const TEXT: Color32 = Color32::from_rgb(0xEC, 0xED, 0xF0);
pub const WEAK: Color32 = Color32::from_rgb(0x8B, 0x8F, 0x9B);
/// Brand gold: primary actions and selection.
pub const ACCENT: Color32 = Color32::from_rgb(0xE9, 0xB9, 0x49);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0xF6, 0xD0, 0x72);
pub const GOLD_LIGHT: Color32 = Color32::from_rgb(0xFF, 0xE3, 0x9A);
pub const GOLD_DEEP: Color32 = Color32::from_rgb(0xB0, 0x80, 0x12);
/// Dark text that reads on gold.
pub const ON_GOLD: Color32 = Color32::from_rgb(0x24, 0x18, 0x02);
/// Voice / "on mic" / healthy.
pub const MINT: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
pub const LIVE: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);
pub const GOOD: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
pub const WARN: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);

pub const RADIUS: u8 = 10;

/// Font family for headings and buttons that need weight.
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn apply(ctx: &egui::Context) {
    fonts(ctx);
    ctx.style_mut_of(egui::Theme::Dark, style);
    ctx.style_mut_of(egui::Theme::Light, style);
    ctx.set_theme(egui::Theme::Dark);
}

/// Uses Windows' own Segoe UI (regular and semibold) when it's there: it's
/// crisper than egui's built-in font and costs nothing in the exe. The
/// built-in fonts stay as fallbacks for any glyph Segoe lacks.
fn fonts(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    let load = |file: &str| std::fs::read(dir.join(file)).ok();
    let regular = load("segoeui.ttf");
    let semi = load("seguisb.ttf").or_else(|| load("segoeuib.ttf"));
    let fallback = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if let Some(bytes) = regular {
        defs.font_data
            .insert("segoe".into(), FontData::from_owned(bytes).into());
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe".into());
    }
    let mut semi_family = fallback;
    if let Some(bytes) = semi {
        defs.font_data
            .insert("segoe-semibold".into(), FontData::from_owned(bytes).into());
        semi_family.insert(0, "segoe-semibold".into());
    } else if defs.font_data.contains_key("segoe") {
        semi_family.insert(0, "segoe".into());
    }
    defs.families.insert(semibold(), semi_family);
    ctx.set_fonts(defs);
}

fn style(s: &mut egui::Style) {
    use egui::{FontId, TextStyle};
    s.text_styles = [
        (TextStyle::Small, FontId::proportional(11.5)),
        (TextStyle::Body, FontId::proportional(14.0)),
        (TextStyle::Button, FontId::proportional(14.0)),
        (TextStyle::Heading, FontId::new(20.0, semibold())),
        (TextStyle::Monospace, FontId::monospace(12.5)),
    ]
    .into();

    let sp = &mut s.spacing;
    sp.item_spacing = egui::vec2(8.0, 7.0);
    sp.button_padding = egui::vec2(12.0, 6.0);
    sp.interact_size.y = 28.0;
    sp.window_margin = Margin::same(16);
    sp.menu_margin = Margin::same(8);
    sp.slider_rail_height = 5.0;
    sp.scroll.bar_width = 6.0;
    sp.scroll.floating = true;

    let v = &mut s.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(14);
    v.window_shadow = Shadow {
        offset: [0, 12],
        blur: 32,
        spread: 0,
        color: Color32::from_black_alpha(150),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    v.menu_corner_radius = CornerRadius::same(RADIUS);
    v.extreme_bg_color = BG;
    v.faint_bg_color = CARD;
    v.code_bg_color = BG;
    v.hyperlink_color = ACCENT_HOVER;
    v.warn_fg_color = WARN;
    v.error_fg_color = Color32::from_rgb(0xF8, 0x71, 0x71);
    v.selection.bg_fill = ACCENT.gamma_multiply(0.32);
    v.selection.stroke = Stroke::new(1.0, GOLD_LIGHT);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.6 };
    v.text_cursor.stroke = Stroke::new(2.0, ACCENT);

    let r = CornerRadius::same(8);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = CARD;
    w.noninteractive.weak_bg_fill = CARD;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = RAISED;
    w.inactive.weak_bg_fill = RAISED;
    w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = r;

    w.hovered.bg_fill = HOVER;
    w.hovered.weak_bg_fill = HOVER;
    w.hovered.bg_stroke = Stroke::new(1.0, ACCENT.gamma_multiply(0.55));
    w.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;

    // Pressed and toggled-on widgets: gold with dark text.
    w.active.bg_fill = ACCENT;
    w.active.weak_bg_fill = ACCENT;
    w.active.bg_stroke = Stroke::new(1.0, GOLD_LIGHT);
    w.active.fg_stroke = Stroke::new(1.5, ON_GOLD);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;

    w.open.bg_fill = RAISED;
    w.open.weak_bg_fill = RAISED;
    w.open.bg_stroke = Stroke::new(1.0, ACCENT.gamma_multiply(0.55));
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = r;
}

/// Soft drop shadow under cards and the preview.
pub fn card_shadow() -> Shadow {
    Shadow {
        offset: [0, 6],
        blur: 20,
        spread: 0,
        color: Color32::from_black_alpha(110),
    }
}

/// A small rounded label, e.g. a status-bar stat or a source type.
pub fn chip(
    ui: &mut egui::Ui,
    text: impl Into<String>,
    fg: Color32,
    bg: Color32,
) -> egui::Response {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).size(11.5));
        })
        .response
}

/// A status chip with a coloured dot in front.
pub fn dot_chip(ui: &mut egui::Ui, text: impl Into<String>, dot: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (r, _) = ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 3.5, dot);
                ui.label(egui::RichText::new(text).color(WEAK).size(11.5));
            });
        })
        .response
}
