//! Design tokens and style installation.
//!
//! Light is the default theme (NFR-005). The token set below is the single
//! source of truth for colour, type scale, spacing and radius; panels read it
//! through [`Palette`] instead of hard-coding colours, so a mode switch
//! repaints the whole UI consistently.
//!
//! Deliberately absent, per NFR-004: gradients, shadows, decorative icons,
//! more than one accent plus the three status colours, and any animation that
//! is not state feedback.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, Style,
};

/// Spacing scale: 4 / 8 / 12 / 16 / 24.
pub mod space {
    pub const XS: f32 = 4.0;
    pub const SM: f32 = 8.0;
    pub const MD: f32 = 12.0;
    pub const LG: f32 = 16.0;
    #[allow(dead_code)]
    pub const XL: f32 = 24.0;
}

/// Type scale (spec 6.2).
pub mod font {
    pub const APP_TITLE: f32 = 18.0;
    pub const SECTION: f32 = 15.0;
    pub const BODY: f32 = 14.0;
    pub const SECONDARY: f32 = 12.0;
    pub const BADGE: f32 = 11.0;
    pub const MONO: f32 = 13.0;
}

pub const RADIUS: u8 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

impl Mode {
    pub fn toggled(self) -> Self {
        match self {
            Mode::Light => Mode::Dark,
            Mode::Dark => Mode::Light,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Mode::Light => "浅色",
            Mode::Dark => "深色",
        }
    }
}

/// Semantic colour tokens for one mode.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg_window: Color32,
    pub bg_panel: Color32,
    pub bg_hover: Color32,
    pub bg_selected: Color32,
    pub border: Color32,
    pub ink: Color32,
    pub ink_muted: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub ok: Color32,
    pub ok_bg: Color32,
    pub bad: Color32,
    pub bad_bg: Color32,
    pub warn: Color32,
    pub warn_bg: Color32,
    /// Informational accent (encryption marks, neutral highlights).
    pub info: Color32,
    pub info_bg: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

pub fn palette(mode: Mode) -> Palette {
    match mode {
        Mode::Light => Palette {
            bg_window: rgb(0xF5F7FA),
            bg_panel: rgb(0xFFFFFF),
            bg_hover: rgb(0xEEF2F7),
            bg_selected: rgb(0xE8F1FA),
            border: rgb(0xD8DEE7),
            ink: rgb(0x1C2430),
            ink_muted: rgb(0x5C6A7A),
            accent: rgb(0x1F6FB2),
            on_accent: rgb(0xFFFFFF),
            ok: rgb(0x1D7A46),
            ok_bg: rgb(0xE7F5EC),
            bad: rgb(0xB3261E),
            bad_bg: rgb(0xFDECEA),
            warn: rgb(0x8A5A00),
            warn_bg: rgb(0xFFF4D6),
            info: rgb(0x1F6FB2),
            info_bg: rgb(0xE8F1FA),
        },
        // Same token names, one notch brighter status colours, semantics unchanged.
        Mode::Dark => Palette {
            bg_window: rgb(0x171C24),
            bg_panel: rgb(0x1E242E),
            bg_hover: rgb(0x262E3A),
            bg_selected: rgb(0x21364B),
            border: rgb(0x333C4A),
            ink: rgb(0xE6EAF0),
            ink_muted: rgb(0x9AA6B5),
            accent: rgb(0x4A9BD9),
            on_accent: rgb(0x0E141B),
            ok: rgb(0x4FB37B),
            ok_bg: rgb(0x1B3327),
            bad: rgb(0xE2685F),
            bad_bg: rgb(0x3A2220),
            warn: rgb(0xD9A441),
            warn_bg: rgb(0x3A2F17),
            info: rgb(0x4A9BD9),
            info_bg: rgb(0x21364B),
        },
    }
}

fn radius() -> CornerRadius {
    CornerRadius::same(RADIUS)
}

fn text_styles() -> std::collections::BTreeMap<egui::TextStyle, FontId> {
    use egui::TextStyle;
    let mut styles = std::collections::BTreeMap::new();
    styles.insert(
        TextStyle::Name("app-title".into()),
        FontId::new(font::APP_TITLE, FontFamily::Proportional),
    );
    styles.insert(
        TextStyle::Heading,
        FontId::new(font::SECTION, FontFamily::Proportional),
    );
    styles.insert(
        TextStyle::Body,
        FontId::new(font::BODY, FontFamily::Proportional),
    );
    styles.insert(
        TextStyle::Button,
        FontId::new(font::BODY, FontFamily::Proportional),
    );
    styles.insert(
        TextStyle::Small,
        FontId::new(font::SECONDARY, FontFamily::Proportional),
    );
    styles.insert(
        TextStyle::Monospace,
        FontId::new(font::MONO, FontFamily::Monospace),
    );
    styles
}

fn spacing() -> egui::Spacing {
    egui::Spacing {
        item_spacing: egui::vec2(10.0, 6.0),
        button_padding: egui::vec2(12.0, 7.0),
        window_margin: Margin::same(space::LG as i8),
        menu_margin: Margin::same(space::SM as i8),
        interact_size: egui::vec2(0.0, 30.0),
        indent: space::LG,
        combo_width: 140.0,
        text_edit_width: 200.0,
        indent_ends_with_horizontal_line: false,
        ..egui::Spacing::default()
    }
}

