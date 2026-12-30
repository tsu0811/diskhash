//! Device details for the selected disk: identity fields plus the partition
//! strip.
//!
//! The panel renders the snapshot captured when the selection changed
//! (FR-001), not the live list entry, so what is shown here is exactly what the
//! confirmation dialog and the task configuration will use.
//!
//! Partitions are single-select cards. The selection is recorded in the
//! application state and passed to the task configuration
//! (`ContractConfig::partition`); the 1.0 task still hashes the whole device, so
//! the selection is the hook for partition-scoped hashing rather than a
//! behaviour change. Selected state is the accent frame plus the tinted fill —
//! no check mark, no radio dot.

use diskhash_core::device::{DeviceSnapshot, PartitionInfo};
use diskhash_core::util::human_bytes;
use eframe::egui::{self, Color32, RichText, Sense, Stroke, StrokeKind, UiBuilder};

use crate::app::DiskHashApp;
use crate::theme::{space, Palette, RADIUS};
use crate::widgets::{self, Tone};

const LABEL_WIDTH: f32 = 68.0;
const CARD_WIDTH: f32 = 232.0;
const CARD_HEIGHT: f32 = 80.0;

pub(crate) fn show(app: &mut DiskHashApp, ui: &mut egui::Ui) {
    let p = app.palette;
    let height = ui.available_height();
    let snapshot = app.selected_snapshot.clone();
    let stale = app.snapshot_is_stale();

    widgets::card_fixed(ui, &p, "details_card", height, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("设备详情").heading().strong());
            if let Some(disk) = snapshot.as_ref() {
                let badges: Vec<(&str, Color32, Color32)> =
                    super::disk_badges(disk, app.disk_encrypted(disk.device_number))
                        .into_iter()
                        .map(|(text, tone)| {
                            let (fg, bg) = tone.colors(&p);
                            (text, fg, bg)
                        })
                        .collect();
                if !badges.is_empty() {
                    ui.add_space(space::SM);
                    widgets::badge_row(ui, &badges);
                }
            }
        });
        ui.add_space(space::XS);

        let Some(disk) = snapshot.as_ref() else {
            if app.scanning {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_space(space::XS);
                    widgets::muted(ui, &p, "正在扫描物理磁盘…");
                });
            } else {
                widgets::muted(ui, &p, "未发现物理磁盘。");
            }
            return;
        };

        if !app.elevated {
            widgets::banner(
                ui,
                &p,
                Tone::Warn,
                "当前进程未以管理员身份运行：设备信息可能不完整，物理磁盘可能无法打开。",
            );
            ui.add_space(space::SM);
        }
        if stale {
            widgets::banner(
                ui,
                &p,
                Tone::Warn,
                "磁盘列表已刷新，以下为选择时保存的快照。重新选择该磁盘即可更新。",
            );
            ui.add_space(space::SM);
        }

        identity_table(ui, &p, disk);
        ui.add_space(space::XS);
        partitions(app, ui, &p);
    });
}

/// Column shares of the identity table: three label/value pairs per row.
///
/// The shares are constants, not derived from the values in the row, so a
/// column starts at the same x in every row. Sizing each row from its own
/// content is what made the fields drift left and right between rows.
const PAIR_SHARES: [f32; 3] = [0.32, 0.26, 0.42];

/// Identity fields as a fixed-column table.
///
/// Three label/value pairs per row, every column at a constant x, one shared
/// baseline per row. Values never wrap: a device path or a serial number broken
/// over two lines would push the partition strip out of the fixed-height box,
/// so a value that does not fit is elided and shows the full string on hover.
/// The long values (device path, model, serial) all sit in the widest column.
fn identity_table(ui: &mut egui::Ui, p: &Palette, disk: &DeviceSnapshot) {
    let rows: [[(&str, String); 3]; 4] = [
        [
            ("设备编号", format!("PhysicalDrive{}", disk.device_number)),
            ("总线类型", opt_text(&disk.bus_type)),
            ("设备路径", disk.device_path.clone()),
        ],
        [
            ("容量", human_bytes(disk.size_bytes)),
            ("厂商", opt_text(&disk.vendor)),
            ("型号", opt_text(&disk.model)),
        ],
        [
            ("逻辑扇区", opt_sector(disk.logical_sector_size)),
            ("物理扇区", opt_sector(disk.physical_sector_size)),
            ("序列号", opt_text(&disk.serial)),
        ],
        [
            ("可移动介质", opt_bool(disk.removable).to_string()),
            (
                "信息状态",
                if disk.is_complete_info() {
                    "完整".to_string()
                } else {
                    "部分".to_string()
                },
            ),
            ("", String::new()),
        ],
    ];

    let total = ui.available_width();
    let text_height = widgets::line_height(ui, egui::TextStyle::Small)
        .max(widgets::line_height(ui, egui::TextStyle::Body));
    let row_height = text_height + 10.0;

    for (index, cells) in rows.iter().enumerate() {
        // Exact allocation: the texts are painted into child Uis, which do not
        // grow the parent's `min_rect`, so a plain horizontal layout would
        // advance the row by almost nothing and stack the rows on top of each
        // other.
        let (rect, _) = ui.allocate_exact_size(egui::vec2(total, row_height), Sense::hover());
        if index > 0 {
            ui.painter().hline(
                rect.x_range(),
                rect.top(),
                Stroke::new(1.0_f32, p.border.gamma_multiply(0.55)),
            );
        }

        // The label is 12pt and the value 14pt, one CJK and one often Latin, so
        // centring their line boxes leaves them off each other's centre line.
        // Both sit on one baseline instead, which is how a line of mixed text is
        // normally set.
        let baseline_y = rect.center().y + widgets::cap_height(ui, &egui::TextStyle::Body) * 0.5;

        let mut x = rect.left();
        for ((label, value), share) in cells.iter().zip(PAIR_SHARES) {
            let width = total * share;
            if !label.is_empty() {
                widgets::baseline_line(
                    ui,
                    x,
                    LABEL_WIDTH,
                    baseline_y,
                    label,
                    &egui::TextStyle::Small,
                    p.ink_muted,
                );
                let value_x = x + LABEL_WIDTH + space::XS;
                let value_width = (x + width - value_x).max(40.0);
                widgets::baseline_line(
                    ui,
                    value_x,
                    value_width,
                    baseline_y,
                    value,
                    &egui::TextStyle::Body,
                    p.ink,
                );
            }
            x += width;
        }
    }
}

