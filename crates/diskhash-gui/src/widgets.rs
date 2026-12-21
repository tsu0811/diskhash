//! Small shared widgets built on the design tokens.
//!
//! Everything here is a thin, stateless helper: panels compose these instead of
//! styling egui defaults inline, which keeps the visual language consistent and
//! makes a theme switch a one-line change.

use eframe::egui::{self, Color32, RichText, Stroke};

use crate::theme::{Palette, RADIUS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Ok,
    Bad,
    Warn,
    Info,
}

impl Tone {
    /// `(foreground, background)` for the given palette.
    pub fn colors(self, p: &Palette) -> (Color32, Color32) {
        match self {
            Tone::Neutral => (p.ink_muted, p.bg_window),
            Tone::Ok => (p.ok, p.ok_bg),
            Tone::Bad => (p.bad, p.bad_bg),
            Tone::Warn => (p.warn, p.warn_bg),
            Tone::Info => (p.info, p.info_bg),
        }
    }
}

/// A label that always wraps at the available width. `ui.label` can extend
/// beyond the panel for long paths, device strings and error text.
pub fn wrapped(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    ui.add(egui::Label::new(text).wrap())
}

/// Secondary text (12pt, muted).
pub fn muted(ui: &mut egui::Ui, p: &Palette, text: impl Into<String>) {
    wrapped(ui, RichText::new(text.into()).small().color(p.ink_muted));
}

/// Monospace text for digests, device paths and byte counts.
pub fn mono(ui: &mut egui::Ui, text: impl Into<String>) -> egui::Response {
    ui.add(egui::Label::new(RichText::new(text.into()).monospace()).wrap())
}

/// Rect for a content block of known height, centred vertically in `inner`.
///
/// egui's vertical layouts always start at the top of `max_rect`, so a text
/// block shorter than its frame reads as top-heavy. The returned rect keeps the
/// full remaining height below the block, so content that unexpectedly grows
/// still has room instead of being clipped.
pub fn vcenter_rect(inner: egui::Rect, content_height: f32) -> egui::Rect {
    let slack = (inner.height() - content_height).max(0.0);
    let top = inner.top() + (slack * 0.5).floor();
    egui::Rect::from_min_size(
        egui::pos2(inner.left(), top),
        egui::vec2(inner.width(), inner.bottom() - top),
    )
}

/// Height one line of text in `style` occupies.
pub fn line_height(ui: &egui::Ui, style: egui::TextStyle) -> f32 {
    ui.text_style_height(&style)
}

/// Height `text` occupies when wrapped at `wrap_width`. Pass `f32::INFINITY`
/// for text that is known to stay on one line.
pub fn wrapped_height(ui: &egui::Ui, text: &str, style: egui::TextStyle, wrap_width: f32) -> f32 {
    ui.painter()
        .layout(
            text.to_owned(),
            style.resolve(ui.style()),
            egui::Color32::PLACEHOLDER,
            wrap_width,
        )
        .size()
        .y
}

/// Distance from the top of a text's line box to its **baseline**.
///
/// Measured with `x`, a glyph without a descender, so the bottom of its ink is
/// the baseline itself. Two texts of different size or script that share a
/// baseline read as one line, which centring their ink does not achieve: a
/// value with a descender (`Samsung`, `物理扇区`) pulls its ink centre down and
/// the label then looks like it sits lower.
pub fn baseline(ui: &egui::Ui, style: &egui::TextStyle) -> f32 {
    let font_id = style.resolve(ui.style());
    let galley =
        ui.fonts(|fonts| fonts.layout_no_wrap("x".to_owned(), font_id, Color32::PLACEHOLDER));
    galley.mesh_bounds.bottom()
}

/// Height of a capital letter in `style`, used to centre a line of mixed
/// scripts on a row.
pub fn cap_height(ui: &egui::Ui, style: &egui::TextStyle) -> f32 {
    let font_id = style.resolve(ui.style());
    let galley =
        ui.fonts(|fonts| fonts.layout_no_wrap("H".to_owned(), font_id, Color32::PLACEHOLDER));
    galley.mesh_bounds.height()
}

/// One line of text whose baseline sits on `baseline_y`.
///
/// `x` / `width` are the room the text may use. The text never wraps: a value
/// that does not fit is elided and shows the full string on hover. Use this
/// whenever a label and a value of different size or script have to line up.
pub fn baseline_line(
    ui: &mut egui::Ui,
    x: f32,
    width: f32,
    baseline_y: f32,
    text: &str,
    style: &egui::TextStyle,
    color: Color32,
) {
    let font_id = style.resolve(ui.style());
    let top = baseline_y - baseline(ui, style);
    let height = ui.text_style_height(style);
    let rect = egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(width, height));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Min)),
    );
    child.add(
        egui::Label::new(RichText::new(text).font(font_id).color(color))
            .truncate()
            .show_tooltip_when_elided(true)
            .sense(egui::Sense::hover()),
    );
}