fn visuals(p: &Palette, mode: Mode) -> egui::Visuals {
    let mut visuals = match mode {
        Mode::Light => egui::Visuals::light(),
        Mode::Dark => egui::Visuals::dark(),
    };

    visuals.override_text_color = Some(p.ink);
    visuals.panel_fill = p.bg_window;
    visuals.window_fill = p.bg_panel;
    visuals.window_stroke = Stroke::new(1.0_f32, p.border);
    visuals.window_corner_radius = radius();
    visuals.menu_corner_radius = radius();
    // No shadows anywhere (NFR-004).
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.faint_bg_color = p.bg_window;
    visuals.extreme_bg_color = p.bg_panel;
    visuals.text_edit_bg_color = Some(p.bg_panel);
    visuals.code_bg_color = p.bg_window;
    visuals.hyperlink_color = p.accent;
    visuals.warn_fg_color = p.warn;
    visuals.error_fg_color = p.bad;
    visuals.selection.bg_fill = p.bg_selected;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
    visuals.striped = false;
    visuals.button_frame = true;
    visuals.collapsing_header_frame = false;
    visuals.indent_has_left_vline = false;

    let noninteractive = egui::style::WidgetVisuals {
        bg_fill: p.bg_panel,
        weak_bg_fill: p.bg_window,
        bg_stroke: Stroke::new(1.0_f32, p.border),
        corner_radius: radius(),
        fg_stroke: Stroke::new(1.0_f32, p.ink),
        expansion: 0.0,
    };
    let inactive = egui::style::WidgetVisuals {
        bg_fill: p.bg_panel,
        weak_bg_fill: p.bg_panel,
        bg_stroke: Stroke::new(1.0_f32, p.border),
        corner_radius: radius(),
        fg_stroke: Stroke::new(1.0_f32, p.ink),
        expansion: 0.0,
    };
    let hovered = egui::style::WidgetVisuals {
        bg_fill: p.bg_hover,
        weak_bg_fill: p.bg_hover,
        bg_stroke: Stroke::new(1.0_f32, p.ink_muted),
        corner_radius: radius(),
        fg_stroke: Stroke::new(1.0_f32, p.ink),
        expansion: 0.0,
    };
    let active = egui::style::WidgetVisuals {
        bg_fill: p.bg_selected,
        weak_bg_fill: p.bg_selected,
        bg_stroke: Stroke::new(1.0_f32, p.accent),
        corner_radius: radius(),
        fg_stroke: Stroke::new(1.0_f32, p.ink),
        expansion: 0.0,
    };
    let open = egui::style::WidgetVisuals {
        bg_fill: p.bg_panel,
        weak_bg_fill: p.bg_panel,
        bg_stroke: Stroke::new(1.0_f32, p.border),
        corner_radius: radius(),
        fg_stroke: Stroke::new(1.0_f32, p.ink),
        expansion: 0.0,
    };

    visuals.widgets.noninteractive = noninteractive;
    visuals.widgets.inactive = inactive;
    visuals.widgets.hovered = hovered;
    visuals.widgets.active = active;
    visuals.widgets.open = open;
    visuals
}

fn style_for(mode: Mode) -> Style {
    let mut style = Style {
        visuals: visuals(&palette(mode), mode),
        spacing: spacing(),
        text_styles: text_styles(),
        ..Style::default()
    };
    // Labels are decoration here, never click targets: with the egui default
    // they sense clicks and swallow the click that should select the disk row
    // or partition card underneath them.
    style.interaction.selectable_labels = false;
    style
}

/// Apply fonts and the token style for `mode`.
pub fn install(ctx: &egui::Context, mode: Mode) {
    install_fonts(ctx);
    apply(ctx, mode);
}

/// Re-apply the token style after a mode switch.
pub fn apply(ctx: &egui::Context, mode: Mode) {
    ctx.set_style(style_for(mode));
}

fn read_font(path: &str) -> Option<Arc<egui::FontData>> {
    std::fs::read(path)
        .ok()
        .map(|bytes| Arc::new(egui::FontData::from_owned(bytes)))
}

/// Font stacks. Latin text and digits come from a Latin face first so they
/// never fall back to a serif CJK face; Chinese falls through to the CJK font
/// right behind it. Only local system fonts are used; nothing is downloaded or
/// bundled.
fn install_fonts(ctx: &egui::Context) {
    const UI_LATIN: &str = "C:/Windows/Fonts/segoeui.ttf";
    const MONO_LATIN: &str = "C:/Windows/Fonts/consola.ttf";
    const CJK: [&str; 4] = [
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/Deng.ttf",
        "C:/Windows/Fonts/simsun.ttc",
    ];

    let mut fonts = egui::FontDefinitions::default();
    let mut proportional: Vec<String> = Vec::new();
    let mut monospace: Vec<String> = Vec::new();

    if let Some(data) = read_font(UI_LATIN) {
        fonts.font_data.insert("ui-latin".to_owned(), data);
        proportional.push("ui-latin".to_owned());
    }
    if let Some(data) = read_font(MONO_LATIN) {
        fonts.font_data.insert("mono-latin".to_owned(), data);
        monospace.push("mono-latin".to_owned());
    }
    for path in CJK {
        if let Some(data) = read_font(path) {
            fonts.font_data.insert("cjk".to_owned(), data);
            proportional.push("cjk".to_owned());
            monospace.push("cjk".to_owned());
            break;
        }
    }

    for (family, names) in [
        (egui::FontFamily::Proportional, proportional),
        (egui::FontFamily::Monospace, monospace),
    ] {
        let entry = fonts.families.entry(family).or_default();
        for (index, name) in names.into_iter().enumerate() {
            entry.insert(index, name);
        }
    }
    ctx.set_fonts(fonts);
}
