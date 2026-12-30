//! Modal dialogs: finished result and close protection.

use eframe::egui::{self, RichText};

use crate::app::{DiskHashApp, IdentityRejection};
use crate::panels::result;
use crate::theme::space;
use crate::widgets::{self, Tone};
use diskhash_core::error::FailureKind;

/// The identity is `Indeterminate`: no reliable identifier could be compared.
/// Reading must not begin until the user explicitly accepts this risk.
pub(crate) fn identity_confirmation(app: &mut DiskHashApp, ctx: &egui::Context) {
    let Some(request) = app.pending_identity_confirmation().cloned() else {
        return;
    };
    let p = app.palette;
    let mut answer = None;

    egui::Modal::new(egui::Id::new("identity_confirmation_modal")).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.label(RichText::new("需要确认设备身份").heading().strong());
        ui.add_space(space::SM);
        widgets::banner(
            ui,
            &p,
            Tone::Warn,
            crate::app::INDETERMINATE_CONFIRMATION_TEXT,
        );
        ui.add_space(space::SM);
        widgets::muted(
            ui,
            &p,
            format!("目标：{}（任务 #{}）", request.device_path, request.task_id),
        );
        if !request.check.reasons.is_empty() {
            ui.add_space(space::XS);
            for reason in &request.check.reasons {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new("•").color(p.ink_muted));
                    widgets::wrapped(ui, reason.as_str());
                });
            }
        }
        ui.add_space(space::SM);
        widgets::muted(
            ui,
            &p,
            "仅当确认当前设备仍是任务创建时选择的那块磁盘时才继续；确认结果会写入任务结果与日志。",
        );
        ui.add_space(space::LG);
        ui.horizontal(|ui| {
            if widgets::secondary_button(ui, &p, "取消任务", true).clicked() {
                answer = Some(false);
            }
            ui.add_space(space::XS);
            if widgets::primary_button(ui, &p, "继续执行", true).clicked() {
                answer = Some(true);
            }
        });
    });

    if let Some(allow) = answer {
        app.answer_identity_confirmation(allow);
        ctx.request_repaint();
    }
}

/// The one read option that rarely matters: how finely a bad region is
/// isolated before it is given up on.
pub(crate) fn advanced_settings(app: &mut DiskHashApp, ctx: &egui::Context) {
    let p = app.palette;
    let mut close = false;

    egui::Modal::new(egui::Id::new("advanced_settings_modal")).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.label(RichText::new("高级选项").heading().strong());
        ui.add_space(space::SM);
        crate::panels::settings::advanced_section(app, ui, &p);
        ui.add_space(space::LG);
        ui.horizontal(|ui| {
            if widgets::primary_button(ui, &p, "完成", true).clicked() {
                close = true;
            }
        });
    });

    if close {
        app.advanced_modal_open = false;
    }
}

/// The finished task, shown as a modal instead of inside the main window.
///
/// An identity rejection is rendered by its own banner here and never shows a
/// digest (FR-006); there is deliberately no "continue anyway" action.
pub(crate) fn result_modal(app: &mut DiskHashApp, ctx: &egui::Context) {
    let p = app.palette;
    let mut close = false;
    let mut refresh = false;

    egui::Modal::new(egui::Id::new("result_modal")).show(ctx, |ui| {
        ui.set_width(620.0);
        let height = (ctx.screen_rect().height() - 200.0).clamp(240.0, 520.0);
        // Shrink vertically: the modal must be as tall as its content, with
        // the clamp only acting as an upper bound for a very long digest list.
        egui::ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height(height)
            .show(ui, |ui| {
                if let Some(rejection) = app.identity_rejection.clone() {
                    identity_notice(ui, &p, &rejection, &mut refresh);
                } else {
                    result::show(app, ui);
                }
            });

        if let Some((message, is_error)) = app.notice.clone() {
            ui.add_space(space::SM);
            let tone = if is_error { Tone::Bad } else { Tone::Ok };
            widgets::banner(ui, &p, tone, &message);
        }

        ui.add_space(space::LG);
        ui.horizontal(|ui| {
            if widgets::primary_button(ui, &p, "关闭", true).clicked() {
                close = true;
            }
        });
    });

    if refresh {
        app.result_modal_open = false;
        app.start_scan();
    }
    if close {
        app.result_modal_open = false;
        app.notice = None;
    }
}

