//! Result view (FR-028/029/030, FR-018).
//!
//! Digests are only ever rendered when `has_complete_hashes()` is true. A
//! failed or cancelled task keeps its byte counters and progress, but shows the
//! "no complete digest" warning instead of any hash value.

use diskhash_core::report::ReportStatus;
use diskhash_core::task::{ReadErrorClass, ReadErrorRecord, TaskResult, TaskState};
use diskhash_core::util::{human_bytes, human_duration};
use eframe::egui::{self, RichText};

use crate::app::DiskHashApp;
use crate::support;
use crate::theme::space;
use crate::widgets::{self, Tone};

pub(crate) fn show(app: &mut DiskHashApp, ui: &mut egui::Ui) {
    let p = app.palette;
    let Some(result) = app.last_result.clone() else {
        return;
    };

    let mut copy: Option<(String, String)> = None;
    let mut open = false;
    let mut reveal = false;
    let mut retry = false;

    // ── 状态 ──
    ui.horizontal(|ui| {
        let tone = result_tone(result.state);
        let (fg, bg) = tone.colors(&p);
        widgets::chip(ui, result.state.label_zh(), fg, bg);
        ui.add_space(space::SM);
        widgets::wrapped(
            ui,
            RichText::new(format!(
                "{}  {}",
                result.device.device_path,
                result.device.display_model()
            ))
            .monospace(),
        );
    });

    if let Some(failure) = &result.failure {
        ui.add_space(space::SM);
        let code = failure
            .win32_code
            .map(|code| format!("（Win32 错误 {code}）"))
            .unwrap_or_default();
        let tone = Tone::Bad;
        widgets::banner(
            ui,
            &p,
            tone,
            &format!("{}：{}{}", failure.kind.label_zh(), failure.message, code),
        );
    }

    // ── 目标范围 ──
    ui.add_space(space::SM);
    widgets::muted(ui, &p, target_text(&result));
    if let Some(identity) = &result.identity {
        ui.add_space(space::XS);
        let reliable = if identity.reliable_fields.is_empty() {
            "无".to_string()
        } else {
            identity.reliable_fields.join("、")
        };
        widgets::muted(
            ui,
            &p,
            format!(
                "身份判定：{} · 可靠标识：{}",
                identity.verdict.label_zh(),
                reliable
            ),
        );
        if identity.verdict == diskhash_core::device::IdentityVerdict::Indeterminate {
            widgets::banner(
                ui,
                &p,
                Tone::Warn,
                "身份无法可靠确认；本任务在开始读取前已取得显式确认。",
            );
        }
    }

    // ── 读取统计 ──
    ui.add_space(space::SM);
    ui.horizontal_wrapped(|ui| {
        widgets::metric(
            ui,
            &p,
            "已读取",
            &format!(
                "{} / {}",
                human_bytes(result.bytes_read),
                human_bytes(result.total_bytes)
            ),
        );
        widgets::metric(
            ui,
            &p,
            "完成度",
            &format!("{:.4}%", result.percent() * 100.0),
        );
        widgets::metric(ui, &p, "耗时", &human_duration(result.duration()));
        widgets::metric(ui, &p, "读取调用", &format!("{} 次", result.read_calls));
        widgets::metric(
            ui,
            &p,
            "读取错误",
            &format!("{} 条", result.read_errors.len()),
        );
        widgets::metric(ui, &p, "块大小", &human_bytes(result.block_size));
    });

    // ── 摘要 ──
    ui.add_space(space::MD);
    if result.has_complete_hashes() {
        ui.label(RichText::new("哈希摘要").strong());
        ui.add_space(space::XS);
        for hash in &result.hashes {
            ui.horizontal(|ui| {
                ui.label(RichText::new(hash.algorithm.canonical_name()).strong());
                ui.label(
                    RichText::new(format!("{} 位", hash.digest_bits))
                        .small()
                        .color(p.ink_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::secondary_button(ui, &p, "复制", true).clicked() {
                        copy = Some((
                            hash.algorithm.canonical_name().to_string(),
                            hash.digest_hex.clone(),
                        ));
                    }
                });
            });
            widgets::mono(ui, &hash.digest_hex);
            ui.add_space(space::SM);
        }
    } else {
        widgets::banner(
            ui,
            &p,
            Tone::Warn,
            "未生成完整摘要：任务未完整成功，已读取的部分字节不能作为整盘哈希。",
        );
    }

    // ── 报告 ──
    ui.add_space(space::MD);
    widgets::divider(ui, &p);
    ui.add_space(space::SM);
    match app.last_report_status.clone() {
        ReportStatus::NotRequested => {
            widgets::muted(ui, &p, "报告：未生成。");
        }
        ReportStatus::Written { path } => {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("报告已写入").color(p.ok).strong());
                ui.add_space(space::XS);
                widgets::mono(ui, path.display().to_string());
            });
            ui.add_space(space::XS);
            ui.horizontal(|ui| {
                if widgets::secondary_button(ui, &p, "打开报告", true).clicked() {
                    open = true;
                }
                ui.add_space(space::XS);
                if widgets::secondary_button(ui, &p, "定位报告", true).clicked() {
                    reveal = true;
                }
            });
            if open {
                if let Err(error) = support::open_path(&path) {
                    app.notice = Some((error, true));
                }
            }
            if reveal {
                if let Err(error) = support::reveal_path(&path) {
                    app.notice = Some((error, true));
                }
            }
        }
        ReportStatus::Failed { path, error } => {
            widgets::banner(
                ui,
                &p,
                Tone::Bad,
                &format!("报告写入失败：{}（{error}）", path.display()),
            );
            if result.state == TaskState::Completed {
                ui.add_space(space::XS);
                widgets::muted(ui, &p, "哈希结果仍然有效并已显示；可以重试导出报告。");
            }
            ui.add_space(space::XS);
            if widgets::secondary_button(ui, &p, "重试导出报告", true).clicked() {
                retry = true;
            }
        }
    }

    // ── 读取错误详情 ──
    if !result.read_errors.is_empty() {
        ui.add_space(space::SM);
        egui::CollapsingHeader::new(format!("读取错误详情（{}）", result.read_errors.len()))
            .default_open(false)
            .show(ui, |ui| {
                ui.add_space(space::XS);
                for error in &result.read_errors {
                    read_error_row(ui, &p, error);
                }
            });
    }

    if let Some((name, digest)) = copy {
        ui.ctx().copy_text(digest);
        app.notice = Some((format!("已复制 {name} 摘要"), false));
    }
    if retry {
        app.retry_report();
    }
}