/// A horizontal row of exactly `height` points, items centred against each
/// other.
///
/// [`egui::Ui::horizontal`] also centres on the cross axis, but it lets every
/// item frame grow to the full available height, so the row swallows all the
/// space left in a fixed-height card and pushes the following rows out of it.
/// Allocating the row at an exact height keeps it compact.
pub fn row<R>(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        add,
    )
    .inner
}

/// Card with an exact outer height and an internal vertical scroll area, so a
/// panel can occupy a fixed share of the window without growing or shrinking
/// with its content. `id` must be unique per card.
pub fn card_fixed(
    ui: &mut egui::Ui,
    p: &Palette,
    id: &str,
    height: f32,
    add: impl FnOnce(&mut egui::Ui),
) {
    let inner = (height - 20.0).max(48.0);
    egui::Frame::new()
        .fill(p.bg_panel)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(RADIUS)
        .inner_margin(egui::Margin::symmetric(16, 10))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(id)
                .auto_shrink([false, false])
                .max_height(inner)
                .show(ui, add);
        });
}

/// Text badge with a tinted background. Used for status and the system-disk mark.
pub fn chip(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(RADIUS)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().color(fg).strong());
        })
        .response
}

/// Status chip of an exact height, for the slim bars where [`chip`] would grow
/// to the full text height and look out of place next to the caption buttons.
pub fn chip_sized(
    ui: &mut egui::Ui,
    text: &str,
    fg: Color32,
    bg: Color32,
    height: f32,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(crate::theme::font::SECONDARY),
        fg,
    );
    let size = egui::vec2(galley.size().x + BADGE_PAD_X * 2.0 + 4.0, height);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, RADIUS, bg);
        let pos = egui::pos2(
            rect.left() + (rect.width() - galley.size().x) * 0.5,
            rect.center().y - galley.mesh_bounds.center().y,
        );
        ui.painter().galley(pos, galley, fg);
    }
    response
}

/// Compact role badge: an 11pt label on a pill of fixed height.
///
/// The pill is painted directly instead of wrapping a label in a `Frame`, so
/// its height is exactly `BADGE_HEIGHT` and never grows with the surrounding
/// row layout.
pub const BADGE_HEIGHT: f32 = 16.0;
/// Reserved width for role badges in the disk list. A fixed area makes the
/// first badge's left edge line up across every disk row.
pub const BADGE_AREA_WIDTH: f32 = 148.0;
const BADGE_PAD_X: f32 = 6.0;
/// Horizontal gap between two badges in a row.
pub const BADGE_GAP: f32 = 4.0;

fn badge_font() -> egui::FontId {
    egui::FontId::proportional(crate::theme::font::BADGE)
}

/// Width a badge will occupy, for reserving space before laying it out.
pub fn badge_width(ui: &egui::Ui, text: &str) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), badge_font(), Color32::PLACEHOLDER);
    galley.size().x + BADGE_PAD_X * 2.0
}

pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), badge_font(), fg);
    let size = egui::vec2(galley.size().x + BADGE_PAD_X * 2.0, BADGE_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 3.0, bg);
        let pos = egui::pos2(
            rect.left() + BADGE_PAD_X,
            rect.center().y - galley.mesh_bounds.center().y,
        );
        ui.painter().galley(pos, galley, fg);
    }
    response
}

/// A left-aligned row of badges, reserving exactly the width it needs.
/// Returns the width consumed, so the caller can size the text column.
pub fn badge_row(ui: &mut egui::Ui, badges: &[(&str, Color32, Color32)]) -> f32 {
    if badges.is_empty() {
        return 0.0;
    }
    let total: f32 = badges
        .iter()
        .map(|(text, _, _)| badge_width(ui, text))
        .sum::<f32>()
        + BADGE_GAP * (badges.len() as f32 - 1.0);
    ui.allocate_ui_with_layout(
        egui::vec2(total, BADGE_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            for (index, (text, fg, bg)) in badges.iter().enumerate() {
                if index > 0 {
                    ui.add_space(BADGE_GAP);
                }
                badge(ui, text, *fg, *bg);
            }
        },
    );
    total
}

/// Full-width status banner.
pub fn banner(ui: &mut egui::Ui, p: &Palette, tone: Tone, text: &str) {
    let (fg, bg) = tone.colors(p);
    egui::Frame::new()
        .fill(bg)
        .corner_radius(RADIUS)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            wrapped(ui, RichText::new(text).color(fg));
        });
}

/// Hover feedback for a button whose colours were set explicitly.
///
/// An explicit `.fill()` / `.stroke()` replaces egui's own hover and pressed
/// visuals, so such a button would not react to the pointer at all. This paints
/// the state back on top: a tint while hovered, a stronger one while pressed.
pub fn button_state(ui: &egui::Ui, p: &Palette, response: &egui::Response) {
    if !response.enabled() {
        return;
    }
    let overlay = if response.is_pointer_button_down_on() {
        tint(p, 40)
    } else if response.hovered() {
        tint(p, 20)
    } else {
        return;
    };
    ui.painter().rect_filled(response.rect, RADIUS, overlay);
}

