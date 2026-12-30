//! Task list: one card per queued task, docked as the right-hand column.
//!
//! The column is always shown and occupies the whole window height below the
//! title bar. The window is sized as "main content + this column" (see
//! `gui.rs`), so the details box keeps the width it was designed for. A card
//! shows values only — target, algorithms, report, state — and carries its own
//! start/stop button. A card that cannot start right now joins the pending
//! queue and is started by the scheduler as soon as a slot frees up.

use std::time::Duration;

use diskhash_core::report::ReportStatus;
use diskhash_core::task::{ReadErrorPolicy, TaskState};
use diskhash_core::util::{human_bytes, human_duration};
use eframe::egui::{self, Margin, RichText, Stroke};

use crate::app::{BatchMode, DiskHashApp, RunningTask, TaskItem};
use crate::theme::{space, RADIUS};
use crate::widgets::{self, Tone};

/// Column width: enough for a device path, seven algorithm names and a button
/// at the smaller card font.
pub(crate) const PANEL_WIDTH: f32 = 264.0;
const BUTTON_HEIGHT: f32 = 28.0;
/// Side of the circled-minus button in the card's top-right corner.
const REMOVE_BUTTON: f32 = 18.0;

/// What the cards asked for this frame; applied after the panel is drawn.
#[derive(Default)]
struct CardActions {
    start: Option<u64>,
    stop: Option<u64>,
    dequeue: Option<u64>,
    remove: Option<u64>,
    followup: Option<u64>,
    detail: Option<u64>,
    start_all: bool,
    stop_all: bool,
}

pub(crate) fn show(app: &mut DiskHashApp, ctx: &egui::Context) {
    let p = app.palette;
    let mut actions = CardActions::default();

    egui::SidePanel::right("task_list_panel")
        .exact_width(PANEL_WIDTH)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(p.bg_window)
                .stroke(Stroke::new(1.0_f32, p.border))
                .inner_margin(Margin::same(12)),
        )
        .show(ctx, |ui| {
            ui.label(RichText::new("任务列表").heading().strong());
            ui.add_space(space::SM);

            let footer_height = 32.0;
            let scroll_height = (ui.available_height() - footer_height - space::XS).max(80.0);
            egui::ScrollArea::vertical()
                .id_salt("task_list_scroll")
                .auto_shrink([false, false])
                .max_height(scroll_height)
                .show(ui, |ui| {
                    for task in &app.tasks {
                        task_card(ui, &p, app, task, &mut actions);
                        ui.add_space(space::SM);
                    }
                });
            ui.add_space(space::XS);
            batch_controls(app, ui, &mut actions);
        });

    if actions.start_all {
        app.start_all_tasks();
    }
    if actions.stop_all {
        app.request_cancel_all();
    }
    if let Some(id) = actions.start {
        app.start_task(id);
    }
    if let Some(id) = actions.stop {
        app.request_cancel(id);
    }
    if let Some(id) = actions.dequeue {
        app.dequeue_task(id);
    }
    if let Some(id) = actions.remove {
        app.remove_task(id);
    }
    if let Some(id) = actions.followup {
        app.open_task_followup(id);
    }
    if let Some(id) = actions.detail {
        app.open_task_result(id);
    }
}