fn result_tone(state: TaskState) -> Tone {
    match state {
        TaskState::Completed => Tone::Ok,
        TaskState::Failed => Tone::Bad,
        TaskState::Cancelled => Tone::Warn,
        _ => Tone::Neutral,
    }
}

fn target_text(result: &TaskResult) -> String {
    match &result.partition {
        Some(partition) => format!(
            "目标范围：分区 {} · {} · 偏移 {} 字节 · 长度 {} 字节（{}）",
            partition.display_title(),
            partition.table_style(),
            result.target.start_offset,
            result.target.length,
            human_bytes(result.target.length)
        ),
        None => format!(
            "目标范围：整盘 · 偏移 {} 字节 · 长度 {} 字节（{}）",
            result.target.start_offset,
            result.target.length,
            human_bytes(result.target.length)
        ),
    }
}

fn read_error_row(ui: &mut egui::Ui, p: &crate::theme::Palette, error: &ReadErrorRecord) {
    let record = error;
    let (label, tone) = if record.fatal {
        ("致命", Tone::Bad)
    } else if record.error_class == ReadErrorClass::PartialRead {
        ("短读", Tone::Warn)
    } else {
        ("可恢复", Tone::Info)
    };
    let (fg, bg) = tone.colors(p);

    ui.horizontal_wrapped(|ui| {
        widgets::chip(ui, label, fg, bg);
        ui.add_space(space::XS);
        widgets::chip(ui, error.error_class.label_zh(), p.ink_muted, p.bg_window);
        ui.add_space(space::XS);
        widgets::wrapped(
            ui,
            format!(
                "偏移 {} · 请求 {} · 实际 {} · Win32 {} · 重试 {}",
                record.offset,
                record.requested_bytes,
                record
                    .actual_bytes
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "—".to_string()),
                record
                    .win32_code
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "—".to_string()),
                record.retries
            ),
        );
    });
    let split_text = match error.split {
        Some(split) if split.depth > 0 => format!(
            "拆分深度 {} · 区域 偏移 {} 长度 {}",
            split.depth, split.region_start, split.region_len
        ),
        Some(_) => "未拆分（原块重试）".to_string(),
        None => "未拆分".to_string(),
    };
    widgets::muted(ui, p, split_text);
    widgets::muted(ui, p, &record.message);
    ui.add_space(space::SM);
}
