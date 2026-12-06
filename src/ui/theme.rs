//! Obsidian Studio design tokens, typography, and `egui::Visuals` setup
//! aligned with `DESIGN.md` (Stitch project `1692724346766791162`).

use std::sync::{Arc, OnceLock};

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke};

// ── Surface & Neutral Hierarchy ──────────────────────────────────────────────
pub const SURFACE_LOWEST: Color32 = Color32::from_rgb(12, 14, 17); // #0c0e11
pub const SURFACE: Color32 = Color32::from_rgb(17, 19, 23); // #111317
pub const STATUS_BORDER: Color32 = Color32::from_rgb(38, 41, 48); // #262930
pub const SURFACE_LOW: Color32 = Color32::from_rgb(26, 28, 31); // #1a1c1f
pub const SURFACE_CONTAINER: Color32 = Color32::from_rgb(30, 32, 35); // #1e2023
pub const SURFACE_HIGH: Color32 = Color32::from_rgb(40, 42, 45); // #282a2d
pub const SURFACE_HIGHEST: Color32 = Color32::from_rgb(51, 53, 56); // #333538

pub const OUTLINE_VARIANT: Color32 = Color32::from_rgb(60, 74, 66); // #3c4a42
pub const OUTLINE_VARIANT_SUBTLE: Color32 = Color32::from_rgba_premultiplied(36, 44, 40, 153);
pub const OUTLINE: Color32 = Color32::from_rgb(134, 148, 138); // #86948a
pub const ON_SURFACE_VARIANT: Color32 = Color32::from_rgb(187, 202, 191); // #bbcabf
pub const ON_SURFACE: Color32 = Color32::from_rgb(226, 226, 230); // #e2e2e6

// ── Semantic & Vendor Accents ────────────────────────────────────────────────
pub const PRIMARY: Color32 = Color32::from_rgb(78, 222, 163); // #4edea3
pub const PRIMARY_CONTAINER: Color32 = Color32::from_rgb(16, 185, 129); // #10b981
pub const PRIMARY_CONTAINER_HOVER: Color32 = Color32::from_rgb(34, 204, 145);
pub const ON_PRIMARY: Color32 = Color32::from_rgb(0, 56, 36); // #003824
pub const ON_PRIMARY_CONTAINER: Color32 = Color32::from_rgb(0, 66, 43); // #00422b
pub const PRIMARY_TINT_BG: Color32 = Color32::from_rgba_premultiplied(9, 24, 18, 28);
pub const PRIMARY_TINT_BORDER: Color32 = Color32::from_rgba_premultiplied(34, 96, 70, 110);

pub const ERROR: Color32 = Color32::from_rgb(255, 180, 171); // #ffb4ab
pub const REJECT: Color32 = Color32::from_rgb(252, 124, 120); // #fc7c78
pub const DANGER_RED: Color32 = Color32::from_rgb(239, 68, 68); // #ef4444
pub const REJECT_TINT_BG: Color32 = Color32::from_rgba_premultiplied(32, 16, 15, 32);
pub const REJECT_TINT_BORDER: Color32 = Color32::from_rgba_premultiplied(101, 50, 48, 102);

pub const AMBER: Color32 = Color32::from_rgb(245, 158, 11); // #f59e0b
pub const AMBER_DARK_BG: Color32 = Color32::from_rgb(69, 26, 3); // #451a03
pub const AMBER_CARD_BG: Color32 = Color32::from_rgba_premultiplied(15, 10, 1, 16);
pub const AMBER_BORDER: Color32 = Color32::from_rgba_premultiplied(98, 63, 4, 102);

pub const CANON_BLUE: Color32 = Color32::from_rgb(59, 130, 246); // #3b82f6
pub const OLYMPUS_CYAN: Color32 = Color32::from_rgb(6, 182, 212); // #06b6d4

// ── 6-Tier Focus Sharpness & Heatmap Spectrum (Section C / D) ────────────────
pub const SHARP_PEAK: Color32 = Color32::from_rgb(56, 189, 248); // #38bdf8 · Sky Blue
pub const SHARP_OPTIMAL: Color32 = Color32::from_rgb(163, 230, 53); // #a3e635 · Lime
pub const SHARP_ACCEPTABLE: Color32 = Color32::from_rgb(250, 204, 21); // #facc15 · Yellow
pub const SHARP_SOFT: Color32 = Color32::from_rgb(251, 146, 60); // #fb923c · Light Orange
pub const SHARP_DIFF_SOFT: Color32 = Color32::from_rgb(249, 115, 22); // #f97316 · Deep Orange
pub const SHARP_OOF: Color32 = Color32::from_rgb(239, 68, 68); // #ef4444 · Red

/// Maps a `0..=100` sharpness percentage to the 6-tier Section C color spectrum.
#[inline]
pub fn sharpness_tier_color(pct: u8) -> Color32 {
    match pct {
        90.. => SHARP_PEAK,
        75.. => SHARP_OPTIMAL,
        60.. => SHARP_ACCEPTABLE,
        45.. => SHARP_SOFT,
        30.. => SHARP_DIFF_SOFT,
        _ => SHARP_OOF,
    }
}

pub const BADGE_SCRIM: Color32 = Color32::from_rgba_premultiplied(10, 12, 15, 218);
pub const MODAL_SCRIM: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 168);

// ── Layout Constants ─────────────────────────────────────────────────────────
pub const TOP_BAR_HEIGHT: f32 = 44.0;
pub const STATUS_BAR_HEIGHT: f32 = 28.0;
pub const FILMSTRIP_HEIGHT: f32 = 96.0;
pub const INSPECTOR_WIDTH: f32 = 360.0;

pub fn popup_shadow() -> Shadow {
    Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(150),
    }
}

