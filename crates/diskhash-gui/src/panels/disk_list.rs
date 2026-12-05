//! Left panel: the physical disk list (FR-023 five fields, FR-024 selection
//! state that survives a greyscale screenshot).

use diskhash_core::device::DeviceSnapshot;
use diskhash_core::util::human_bytes;
use eframe::egui::{self, Margin, RichText, Sense, Stroke, StrokeKind, UiBuilder};

use crate::app::DiskHashApp;
use crate::theme::{space, RADIUS};
use crate::widgets::{self, Tone};

/// Row height: two text lines plus badge room (spec 6.3 requires >= 52).
const ROW_HEIGHT: f32 = 58.0;

pub(crate) fn show(app: &mut DiskHashApp, ctx: &egui::Context) {
    let p = app.palette;
    let mut refresh = false;
    let mut select = None;

    egui::SidePanel::left("disk_panel")
        .resizable(true)
        .default_width(340.0)
        .min_width(270.0)
        .frame(
            egui::Frame::new()
                .fill(p.bg_panel)
                .stroke(Stroke::new(1.0_f32, p.border))
                .inner_margin(Margin::symmetric(12, 12)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("物理磁盘").heading().strong());
                if app.scanning {
                    ui.add_space(space::XS);
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::secondary_button(ui, &p, "刷新", !app.scanning).clicked() {
                        refresh = true;
                    }
                });
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(count_text(app.disks.len(), app.scanning))
                    .small()
                    .color(p.ink_muted),
            );

            if let Some(error) = app.scan_error.clone() {
                ui.add_space(space::SM);
                widgets::banner(ui, &p, Tone::Bad, &error);
            }

            ui.add_space(space::SM);
            widgets::divider(ui, &p);
            ui.add_space(space::SM);

            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if app.disks.is_empty() && !app.scanning {
                        ui.add_space(space::SM);
                        widgets::muted(
                            ui,
                            &p,
                            "未发现物理磁盘。请确认程序以管理员身份运行，然后点击“刷新”。",
                        );
                    }
                    for disk in &app.disks {
                        let selected = app.selected_disk == Some(disk.device_number);
                        let encrypted = app.disk_encrypted(disk.device_number);
                        if disk_row(ui, &p, disk, selected, encrypted) {
                            select = Some(disk.device_number);
                        }
                        ui.add_space(space::XS);
                    }
                });
        });

    if refresh {
        app.start_scan();
    }
    if let Some(number) = select {
        app.select_disk(number);
    }
}

fn count_text(count: usize, scanning: bool) -> String {
    if scanning {
        format!("正在扫描… 已发现 {count} 块设备")
    } else {
        format!("共 {count} 块设备")
    }
}

/// Draw one disk row. Returns `true` when the row was clicked.
fn disk_row(
    ui: &mut egui::Ui,
    p: &crate::theme::Palette,
    disk: &DeviceSnapshot,
    selected: bool,
    encrypted: bool,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), Sense::click());

    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let fill = if selected {
            p.bg_selected
        } else if hovered {
            p.bg_hover
        } else {
            p.bg_panel
        };
        ui.painter().rect_filled(rect, RADIUS, fill);

        let padding = rect.shrink2(egui::vec2(12.0, 7.0));

        // Both lines stay on one row each (`truncate`), so their heights are
        // known up front and the two-line block can be centred as a whole.
        let title_h = widgets::line_height(ui, egui::TextStyle::Body).max(widgets::BADGE_HEIGHT);
        let second_h = widgets::line_height(ui, egui::TextStyle::Small);
        let inner = widgets::vcenter_rect(padding, title_h + 2.0 + second_h);

        let badges: Vec<(&str, egui::Color32, egui::Color32)> = super::disk_badges(disk, encrypted)
            .into_iter()
            .map(|(text, tone)| {
                let (fg, bg) = tone.colors(p);
                (text, fg, bg)
            })
            .collect();

        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.spacing_mut().item_spacing.y = 2.0;

        // Title line: identifier and size on the left, role badges in a fixed
        // area on the right. The fixed area keeps the first badge's left edge
        // aligned across rows even when a row has one vs. two badges.
        let badge_area = if badges.is_empty() {
            0.0
        } else {
            widgets::BADGE_AREA_WIDTH
        };
        let title_width = (inner.width() - badge_area - space::SM).max(80.0);
        widgets::row(&mut child, inner.width(), title_h, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(title_width, title_h),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "PhysicalDrive{}  ·  {}",
                                disk.device_number,
                                human_bytes(disk.size_bytes)
                            ))
                            .strong(),
                        )
                        .truncate()
                        .show_tooltip_when_elided(true)
                        .sense(egui::Sense::hover()),
                    );
                },
            );
            if !badges.is_empty() {
                ui.add_space(space::SM);
                ui.allocate_ui_with_layout(
                    egui::vec2(badge_area - space::SM, title_h),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        widgets::badge_row(ui, &badges);
                    },
                );
            }
        });

        // Second line keeps the full row width; long model strings are elided
        // instead of pushing the row over its fixed height.
        child.add(
            egui::Label::new(
                RichText::new(format!(
                    "{}  ·  {}",
                    disk.display_model(),
                    disk.bus_type.as_deref().unwrap_or("总线未知")
                ))
                .small()
                .color(p.ink_muted),
            )
            .truncate()
            .show_tooltip_when_elided(true)
            .sense(egui::Sense::hover()),
        );

        // Painted after the text so the selection outline always sits on top.
        if selected {
            ui.painter().rect_stroke(
                rect.shrink(1.0),
                RADIUS,
                Stroke::new(2.0_f32, p.accent),
                StrokeKind::Inside,
            );
        }
    }

    response.clicked()
}