/// A translucent black (light mode) or white (dark mode) overlay.
fn tint(p: &Palette, alpha: u8) -> Color32 {
    let light = p.bg_panel.r() as u32 + p.bg_panel.g() as u32 + p.bg_panel.b() as u32 > 384;
    if light {
        Color32::from_black_alpha(alpha)
    } else {
        Color32::from_white_alpha(alpha)
    }
}

/// Filled accent button for the single primary action.
pub fn primary_button(ui: &mut egui::Ui, p: &Palette, text: &str, enabled: bool) -> egui::Response {
    primary_button_sized(ui, p, text, enabled, egui::vec2(140.0, 36.0))
}

/// [`primary_button`] with an explicit minimum size, for the slim bars and the
/// task cards where the default height would be too tall.
pub fn primary_button_sized(
    ui: &mut egui::Ui,
    p: &Palette,
    text: &str,
    enabled: bool,
    min_size: egui::Vec2,
) -> egui::Response {
    let (fill, fg) = if enabled {
        (p.accent, p.on_accent)
    } else {
        (p.bg_hover, p.ink_muted)
    };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(fg).strong())
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(RADIUS)
            .min_size(min_size),
    );
    button_state(ui, p, &response);
    response
}

/// Compact accent button for the narrow task-list footer.
pub fn compact_primary_button(
    ui: &mut egui::Ui,
    p: &Palette,
    text: &str,
    enabled: bool,
    width: f32,
) -> egui::Response {
    let (fill, fg) = if enabled {
        (p.accent, p.on_accent)
    } else {
        (p.bg_hover, p.ink_muted)
    };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).small().color(fg).strong())
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(RADIUS)
            .min_size(egui::vec2(width, 26.0)),
    );
    button_state(ui, p, &response);
    response
}

/// Neutral outlined button for secondary actions.
pub fn secondary_button(
    ui: &mut egui::Ui,
    p: &Palette,
    text: &str,
    enabled: bool,
) -> egui::Response {
    secondary_button_sized(ui, p, text, enabled, egui::Vec2::ZERO)
}

/// [`secondary_button`] with an explicit minimum size, for the slim bars and
/// the task cards.
pub fn secondary_button_sized(
    ui: &mut egui::Ui,
    p: &Palette,
    text: &str,
    enabled: bool,
    min_size: egui::Vec2,
) -> egui::Response {
    // An explicit text colour overrides egui's disabled styling, so a disabled
    // button would still read as live. Grey it here instead.
    let fg = if enabled { p.ink } else { p.ink_muted };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(fg))
            .fill(p.bg_panel)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(RADIUS)
            .min_size(min_size),
    );
    button_state(ui, p, &response);
    response
}

/// Outlined destructive button (stop an action that is already running).
pub fn danger_button_sized(
    ui: &mut egui::Ui,
    p: &Palette,
    text: &str,
    enabled: bool,
    min_size: egui::Vec2,
) -> egui::Response {
    let (fill, fg) = if enabled {
        (p.bad_bg, p.bad)
    } else {
        (p.bg_hover, p.ink_muted)
    };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(fg).strong())
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, if enabled { p.bad } else { p.border }))
            .corner_radius(RADIUS)
            .min_size(min_size),
    );
    button_state(ui, p, &response);
    response
}

/// Compact destructive button for the narrow task-list footer.
pub fn compact_danger_button(
    ui: &mut egui::Ui,
    p: &Palette,
    text: &str,
    enabled: bool,
    width: f32,
) -> egui::Response {
    let (fill, fg) = if enabled {
        (p.bad_bg, p.bad)
    } else {
        (p.bg_hover, p.ink_muted)
    };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).small().color(fg).strong())
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, if enabled { p.bad } else { p.border }))
            .corner_radius(RADIUS)
            .min_size(egui::vec2(width, 26.0)),
    );
    button_state(ui, p, &response);
    response
}

/// Read-only field that looks like a text input and reports clicks, used for
/// long paths that are displayed compressed until the user edits them.
pub fn path_field(
    ui: &mut egui::Ui,
    p: &Palette,
    text: &str,
    width: f32,
    enabled: bool,
) -> egui::Response {
    egui::Frame::new()
        .fill(p.bg_panel)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(RADIUS)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_min_width((width - 16.0).max(40.0));
            let text = if enabled {
                RichText::new(text).monospace()
            } else {
                RichText::new(text).monospace().color(p.ink_muted)
            };
            ui.add_enabled(enabled, egui::Label::new(text).sense(egui::Sense::click()))
        })
        .inner
}

/// A metric tile of a fixed width. The value wraps inside the tile instead of
/// stretching it, so a row of tiles can never widen its parent.
pub fn metric_sized(ui: &mut egui::Ui, p: &Palette, label: &str, value: &str, width: f32) {
    egui::Frame::new()
        .fill(p.bg_window)
        .corner_radius(RADIUS)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width((width - 20.0).max(40.0));
            ui.add(egui::Label::new(RichText::new(label).small().color(p.ink_muted)).wrap());
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(value).strong()).wrap());
        });
}

/// Horizontal hairline.
pub fn divider(ui: &mut egui::Ui, p: &Palette) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, p.border);
}