/// Partition strip: single-select cards in a horizontally scrolling row that
/// spans the full panel width.
fn partitions(app: &mut DiskHashApp, ui: &mut egui::Ui, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("逻辑分区").strong());
        if app.partitions_loading() {
            ui.add_space(space::XS);
            ui.spinner();
        }
    });
    ui.add_space(space::XS);

    if let Some(error) = app.partition_error().map(str::to_string) {
        widgets::banner(ui, p, Tone::Bad, &error);
        return;
    }
    let list = app.partitions().to_vec();
    if app.partitions_loading() && list.is_empty() {
        widgets::muted(ui, p, "正在读取分区布局…");
        return;
    }
    if list.is_empty() {
        widgets::muted(ui, p, "未查询到分区：磁盘可能未分区。");
        return;
    }

    let mut pick = None;
    egui::ScrollArea::horizontal()
        .id_salt("partition_strip")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for partition in &list {
                    let selected = app.selected_partition == Some(partition.index);
                    if partition_card(ui, p, partition, selected) {
                        pick = Some(partition.index);
                    }
                    ui.add_space(space::SM);
                }
            });
        });
    if let Some(index) = pick {
        let chosen = list.iter().find(|partition| partition.index == index);
        if crate::app::toggled_partition(app.selected_partition, index) == Some(index) {
            app.select_partition(chosen);
        } else {
            app.select_partition(None);
        }
    }
}

/// One partition card. Returns `true` when it was clicked.
fn partition_card(
    ui: &mut egui::Ui,
    p: &Palette,
    partition: &PartitionInfo,
    selected: bool,
) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(CARD_WIDTH, CARD_HEIGHT), Sense::click());
    if !ui.is_rect_visible(rect) {
        return response.clicked();
    }

    let fill = if selected {
        p.bg_selected
    } else if response.hovered() {
        p.bg_hover
    } else {
        p.bg_panel
    };
    ui.painter().rect_filled(rect, RADIUS, fill);

    let padding = rect.shrink2(egui::vec2(12.0, 8.0));

    let title = card_title(partition);
    let size_line = format!(
        "{}（偏移 {}）",
        human_bytes(partition.length_bytes),
        human_bytes(partition.offset_bytes)
    );
    let kind_line = type_line(partition);

    // These labels wrap, so measure them at the width they will really get
    // before centring the three-line block inside the fixed-height card.
    let title_h = widgets::wrapped_height(ui, &title, egui::TextStyle::Body, padding.width())
        .max(widgets::BADGE_HEIGHT);
    let size_h = widgets::wrapped_height(ui, &size_line, egui::TextStyle::Small, padding.width());
    let kind_h = widgets::wrapped_height(ui, &kind_line, egui::TextStyle::Small, padding.width());
    let inner = widgets::vcenter_rect(padding, title_h + 2.0 + size_h + 2.0 + kind_h);

    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.spacing_mut().item_spacing.y = 2.0;

    widgets::row(&mut child, inner.width(), title_h, |ui| {
        ui.add(
            egui::Label::new(RichText::new(title).strong())
                .wrap()
                .sense(egui::Sense::hover()),
        );
        if let Some(encryption) = partition.encryption.as_deref() {
            let (fg, bg) = Tone::Info.colors(p);
            widgets::badge(ui, encryption, fg, bg);
        }
    });
    child.add(
        egui::Label::new(RichText::new(size_line).small().color(p.ink_muted))
            .wrap()
            .sense(egui::Sense::hover()),
    );
    child.add(
        egui::Label::new(RichText::new(kind_line).small().color(p.ink_muted))
            .wrap()
            .sense(egui::Sense::hover()),
    );

    // Painted after the text so the selection outline always sits on top of
    // the card content.
    let (stroke, inset) = if selected {
        (Stroke::new(2.0_f32, p.accent), 1.0)
    } else {
        (Stroke::new(1.0_f32, p.border), 0.5)
    };
    ui.painter()
        .rect_stroke(rect.shrink(inset), RADIUS, stroke, StrokeKind::Inside);

    response.clicked()
}

fn card_title(partition: &PartitionInfo) -> String {
    let mut title = partition.display_title();
    if partition.is_system {
        title.push_str("  ·  系统");
    } else if partition.is_boot {
        title.push_str("  ·  引导");
    }
    if let Some(file_system) = partition.file_system.as_deref() {
        title.push_str("  ");
        title.push_str(file_system);
    }
    title
}

fn type_line(partition: &PartitionInfo) -> String {
    match partition.partition_type.as_deref() {
        Some(kind) => kind.to_string(),
        None => "类型未知".to_string(),
    }
}

fn opt_text(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| "未知/不可用".to_string())
}

fn opt_sector(value: Option<u32>) -> String {
    value
        .map(|value| format!("{value} 字节"))
        .unwrap_or_else(|| "未知/不可用".to_string())
}

fn opt_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "是",
        Some(false) => "否",
        None => "未知",
    }
}