fn task_card(
    ui: &mut egui::Ui,
    p: &crate::theme::Palette,
    app: &DiskHashApp,
    task: &TaskItem,
    actions: &mut CardActions,
) {
    let active = app.running.contains_key(&task.id);
    let running = app.running.get(&task.id);
    let queued = app.is_queued(task.id);
    let queue_busy = app.queue_busy();
    let (status, tone) = status_of(task, active, running, queued);
    let (fg, _) = tone.colors(p);

    egui::Frame::new()
        .fill(p.bg_panel)
        .stroke(Stroke::new(
            1.0_f32,
            if active { p.accent } else { p.border },
        ))
        .corner_radius(RADIUS)
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if remove_button(ui, p).clicked() {
                    actions.remove = Some(task.id);
                }
                ui.add_space(space::XS);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    value_line(ui, RichText::new(target_text(task)).small().strong());
                });
            });
            value_line(ui, RichText::new(algorithms_text(task)).small());
            value_line(
                ui,
                RichText::new(report_text(task)).small().color(p.ink_muted),
            );
            if task.config.read_error_policy == ReadErrorPolicy::ZeroFillAndContinue {
                value_line(
                    ui,
                    RichText::new("策略：零填充容错").small().color(p.ink_muted),
                );
            }
            value_line(ui, RichText::new(status).small().color(fg).strong());
            if let Some(text) = zero_fill_text(task, active, running) {
                value_line(ui, RichText::new(text).small().color(p.ink_muted));
            }

            ui.add_space(space::SM);
            let width = ui.available_width();

            // A finished card offers its outcome: the report folder when an
            // HTML report was written, the digests otherwise.
            if !active && task.outcome.is_some_and(TaskState::is_completed) {
                let label = if task.existing_report().is_some() {
                    "打开报告所在文件夹"
                } else {
                    "查看哈希值"
                };
                if widgets::secondary_button_sized(
                    ui,
                    p,
                    label,
                    true,
                    egui::vec2(width, BUTTON_HEIGHT),
                )
                .clicked()
                {
                    actions.followup = Some(task.id);
                }
                ui.add_space(space::XS);
            }

            // Every finished card can open the full result, whatever its
            // outcome: the export entry and the zero-fill ranges only live
            // there.
            if !active && task.result.is_some() {
                if widgets::secondary_button_sized(
                    ui,
                    p,
                    "查看详情",
                    true,
                    egui::vec2(width, BUTTON_HEIGHT),
                )
                .clicked()
                {
                    actions.detail = Some(task.id);
                }
                ui.add_space(space::XS);
            }

            if active {
                let cancelling = running
                    .map(|task| task.state == TaskState::Cancelling)
                    .unwrap_or(false);
                let label = if cancelling {
                    "正在停止…"
                } else {
                    "停止"
                };
                if widgets::danger_button_sized(
                    ui,
                    p,
                    label,
                    !cancelling,
                    egui::vec2(width, BUTTON_HEIGHT),
                )
                .clicked()
                {
                    actions.stop = Some(task.id);
                }
            } else if queued {
                if widgets::secondary_button_sized(
                    ui,
                    p,
                    "移出待办",
                    true,
                    egui::vec2(width, BUTTON_HEIGHT),
                )
                .clicked()
                {
                    actions.dequeue = Some(task.id);
                }
            } else if task.outcome.is_some_and(TaskState::is_completed) {
                // A finished card is not waiting for anything: its main action
                // is a quiet "run it again", styled like the other card
                // actions instead of the accent button.
                let label = if queue_busy {
                    "加入待办"
                } else {
                    "重新计算"
                };
                if widgets::secondary_button_sized(
                    ui,
                    p,
                    label,
                    true,
                    egui::vec2(width, BUTTON_HEIGHT),
                )
                .clicked()
                {
                    actions.start = Some(task.id);
                }
            } else {
                let label = if queue_busy {
                    "加入待办"
                } else {
                    "开始计算"
                };
                if widgets::primary_button_sized(
                    ui,
                    p,
                    label,
                    true,
                    egui::vec2(width, BUTTON_HEIGHT),
                )
                .clicked()
                {
                    actions.start = Some(task.id);
                }
            }
        });
}

fn batch_controls(app: &mut DiskHashApp, ui: &mut egui::Ui, actions: &mut CardActions) {
    let p = app.palette;
    let can_start = app.batch_can_start();
    let can_stop = !app.running.is_empty();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut mode = app.batch_mode;
        egui::ComboBox::from_id_salt("batch_mode")
            .selected_text(RichText::new(mode.label_zh()).small())
            .width(78.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut mode, BatchMode::Sequential, "顺序执行");
                ui.selectable_value(&mut mode, BatchMode::Parallel, "并行执行");
            });
        app.batch_mode = mode;

        if widgets::compact_primary_button(ui, &p, "全部计算", can_start, 70.0).clicked() {
            actions.start_all = true;
        }
        if widgets::compact_danger_button(ui, &p, "全部停止", can_stop, 70.0).clicked() {
            actions.stop_all = true;
        }
    });
}

/// One value line of a card. Labels never sense clicks, so they cannot swallow
/// the button underneath them.
fn value_line(ui: &mut egui::Ui, text: RichText) {
    ui.add(egui::Label::new(text).wrap().sense(egui::Sense::hover()));
}

/// Circled-minus button for the card's top-right corner. The glyph is painted
/// instead of typeset so it never depends on the installed fonts covering
/// U+2296.
fn remove_button(ui: &mut egui::Ui, p: &crate::theme::Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(REMOVE_BUTTON, REMOVE_BUTTON),
        egui::Sense::click(),
    );
    if ui.is_rect_visible(rect) {
        let color = if response.hovered() {
            p.ink
        } else {
            p.ink_muted
        };
        let stroke = Stroke::new(1.3_f32, color);
        let center = rect.center();
        let radius = rect.width() * 0.5 - 1.5;
        ui.painter().circle_stroke(center, radius, stroke);
        let half = radius * 0.55;
        ui.painter().line_segment(
            [
                center - egui::vec2(half, 0.0),
                center + egui::vec2(half, 0.0),
            ],
            stroke,
        );
    }
    response.on_hover_text("取消并从列表中移除该任务")
}

/// `PhysicalDriveN`, followed by the partition when one was selected.
pub(crate) fn target_text(task: &TaskItem) -> String {
    let mut text = format!("PhysicalDrive{}", task.snapshot.device_number);
    if let Some(partition) = task.config.partition.as_ref() {
        text.push_str("  ·  ");
        text.push_str(&partition.display_title());
    }
    text
}

