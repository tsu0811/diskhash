//! Bottom bar: fixed to the bottom of the whole window, exactly like the top
//! bar.
//!
//! Left side: the target the next task would use, or the reason it cannot be
//! added. Nothing about a running task is shown here — that lives on the task
//! card in the right-hand list. Right side: the single action, which queues the
//! current selection as a task card.

use diskhash_core::util::human_bytes;
use eframe::egui::{self, Margin, RichText, Stroke};

use crate::app::{DiskHashApp, TargetSelection};
use crate::theme::space;
use crate::widgets::{self, Tone};

const BAR_HEIGHT: f32 = 30.0;
const BUTTON_WIDTH: f32 = 120.0;

pub(crate) fn bottom_bar(app: &mut DiskHashApp, ctx: &egui::Context) {
    let p = app.palette;
    let mut add = false;
    let block_reason = add_block_reason(app);
    let summary = ready_summary(app);

    egui::TopBottomPanel::bottom("task_bar")
        .frame(
            egui::Frame::new()
                .fill(p.bg_panel)
                .stroke(Stroke::new(1.0_f32, p.border))
                .inner_margin(Margin::symmetric(16, 6)),
        )
        .show(ctx, |ui| {
            let width = ui.available_width();
            // One exact-height row: the text and the button are centred against
            // each other instead of being stretched to the bar height.
            widgets::row(ui, width, BAR_HEIGHT, |ui| {
                let status_width = (width - BUTTON_WIDTH - space::MD).max(160.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(status_width, BAR_HEIGHT),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        if let Some((message, is_error)) = app.notice.clone() {
                            let (fg, _) = if is_error {
                                Tone::Bad.colors(&p)
                            } else {
                                Tone::Ok.colors(&p)
                            };
                            ui.add(
                                egui::Label::new(RichText::new(message).color(fg))
                                    .truncate()
                                    .sense(egui::Sense::hover()),
                            );
                        } else if let Some(reason) = block_reason.as_deref() {
                            ui.add(
                                egui::Label::new(RichText::new(reason).small().color(p.ink_muted))
                                    .truncate()
                                    .sense(egui::Sense::hover()),
                            );
                        } else if let Some(text) = summary.as_deref() {
                            ui.add(
                                egui::Label::new(RichText::new(text).small().color(p.ink_muted))
                                    .truncate()
                                    .sense(egui::Sense::hover()),
                            );
                        }
                    },
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::primary_button_sized(
                        ui,
                        &p,
                        "添加任务",
                        block_reason.is_none(),
                        egui::vec2(BUTTON_WIDTH, BAR_HEIGHT),
                    )
                    .clicked()
                    {
                        add = true;
                    }
                });
            });
        });

    if add {
        app.add_task();
    }
}

/// Why a task cannot be added right now, in the user's words. `None` means the
/// action is enabled.
fn add_block_reason(app: &DiskHashApp) -> Option<String> {
    if app.selected_snapshot.is_none() {
        return Some("请先在左侧选择一块物理磁盘。".to_string());
    }
    if let TargetSelection::Unresolved(reason) = app.resolve_target_selection() {
        return Some(reason);
    }
    if app.selected_algorithms().is_empty() {
        return Some("请至少选择一种哈希算法。".to_string());
    }
    if app.report_enabled && app.report_path.trim().is_empty() {
        return Some("报告路径为空：填写路径或取消勾选。".to_string());
    }
    None
}

/// One-line preview of the target a new task card would carry. It resolves the
/// selection exactly like `add_task`, so the preview can never promise a
/// partition the queued task would not hash.
fn ready_summary(app: &DiskHashApp) -> Option<String> {
    let snapshot = app.selected_snapshot.as_ref()?;
    let (target, bytes) = match app.resolve_target_selection() {
        TargetSelection::Partition(partition) => (
            format!(
                "PhysicalDrive{} / {}（{}）",
                snapshot.device_number,
                partition.display_title(),
                partition.partition_type.as_deref().unwrap_or("类型未知")
            ),
            partition.length_bytes,
        ),
        TargetSelection::WholeDisk => (
            format!("PhysicalDrive{}（整盘）", snapshot.device_number),
            snapshot.size_bytes,
        ),
        TargetSelection::Unresolved(_) => return None,
    };
    let policy = match app.read_error_policy {
        diskhash_core::task::ReadErrorPolicy::ZeroFillAndContinue => {
            " · 零填充容错（坏块以 0x00 填充后继续）"
        }
        diskhash_core::task::ReadErrorPolicy::Strict => "",
    };
    Some(format!(
        "目标 {} · {} · {} 种算法 · 单次读取 {} MiB{}",
        target,
        human_bytes(bytes),
        app.selected_algorithms().len(),
        app.block_size_mib,
        policy
    ))
}