fn family_inter_medium() -> FontFamily {
    static FAMILY: OnceLock<FontFamily> = OnceLock::new();
    FAMILY
        .get_or_init(|| FontFamily::Name(Arc::from("inter-medium")))
        .clone()
}

fn family_inter_semibold() -> FontFamily {
    static FAMILY: OnceLock<FontFamily> = OnceLock::new();
    FAMILY
        .get_or_init(|| FontFamily::Name(Arc::from("inter-semibold")))
        .clone()
}

fn family_mono_medium() -> FontFamily {
    static FAMILY: OnceLock<FontFamily> = OnceLock::new();
    FAMILY
        .get_or_init(|| FontFamily::Name(Arc::from("mono-medium")))
        .clone()
}

pub fn font_inter_medium(size: f32) -> FontId {
    FontId::new(size, family_inter_medium())
}

pub fn font_inter_semibold(size: f32) -> FontId {
    FontId::new(size, family_inter_semibold())
}

pub fn font_mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

pub fn font_mono_medium(size: f32) -> FontId {
    FontId::new(size, family_mono_medium())
}

pub fn apply_obsidian_theme(ctx: &egui::Context) {
    // 1. Register bundled Inter & JetBrains Mono fonts while keeping egui defaults as fallback.
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter-regular".to_owned(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        "inter-medium".to_owned(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Inter-Medium.ttf"
        ))),
    );
    fonts.font_data.insert(
        "inter-semibold".to_owned(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Inter-SemiBold.ttf"
        ))),
    );
    fonts.font_data.insert(
        "jbmono-regular".to_owned(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/JetBrainsMono-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        "jbmono-medium".to_owned(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/JetBrainsMono-Medium.ttf"
        ))),
    );

    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
        prop.insert(0, "inter-regular".to_owned());
    }
    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        mono.insert(0, "jbmono-regular".to_owned());
    }

    let mut inter_med = vec!["inter-medium".to_owned(), "inter-regular".to_owned()];
    if let Some(prop) = fonts.families.get(&FontFamily::Proportional) {
        inter_med.extend(prop.iter().skip(1).cloned());
    }
    fonts
        .families
        .insert(family_inter_medium(), inter_med);

    let mut inter_semi = vec!["inter-semibold".to_owned(), "inter-medium".to_owned()];
    if let Some(prop) = fonts.families.get(&FontFamily::Proportional) {
        inter_semi.extend(prop.iter().skip(1).cloned());
    }
    fonts
        .families
        .insert(family_inter_semibold(), inter_semi);

    let mut mono_med = vec!["jbmono-medium".to_owned(), "jbmono-regular".to_owned()];
    if let Some(mono) = fonts.families.get(&FontFamily::Monospace) {
        mono_med.extend(mono.iter().skip(1).cloned());
    }
    fonts
        .families
        .insert(family_mono_medium(), mono_med);

    ctx.set_fonts(fonts);

    // 2. Apply Obsidian Studio visuals.
    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.override_text_color = Some(ON_SURFACE);
    visuals.panel_fill = SURFACE;
    visuals.window_fill = SURFACE_LOW;
    visuals.window_stroke = Stroke::new(1.0_f32, OUTLINE_VARIANT);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.window_shadow = popup_shadow();
    visuals.popup_shadow = popup_shadow();
    visuals.extreme_bg_color = SURFACE_LOWEST;
    visuals.faint_bg_color = SURFACE_LOW;
    visuals.code_bg_color = SURFACE_LOWEST;
    visuals.warn_fg_color = AMBER;
    visuals.error_fg_color = REJECT;
    visuals.hyperlink_color = PRIMARY;

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(16, 185, 129, 72);
    visuals.selection.stroke = Stroke::new(1.0_f32, PRIMARY);

    let cr6 = CornerRadius::same(6);
    visuals.widgets.noninteractive.bg_fill = SURFACE_CONTAINER;
    visuals.widgets.noninteractive.weak_bg_fill = SURFACE_CONTAINER;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, OUTLINE_VARIANT);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, ON_SURFACE_VARIANT);
    visuals.widgets.noninteractive.corner_radius = cr6;

    visuals.widgets.inactive.bg_fill = SURFACE_CONTAINER;
    visuals.widgets.inactive.weak_bg_fill = SURFACE_CONTAINER;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, OUTLINE_VARIANT);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, ON_SURFACE);
    visuals.widgets.inactive.corner_radius = cr6;

    visuals.widgets.hovered.bg_fill = SURFACE_HIGH;
    visuals.widgets.hovered.weak_bg_fill = SURFACE_HIGH;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, OUTLINE);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, ON_SURFACE);
    visuals.widgets.hovered.corner_radius = cr6;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = SURFACE_HIGH;
    visuals.widgets.active.weak_bg_fill = SURFACE_HIGH;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, PRIMARY);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, PRIMARY);
    visuals.widgets.active.corner_radius = cr6;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = SURFACE_HIGH;
    visuals.widgets.open.weak_bg_fill = SURFACE_HIGH;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, PRIMARY);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, ON_SURFACE);
    visuals.widgets.open.corner_radius = cr6;

    ctx.set_visuals(visuals);

    // 3. Apply typography scale & spacing.
    ctx.style_mut(|style| {
        style
            .text_styles
            .insert(egui::TextStyle::Heading, font_inter_semibold(16.0));
        style
            .text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, font_inter_medium(12.0));
        style
            .text_styles
            .insert(egui::TextStyle::Small, FontId::proportional(11.0));
        style
            .text_styles
            .insert(egui::TextStyle::Monospace, font_mono(12.0));
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.combo_width = 110.0;
        style.spacing.scroll = egui::style::ScrollStyle::thin();
        style.interaction.selectable_labels = false;
    });
}
