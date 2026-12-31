//! Matte-graphite eframe/egui theme tokens and reusable UI helpers.
//!
//! All colors, rounding, spacing, and widget state styling for the desktop
//! front-end live here so the toolbar, modals, status bar, and procedural
//! phone shell share one calm, low-glare palette.

use eframe::egui::epaint::Shadow;
use eframe::egui::{
    self, Color32, FontFamily, FontId, Label, Margin, RichText, Rounding, Stroke, TextStyle, Ui,
    Vec2, WidgetText,
};

// ---------------------------------------------------------------------------
// Palette tokens
// ---------------------------------------------------------------------------

/// Main application canvas behind the phone body / framebuffer.
pub const CANVAS: Color32 = Color32::from_rgb(0x11, 0x13, 0x17);
/// Toolbar, status bar, and modal window surface.
pub const PANEL: Color32 = Color32::from_rgb(0x17, 0x1A, 0x20);
/// Raised cards, buttons, and section surfaces.
pub const CARD: Color32 = Color32::from_rgb(0x1E, 0x22, 0x2A);
/// Subtle recessed toolbar sub-strip surface.
pub const SUBBAR: Color32 = Color32::from_rgb(0x13, 0x16, 0x1B);
/// Hovered controls and list rows.
pub const HOVER: Color32 = Color32::from_rgb(0x2B, 0x31, 0x3C);
/// Hairline borders.
pub const BORDER: Color32 = Color32::from_rgb(0x2A, 0x30, 0x3B);
/// Brighter hairline for hovered outlines.
pub const BORDER_HOVER: Color32 = Color32::from_rgb(0x3A, 0x44, 0x55);
/// Primary text.
pub const TEXT: Color32 = Color32::from_rgb(0xE6, 0xE9, 0xEF);
/// Secondary / muted text.
pub const MUTED: Color32 = Color32::from_rgb(0x8E, 0x98, 0xA8);
/// Primary accent.
pub const PRIMARY: Color32 = Color32::from_rgb(0x3B, 0x82, 0xF6);
/// Primary accent on hover.
pub const PRIMARY_HOVER: Color32 = Color32::from_rgb(0x4F, 0x90, 0xFA);
/// Primary accent while pressed.
pub const PRIMARY_ACTIVE: Color32 = Color32::from_rgb(0x2E, 0x6E, 0xDF);
/// Success accent.
pub const SUCCESS: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
/// Danger accent (muted enough for fills and strokes).
pub const DANGER: Color32 = Color32::from_rgb(0xDC, 0x4C, 0x46);
/// Warning accent.
pub const WARNING: Color32 = Color32::from_rgb(0xEA, 0xB3, 0x08);

/// Slightly darker sunken input / table surface.
pub const INPUT_BG: Color32 = Color32::from_rgb(0x0F, 0x11, 0x16);
/// Alternating table row tint.
pub const ROW_ALT: Color32 = Color32::from_rgb(0x1B, 0x1F, 0x27);
/// Nested compact card fill.
pub const NESTED_CARD: Color32 = Color32::from_rgb(0x1A, 0x1E, 0x25);
/// Soft primary-tinted selection and highlight (premultiplied).
pub const PRIMARY_TINT: Color32 = Color32::from_rgba_premultiplied(13, 30, 56, 0x3A);

fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

// ---------------------------------------------------------------------------
// Theme installation
// ---------------------------------------------------------------------------