/// FR-006: an identity rejection never enters the running state and never
/// shows a digest.
fn identity_notice(
    ui: &mut egui::Ui,
    p: &crate::theme::Palette,
    rejection: &IdentityRejection,
    refresh: &mut bool,
) {
    let (tone, headline) = match rejection.kind {
        FailureKind::DeviceIdentityMismatch => {
            (Tone::Bad, "设备身份与选择时快照不一致，已拒绝启动。")
        }
        _ => (
            Tone::Warn,
            "无法确认设备身份（信息不足），已保守拒绝启动。请刷新列表并重新选择设备。",
        ),
    };
    widgets::banner(ui, p, tone, headline);
    ui.add_space(space::SM);
    widgets::muted(ui, p, format!("目标设备：{}", rejection.device_path));
    if !rejection.message.is_empty() {
        widgets::muted(ui, p, format!("原因：{}", rejection.message));
    }
    if !rejection.reasons.is_empty() {
        ui.add_space(space::XS);
        for reason in &rejection.reasons {
            ui.horizontal_top(|ui| {
                ui.label(RichText::new("•").color(p.ink_muted));
                widgets::wrapped(ui, reason.as_str());
            });
        }
    }
    ui.add_space(space::SM);
    if widgets::secondary_button(ui, p, "刷新磁盘列表", true).clicked() {
        *refresh = true;
    }
}

/// Digests of one finished card, opened from the task list when the task has
/// no HTML report to reveal.
pub(crate) fn task_hash_modal(app: &mut DiskHashApp, ctx: &egui::Context) {
    let Some(id) = app.hash_modal_task else {
        return;
    };
    let p = app.palette;
    let Some(task) = app.tasks.iter().find(|task| task.id == id).cloned() else {
        app.hash_modal_task = None;
        return;
    };

    let mut close = false;
    let mut copied: Option<String> = None;

    egui::Modal::new(egui::Id::new(("task_hash_modal", id))).show(ctx, |ui| {
        ui.set_width(600.0);
        ui.label(RichText::new("哈希值").heading().strong());
        ui.add_space(space::XS);
        widgets::mono(ui, crate::panels::tasks::target_text(&task));
        ui.add_space(space::SM);

        match task.result.as_ref() {
            Some(result) if result.has_complete_hashes() => {
                crate::panels::result::digest_provenance(ui, &p, result);
                ui.add_space(space::SM);
                let height = (ctx.screen_rect().height() - 240.0).clamp(180.0, 460.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height(height)
                    .show(ui, |ui| {
                        for hash in &result.hashes {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(hash.algorithm.canonical_name()).strong());
                                ui.label(
                                    RichText::new(format!("{} 位", hash.digest_bits))
                                        .small()
                                        .color(p.ink_muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if widgets::secondary_button(ui, &p, "复制", true).clicked()
                                        {
                                            copied =
                                                Some(hash.algorithm.canonical_name().to_string());
                                            ui.ctx().copy_text(hash.digest_hex.clone());
                                        }
                                    },
                                );
                            });
                            widgets::mono(ui, &hash.digest_hex);
                            ui.add_space(space::SM);
                        }
                    });
            }
            _ => {
                widgets::banner(ui, &p, Tone::Warn, "该任务没有完整摘要，无法显示哈希值。");
            }
        }

        if let Some(name) = &copied {
            ui.add_space(space::XS);
            widgets::muted(ui, &p, format!("已复制 {name} 摘要"));
        }

        ui.add_space(space::LG);
        ui.horizontal(|ui| {
            if widgets::primary_button(ui, &p, "关闭", true).clicked() {
                close = true;
            }
        });
    });

    if close {
        app.hash_modal_task = None;
    }
}

/// Close protection while a task is running.
pub(crate) fn close_while_running(app: &mut DiskHashApp, ctx: &egui::Context) {
    let p = app.palette;
    let mut cancel_and_exit = false;
    let mut stay = false;

    egui::Modal::new(egui::Id::new("close_running_modal")).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.label(RichText::new("任务仍在运行").heading().strong());
        ui.add_space(space::SM);
        widgets::wrapped(ui, "关闭程序会中止当前哈希任务，且不会生成完整摘要。");
        ui.add_space(space::LG);
        ui.horizontal(|ui| {
            if widgets::secondary_button(ui, &p, "取消任务并退出", true).clicked() {
                cancel_and_exit = true;
            }
            ui.add_space(space::XS);
            if widgets::primary_button(ui, &p, "留在程序", true).clicked() {
                stay = true;
            }
        });
    });

    if cancel_and_exit {
        app.request_cancel_all();
        app.show_close_prompt = false;
        app.pending_close = true;
        app.notice = Some(("正在等待任务安全停止并释放资源…".to_string(), false));
        ctx.request_repaint();
    } else if stay {
        app.show_close_prompt = false;
    }
}