fn algorithms_text(task: &TaskItem) -> String {
    task.config
        .algorithms
        .iter()
        .map(|algorithm| algorithm.canonical_name())
        .collect::<Vec<_>>()
        .join("、")
}

/// What the card says about its report: the plan before the first run, the
/// real outcome afterwards. A failed export must never read as "saved".
fn report_text(task: &TaskItem) -> String {
    if task.report_path.is_none() {
        return "无 HTML 报告".to_string();
    }
    match task.outcome {
        None => "HTML 报告".to_string(),
        Some(_) => match task.report_status {
            ReportStatus::Written { .. } => "HTML 报告：已保存".to_string(),
            ReportStatus::Failed { .. } => "HTML 报告：写入失败".to_string(),
            ReportStatus::NotRequested => "HTML 报告：未生成".to_string(),
        },
    }
}

/// `待办` while the card waits in the pending queue, the real-time speed and
/// the estimated remaining time while running, `未计算` before the first run
/// and the terminal state afterwards.
fn status_of(
    task: &TaskItem,
    active: bool,
    running: Option<&RunningTask>,
    queued: bool,
) -> (String, Tone) {
    if active {
        let Some(progress) = running.and_then(|task| task.progress.as_ref()) else {
            return ("计算中".to_string(), Tone::Info);
        };
        let speed = human_bytes(progress.instant_bytes_per_second.max(0.0) as u64);
        let tail = match progress.eta_seconds {
            Some(seconds) if seconds.is_finite() => format!(
                "剩余 {}",
                human_duration(Duration::from_secs_f64(
                    seconds.clamp(0.0, 86_400.0 * 365.0)
                ))
            ),
            _ => "计算中".to_string(),
        };
        return (format!("{speed}/s · {tail}"), Tone::Info);
    }
    if queued {
        return ("待办".to_string(), Tone::Info);
    }
    match task.outcome {
        None => ("未计算".to_string(), Tone::Neutral),
        Some(TaskState::Completed) => ("已完成".to_string(), Tone::Ok),
        Some(TaskState::CompletedWithZeroFill) => ("完成（含零填充）".to_string(), Tone::Warn),
        Some(TaskState::Failed) => ("失败".to_string(), Tone::Bad),
        Some(TaskState::Cancelled) => ("已停止".to_string(), Tone::Warn),
        Some(state) => (state.label_zh().to_string(), Tone::Neutral),
    }
}

/// Zero-fill counters of a card: live while running, frozen afterwards. Never
/// shown when nothing was filled.
fn zero_fill_text(task: &TaskItem, active: bool, running: Option<&RunningTask>) -> Option<String> {
    let (filled, ranges) = if active {
        let filled = running
            .and_then(|task| task.progress.as_ref())
            .map(|progress| progress.bytes_zero_filled)
            .unwrap_or(0);
        (
            filled,
            running
                .map(|task| task.unreadable_ranges.len())
                .unwrap_or(0),
        )
    } else {
        let result = task.result.as_ref()?;
        (result.bytes_zero_filled, result.unreadable_ranges.len())
    };
    if filled == 0 {
        return None;
    }
    Some(format!(
        "零填充 {} · 不可读区域 {}",
        human_bytes(filled),
        ranges
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use diskhash_core::device::{DeviceId, DeviceSnapshot};
    use diskhash_core::hashing::Algorithm;
    use diskhash_core::task::HashTaskConfig;

    fn card(
        report_path: Option<std::path::PathBuf>,
        outcome: Option<TaskState>,
        report_status: ReportStatus,
    ) -> TaskItem {
        let device = DeviceId::new(9);
        TaskItem {
            id: 1,
            config: HashTaskConfig::new(device.clone(), vec![Algorithm::Sha256], 8 * 1024 * 1024),
            snapshot: DeviceSnapshot::unknown(&device),
            report_path,
            outcome,
            result: None,
            report_status,
        }
    }

    #[test]
    fn a_card_reports_the_real_export_state() {
        let path = std::path::PathBuf::from("report.html");
        assert_eq!(
            report_text(&card(
                None,
                Some(TaskState::Completed),
                ReportStatus::NotRequested
            )),
            "无 HTML 报告"
        );
        assert_eq!(
            report_text(&card(Some(path.clone()), None, ReportStatus::NotRequested)),
            "HTML 报告"
        );
        assert_eq!(
            report_text(&card(
                Some(path.clone()),
                Some(TaskState::Completed),
                ReportStatus::Written { path: path.clone() }
            )),
            "HTML 报告：已保存"
        );
        assert_eq!(
            report_text(&card(
                Some(path.clone()),
                Some(TaskState::Completed),
                ReportStatus::Failed {
                    path: path.clone(),
                    error: "拒绝访问".to_string()
                }
            )),
            "HTML 报告：写入失败"
        );
        assert_eq!(
            report_text(&card(
                Some(path),
                Some(TaskState::Completed),
                ReportStatus::NotRequested
            )),
            "HTML 报告：未生成"
        );
    }
}
