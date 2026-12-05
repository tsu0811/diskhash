//! Title bar drawn by the application.
//!
//! The window has no system decorations (see `gui.rs`), so this bar carries the
//! application name, the status chips, the appearance toggle and the three
//! window buttons. It spans the whole window: the task list column starts
//! below it, not beside it.
//!
//! winit implements an undecorated Windows window by overriding
//! `WM_NCCALCSIZE` while keeping the resize border styles, so dragging the
//! window edges and Aero snap still work — only the caption is drawn here.

use eframe::egui::{
    self, Margin, Rect, RichText, Sense, Stroke, StrokeKind, TextStyle, UiBuilder, Vec2,
};

use crate::app::DiskHashApp;
use crate::support;
use crate::theme::{space, Palette, RADIUS};
use crate::widgets::{self, Tone};

/// Bar height: one row of title text with air around it.
const BAR_HEIGHT: f32 = 36.0;
/// Height of the status chips and the appearance toggle: clearly shorter than
/// the bar, so they read as controls inside it instead of filling it.
const CHIP_HEIGHT: f32 = 22.0;
/// Width of one window button, the usual Windows caption button width.
const CAPTION_WIDTH: f32 = 46.0;
/// Left inset of the title text.
const SIDE_PAD: f32 = 12.0;

pub(crate) fn show(app: &mut DiskHashApp, ctx: &egui::Context) {
    let p = app.palette;
    let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
    let mut toggle = false;
    let mut drag = false;
    let mut command: Option<egui::ViewportCommand> = None;

    egui::TopBottomPanel::top("title_bar")
        .frame(
            egui::Frame::new()
                .fill(p.bg_panel)
                .stroke(Stroke::new(1.0_f32, p.border))
                .inner_margin(Margin::ZERO),
        )
        .show(ctx, |ui| {
            let width = ui.available_width();
            let (bar, _) = ui.allocate_exact_size(egui::vec2(width, BAR_HEIGHT), Sense::hover());

            // Right cluster, laid out right to left: the window buttons own the
            // right edge, then the appearance toggle, then the status chips.
            let mut right = ui.new_child(
                UiBuilder::new()
                    .id_salt("title-right")
                    .max_rect(bar)
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            right.spacing_mut().item_spacing.x = 0.0;

            if caption_button(&mut right, &p, Glyph::Close).clicked() {
                command = Some(egui::ViewportCommand::Close);
            }
            if caption_button(
                &mut right,
                &p,
                if maximized {
                    Glyph::Restore
                } else {
                    Glyph::Maximize
                },
            )
            .clicked()
            {
                command = Some(egui::ViewportCommand::Maximized(!maximized));
            }
            if caption_button(&mut right, &p, Glyph::Minimize).clicked() {
                command = Some(egui::ViewportCommand::Minimized(true));
            }

            right.spacing_mut().item_spacing.x = space::SM;
            right.add_space(space::SM);
            let toggle_response = right.add(
                egui::Button::new(RichText::new(app.mode.label_zh()).small())
                    .fill(p.bg_panel)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(RADIUS)
                    .min_size(egui::vec2(46.0, CHIP_HEIGHT)),
            );
            widgets::button_state(&right, &p, &toggle_response);
            if toggle_response.clicked() {
                toggle = true;
            }
            if app.elevated {
                widgets::chip_sized(&mut right, "管理员权限", p.ok, p.ok_bg, CHIP_HEIGHT);
            } else {
                widgets::chip_sized(&mut right, "未提升权限", p.warn, p.warn_bg, CHIP_HEIGHT);
            }
            if app.backend.is_mock() {
                let (fg, bg) = Tone::Warn.colors(&p);
                let label = match crate::backend::mock_scene_label(app.backend) {
                    Some(scene) => format!("模拟数据 · {scene}"),
                    None => "模拟数据".to_string(),
                };
                widgets::chip_sized(&mut right, &label, fg, bg, CHIP_HEIGHT);
            }

            // Left cluster: name, subtitle, version. The labels only sense
            // hover, so the drag interaction underneath still gets the press.
            let left = Rect::from_min_max(
                bar.min,
                egui::pos2(right.min_rect().left() - space::SM, bar.bottom()),
            );
            let mut title = ui.new_child(
                UiBuilder::new()
                    .id_salt("title-left")
                    .max_rect(left.shrink2(egui::vec2(SIDE_PAD, 0.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            if let Some(logo) = app.logo_texture.as_ref() {
                title.add(egui::Image::from_texture(egui::load::SizedTexture::new(
                    logo.id(),
                    egui::vec2(20.0, 20.0),
                )));
                title.add_space(space::XS);
            }
            title.label(
                RichText::new(support::APP_NAME)
                    .text_style(TextStyle::Name("app-title".into()))
                    .strong(),
            );
            title.label(RichText::new("·").small().color(p.ink_muted));
            title.label(RichText::new("磁盘哈希工具").small().color(p.ink_muted));
            title.label(
                RichText::new(format!("v{}", support::app_version()))
                    .small()
                    .color(p.ink_muted),
            );

            let response = ui.interact(left, ui.id().with("title-drag"), Sense::click());
            if response.double_clicked() {
                command = Some(egui::ViewportCommand::Maximized(!maximized));
            } else if response.is_pointer_button_down_on() {
                drag = true;
            }
        });

    if let Some(command) = command {
        ctx.send_viewport_cmd(command);
    }
    if drag {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if toggle {
        app.toggle_theme(ctx);
    }
}

#[derive(Clone, Copy)]
enum Glyph {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// One window button: a full-height hit area with the glyph painted as lines,
/// so it never depends on a symbol font being installed.
fn caption_button(ui: &mut egui::Ui, p: &Palette, glyph: Glyph) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(CAPTION_WIDTH, BAR_HEIGHT), Sense::click());
    if !ui.is_rect_visible(rect) {
        return response;
    }

    let closing = matches!(glyph, Glyph::Close);
    let hovered = response.hovered();
    if hovered {
        let fill = if closing { p.bad_bg } else { p.bg_hover };
        ui.painter().rect_filled(rect, 0.0, fill);
    }
    let color = if hovered && closing { p.bad } else { p.ink };
    let stroke = Stroke::new(1.2_f32, color);
    let center = rect.center();
    let half = 5.0;
    let painter = ui.painter();

    match glyph {
        Glyph::Minimize => {
            painter.line_segment(
                [
                    center + Vec2::new(-half, 0.0),
                    center + Vec2::new(half, 0.0),
                ],
                stroke,
            );
        }
        Glyph::Maximize => {
            painter.rect_stroke(
                Rect::from_center_size(center, Vec2::splat(half * 2.0)),
                0.0,
                stroke,
                StrokeKind::Inside,
            );
        }
        Glyph::Restore => {
            let back = Rect::from_center_size(center + Vec2::new(2.0, -2.0), Vec2::splat(9.0));
            let front = Rect::from_center_size(center + Vec2::new(-2.0, 2.0), Vec2::splat(9.0));
            painter.rect_stroke(back, 0.0, stroke, StrokeKind::Inside);
            painter.rect_filled(front, 0.0, p.bg_panel);
            painter.rect_stroke(front, 0.0, stroke, StrokeKind::Inside);
        }
        Glyph::Close => {
            painter.line_segment(
                [
                    center + Vec2::new(-half, -half),
                    center + Vec2::new(half, half),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    center + Vec2::new(-half, half),
                    center + Vec2::new(half, -half),
                ],
                stroke,
            );
        }
    }

    response
}