/// Install the matte-graphite palette and spacing on an egui context.
///
/// Call once at GUI start-up (safe to call again; it rebuilds from the
/// existing style so user font scaling is preserved).
pub fn apply(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.text_styles.insert(
        TextStyle::Body,
        FontId::new(13.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(13.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(11.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(11.5, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(17.0, FontFamily::Proportional),
    );

    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.5);
    style.spacing.window_margin = Margin::symmetric(16.0, 14.0);
    style.spacing.menu_margin = Margin::same(8.0);
    style.spacing.interact_size = Vec2::new(60.0, 28.0);
    style.spacing.scroll.bar_width = 8.0;
    style.interaction.tooltip_delay = 0.35;

    let v = &mut style.visuals;
    v.dark_mode = true;
    v.override_text_color = None;
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.window_stroke = Stroke::new(1.0_f32, BORDER);
    v.window_rounding = Rounding::same(10.0);
    v.menu_rounding = Rounding::same(8.0);
    v.window_shadow = Shadow {
        offset: Vec2::new(0.0, 10.0),
        blur: 28.0,
        spread: 0.0,
        color: Color32::from_black_alpha(120),
    };
    v.popup_shadow = Shadow {
        offset: Vec2::new(0.0, 6.0),
        blur: 18.0,
        spread: 0.0,
        color: Color32::from_black_alpha(110),
    };
    v.window_highlight_topmost = true;
    v.extreme_bg_color = INPUT_BG;
    v.faint_bg_color = ROW_ALT;
    v.code_bg_color = CARD;
    v.hyperlink_color = PRIMARY_HOVER;
    v.warn_fg_color = WARNING;
    v.error_fg_color = DANGER;
    v.text_cursor = Stroke::new(1.5_f32, PRIMARY_HOVER);
    v.selection.bg_fill = Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x70);
    v.selection.stroke = Stroke::new(1.0_f32, PRIMARY);
    v.striped = true;
    v.slider_trailing_fill = true;

    v.widgets.noninteractive.bg_fill = CARD;
    v.widgets.noninteractive.weak_bg_fill = PANEL;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.noninteractive.rounding = Rounding::same(8.0);
    v.widgets.noninteractive.expansion = 0.0;

    v.widgets.inactive.bg_fill = INPUT_BG;
    v.widgets.inactive.weak_bg_fill = CARD;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.rounding = Rounding::same(6.0);
    v.widgets.inactive.expansion = 0.0;

    v.widgets.hovered.bg_fill = Color32::from_rgb(0x1C, 0x20, 0x28);
    v.widgets.hovered.weak_bg_fill = HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_HOVER);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0xF4, 0xF6, 0xFA));
    v.widgets.hovered.rounding = Rounding::same(6.0);
    v.widgets.hovered.expansion = 0.0;

    v.widgets.active.bg_fill = Color32::from_rgb(0x24, 0x3F, 0x6E);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x24, 0x3F, 0x6E);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, PRIMARY);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.active.rounding = Rounding::same(6.0);
    v.widgets.active.expansion = 0.0;

    v.widgets.open.bg_fill = Color32::from_rgb(0x1C, 0x20, 0x28);
    v.widgets.open.weak_bg_fill = HOVER;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, PRIMARY);
    v.widgets.open.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.open.rounding = Rounding::same(6.0);
    v.widgets.open.expansion = 0.0;

    ctx.set_style(style);
}

// ---------------------------------------------------------------------------
// Button helpers
// ---------------------------------------------------------------------------

fn style_button_states(
    ui: &mut Ui,
    idle_fill: Color32,
    hover_fill: Color32,
    active_fill: Color32,
    idle_stroke: Color32,
    hover_stroke: Color32,
    active_stroke: Color32,
    idle_fg: Color32,
    hover_fg: Color32,
    active_fg: Color32,
) {
    let w = &mut ui.visuals_mut().widgets;
    for (state, fill, stroke, fg) in [
        (&mut w.inactive, idle_fill, idle_stroke, idle_fg),
        (&mut w.hovered, hover_fill, hover_stroke, hover_fg),
        (&mut w.active, active_fill, active_stroke, active_fg),
        (&mut w.open, hover_fill, hover_stroke, hover_fg),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0_f32, stroke);
        state.fg_stroke = Stroke::new(1.0_f32, fg);
        state.rounding = Rounding::same(6.0);
    }
}

/// Accented primary action button (`Save & Reboot`, `Package & Attach…`).
pub fn primary_button(ui: &mut Ui, text: impl Into<WidgetText>) -> egui::Response {
    let text = text.into();
    ui.scope(|ui| {
        style_button_states(
            ui,
            PRIMARY,
            PRIMARY_HOVER,
            PRIMARY_ACTIVE,
            Color32::from_rgb(0x2D, 0x6B, 0xD8),
            Color32::from_rgb(0x86, 0xB8, 0xFF),
            Color32::from_rgb(0xA8, 0xCB, 0xFF),
            Color32::WHITE,
            Color32::WHITE,
            Color32::WHITE,
        );
        ui.add(egui::Button::new(text).wrap(false))
    })
    .inner
}

/// Muted danger action button with clean contrast.
pub fn danger_button(ui: &mut Ui, text: impl Into<WidgetText>) -> egui::Response {
    let text = text.into();
    ui.scope(|ui| {
        style_button_states(
            ui,
            Color32::from_rgb(0x3A, 0x20, 0x23),
            Color32::from_rgb(0x52, 0x26, 0x27),
            Color32::from_rgb(0x7A, 0x2D, 0x2B),
            Color32::from_rgb(0x6A, 0x30, 0x2F),
            Color32::from_rgb(0xB0, 0x42, 0x3C),
            DANGER,
            Color32::from_rgb(0xF5, 0xBC, 0xB7),
            Color32::from_rgb(0xFF, 0xE3, 0xDF),
            Color32::WHITE,
        );
        ui.add(egui::Button::new(text).wrap(false))
    })
    .inner
}

/// Compact muted-danger button used for dense row actions (`Remove`, `Delete`).
pub fn danger_small_button(ui: &mut Ui, text: impl Into<WidgetText>) -> egui::Response {
    let text = text.into();
    ui.scope(|ui| {
        style_button_states(
            ui,
            Color32::from_rgb(0x35, 0x20, 0x23),
            Color32::from_rgb(0x4D, 0x27, 0x28),
            Color32::from_rgb(0x76, 0x2C, 0x2A),
            Color32::from_rgb(0x5C, 0x2C, 0x2D),
            Color32::from_rgb(0xA0, 0x3D, 0x38),
            DANGER,
            Color32::from_rgb(0xEE, 0xB0, 0xAB),
            Color32::from_rgb(0xFF, 0xE0, 0xDC),
            Color32::WHITE,
        );
        ui.add(
            egui::Button::new(text)
                .small()
                .wrap(false)
                .min_size(Vec2::new(0.0, 24.0)),
        )
    })
    .inner
}

/// Compact selectable pill (mode radios, image-size presets).
pub fn pill_toggle(ui: &mut Ui, text: impl Into<WidgetText>, selected: bool) -> egui::Response {
    let text = text.into();
    ui.scope(|ui| {
        if selected {
            style_button_states(
                ui,
                Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x44),
                Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x66),
                Color32::from_rgba_unmultiplied(0x3B, 0x82, 0xF6, 0x8A),
                PRIMARY,
                PRIMARY_HOVER,
                PRIMARY_HOVER,
                Color32::from_rgb(0xDC, 0xEA, 0xFF),
                Color32::WHITE,
                Color32::WHITE,
            );
        } else {
            style_button_states(
                ui,
                Color32::from_rgb(0x1B, 0x1F, 0x26),
                HOVER,
                Color32::from_rgb(0x24, 0x2A, 0x34),
                BORDER,
                BORDER_HOVER,
                PRIMARY,
                Color32::from_rgb(0xC9, 0xD0, 0xDC),
                TEXT,
                TEXT,
            );
        }
        ui.add(
            egui::Button::new(text)
                .small()
                .wrap(false)
                .min_size(Vec2::new(0.0, 26.0)),
        )
    })
    .inner
}

/// Accented toggle button (e.g. toolbar `Body: ON/OFF`).
pub fn accent_toggle_button(ui: &mut Ui, text: impl Into<WidgetText>, on: bool) -> egui::Response {
    if on {
        primary_button(ui, text)
    } else {
        ui.add(egui::Button::new(text).wrap(false))
    }
}

/// Small colored pill badge (`S1`/`S2`, `ok`/`missing`, origin tags).
pub fn badge(ui: &mut Ui, text: impl Into<String>, fg: Color32, fill: Color32) -> egui::Response {
    let text = text.into();
    egui::Frame::none()
        .fill(fill)
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(6.0, 2.0))
        .show(ui, |ui| {
            ui.add(
                Label::new(RichText::new(text).size(10.5).color(fg).strong())
                    .selectable(false)
                    .wrap(false),
            )
        })
        .inner
}

// ---------------------------------------------------------------------------
// Cards + banners
// ---------------------------------------------------------------------------

/// Stretch card content to the frame's already margin-shrunk inner width.
/// This deliberately never adds margins/borders back into the requested width.
fn fill_inner_width(ui: &mut Ui) {
    let inner_width = ui.max_rect().width();
    if inner_width.is_finite() && inner_width > 0.0 {
        ui.set_min_width(inner_width);
    }
}

/// Small inline status pill used in the bottom telemetry bar (`label` + monospace `value`).
pub fn status_metric(ui: &mut Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add(
            Label::new(RichText::new(label).size(10.0).color(Color32::from_rgb(0x6D, 0x77, 0x87)).strong())
                .selectable(false)
                .wrap(false),
        );
        ui.add(
            Label::new(RichText::new(value).monospace().size(11.0).color(TEXT))
                .selectable(false)
                .wrap(false),
        );
    });
}

/// Subtle uppercase micro-label used in toolbar groups.
pub fn group_label(ui: &mut Ui, text: &str) {
    ui.add(
        Label::new(
            RichText::new(text)
                .size(10.0)
                .color(Color32::from_rgb(0x73, 0x7D, 0x8E))
                .strong(),
        )
        .selectable(false)
        .wrap(false),
    );
}

/// Rounded matte card with a muted section title.
pub fn section_card<R>(
    ui: &mut Ui,
    title: &str,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::Frame::none()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .rounding(Rounding::same(9.0))
        .inner_margin(Margin::symmetric(14.0, 10.0))
        .show(ui, |ui| {
            fill_inner_width(ui);
            if !title.is_empty() {
                ui.add(
                    Label::new(RichText::new(title).size(11.0).color(MUTED).strong())
                        .selectable(false),
                );
                ui.add_space(6.0);
            }
            add_contents(ui)
        })
        .inner
}

/// Compact nested card for dense sub-rows.
pub fn nested_card<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::none()
        .fill(NESTED_CARD)
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(0x26, 0x2C, 0x36)))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::same(9.0))
        .show(ui, |ui| {
            fill_inner_width(ui);
            add_contents(ui)
        })
        .inner
}

/// Severity of an inline status banner.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BannerKind {
    Error,
    Warning,
    Info,
    Success,
}

/// Subtle tinted inline banner with hairline border and wrapped text.
pub fn status_banner(ui: &mut Ui, kind: BannerKind, text: &str) -> egui::Response {
    let (accent, fg, icon) = match kind {
        BannerKind::Error => (
            DANGER,
            Color32::from_rgb(0xF6, 0xB6, 0xB1),
            "⚠",
        ),
        BannerKind::Warning => (
            WARNING,
            Color32::from_rgb(0xF1, 0xD9, 0x95),
            "⚠",
        ),
        BannerKind::Info => (
            PRIMARY,
            Color32::from_rgb(0xBF, 0xD7, 0xFC),
            "i",
        ),
        BannerKind::Success => (
            SUCCESS,
            Color32::from_rgb(0xA9, 0xE8, 0xBF),
            "✔",
        ),
    };
    let fill = with_alpha(accent, 0x24);
    let border = with_alpha(accent, 0x78);
    egui::Frame::none()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(10.0, 7.0))
        .show(ui, |ui| {
            fill_inner_width(ui);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(Label::new(RichText::new(icon).color(accent).strong()).selectable(false));
                ui.add(Label::new(RichText::new(text).color(fg)).wrap(true).selectable(false));
            });
        })
        .response
}

pub fn error_banner(ui: &mut Ui, text: &str) -> egui::Response {
    status_banner(ui, BannerKind::Error, text)
}

pub fn warning_banner(ui: &mut Ui, text: &str) -> egui::Response {
    status_banner(ui, BannerKind::Warning, text)
}

pub fn info_banner(ui: &mut Ui, text: &str) -> egui::Response {
    status_banner(ui, BannerKind::Info, text)
}

pub fn success_banner(ui: &mut Ui, text: &str) -> egui::Response {
    status_banner(ui, BannerKind::Success, text)
}

/// Colored badge tones used for mode and file-status pills.
pub const BADGE_OK_FG: Color32 = Color32::from_rgb(0x9A, 0xE6, 0xB4);
pub const BADGE_OK_BG: Color32 = Color32::from_rgba_premultiplied(6, 37, 18, 0x30);
pub const BADGE_ERROR_FG: Color32 = Color32::from_rgb(0xF5, 0xAD, 0xA8);
pub const BADGE_ERROR_BG: Color32 = Color32::from_rgba_premultiplied(45, 16, 14, 0x34);
pub const BADGE_NEUTRAL_FG: Color32 = Color32::from_rgb(0xA9, 0xB4, 0xC5);
pub const BADGE_NEUTRAL_BG: Color32 = Color32::from_rgb(0x27, 0x2D, 0x38);
pub const BADGE_INFO_FG: Color32 = Color32::from_rgb(0xB8, 0xD4, 0xFF);
pub const BADGE_INFO_BG: Color32 = Color32::from_rgba_premultiplied(13, 28, 52, 0x36);
pub const BADGE_WARN_FG: Color32 = Color32::from_rgb(0xF1, 0xD3, 0x8A);
pub const BADGE_WARN_BG: Color32 = Color32::from_rgba_premultiplied(44, 34, 2, 0x30);
