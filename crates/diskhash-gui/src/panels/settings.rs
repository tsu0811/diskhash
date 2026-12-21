//! Hash algorithms, the read settings row and the HTML report option.

use diskhash_core::hashing::Algorithm;
use diskhash_core::task::{
    ReadErrorPolicy, BLOCK_SIZE_OPTIONS_MIB, DEFAULT_MIN_READ_UNIT, FINE_MIN_READ_UNIT,
};
use eframe::egui::{self, RichText};

use crate::app::DiskHashApp;
use crate::theme::{space, Palette};
use crate::widgets::{self, Tone};

/// Selectable bad-sector isolation granularities, coarse first.
const MIN_READ_UNIT_OPTIONS: [(u64, &str); 2] = [
    (DEFAULT_MIN_READ_UNIT, "标准 · 32 KiB"),
    (FINE_MIN_READ_UNIT, "精细 · 4 KiB"),
];

pub(crate) fn min_read_unit_label(value: u64) -> &'static str {
    MIN_READ_UNIT_OPTIONS
        .iter()
        .find(|(candidate, _)| *candidate == value)
        .map(|(_, label)| *label)
        .unwrap_or("自定义")
}

/// The one option that stays out of the main row: how finely a bad region is
/// isolated before it is given up on.
pub(crate) fn advanced_section(app: &mut DiskHashApp, ui: &mut egui::Ui, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label("坏块定位粒度");
        ui.add_space(space::SM);
        egui::ComboBox::from_id_salt("min_read_unit_combo")
            .selected_text(min_read_unit_label(app.min_read_unit))
            .width(180.0)
            .show_ui(ui, |ui| {
                for (value, label) in MIN_READ_UNIT_OPTIONS {
                    ui.selectable_value(&mut app.min_read_unit, value, label);
                }
            });
    });
    ui.add_space(space::XS);
    widgets::muted(
        ui,
        p,
        format!(
            "读取失败时先重试 {} 次，再按扇区对齐拆分，直到范围不大于 {} 字节；粒度越细，坏块被填充的范围越小，但读取尝试次数显著增加。",
            diskhash_core::task::MAX_RETRIES_PER_READ,
            app.min_read_unit
        ),
    );
}

pub(crate) fn show(app: &mut DiskHashApp, ui: &mut egui::Ui) {
    let p = app.palette;
    let height = ui.available_height();
    let mut set_all: Option<bool> = None;
    let mut browse = false;

    // Nothing here is locked while a task runs: every task card carries the
    // configuration it was added with, so these controls only ever describe the
    // *next* task. Locking them belonged to the single-task model.
    widgets::card_fixed(ui, &p, "settings_card", height, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("哈希算法").heading().strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::secondary_button(ui, &p, "清空", true).clicked() {
                    set_all = Some(false);
                }
                ui.add_space(space::XS);
                if widgets::secondary_button(ui, &p, "全选", true).clicked() {
                    set_all = Some(true);
                }
            });
        });
        ui.add_space(space::XS);

        // One row while the panel is wide enough; wraps instead of clipping.
        ui.horizontal_wrapped(|ui| {
            for (index, algorithm) in Algorithm::ALL.iter().enumerate() {
                ui.add(egui::Checkbox::new(
                    &mut app.algorithms[index],
                    algorithm.canonical_name(),
                ));
            }
        });

        ui.add_space(space::SM);
        widgets::divider(ui, &p);
        ui.add_space(space::XS);

        // Read settings share one row: how much is read per request, what
        // happens to a range that never reads back, and the one option that
        // rarely matters (bad-sector isolation granularity) behind a button.
        ui.horizontal(|ui| {
            ui.label("单次读取量");
            ui.add_space(space::XS);
            egui::ComboBox::from_id_salt("block_size_combo")
                .selected_text(format!("{} MiB", app.block_size_mib))
                .width(96.0)
                .show_ui(ui, |ui| {
                    for mib in BLOCK_SIZE_OPTIONS_MIB {
                        ui.selectable_value(&mut app.block_size_mib, mib, format!("{mib} MiB"));
                    }
                });
            ui.add_space(space::MD);
            ui.label("读取错误策略");
            ui.add_space(space::XS);
            egui::ComboBox::from_id_salt("read_error_policy_combo")
                .selected_text(app.read_error_policy.label_zh())
                .width(150.0)
                .show_ui(ui, |ui| {
                    for policy in ReadErrorPolicy::ALL {
                        ui.selectable_value(&mut app.read_error_policy, policy, policy.label_zh());
                    }
                });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::secondary_button(ui, &p, "高级选项…", true).clicked() {
                    app.advanced_modal_open = true;
                }
            });
        });

        ui.add_space(space::XS);
        widgets::divider(ui, &p);
        ui.add_space(space::XS);

        ui.add(egui::Checkbox::new(&mut app.report_enabled, "HTML 报告"));
        // The path row stays put when the report is switched off — it only
        // greys out — so the layout does not jump and the destination can still
        // be read (and pre-filled for the next task).
        let report_on = app.report_enabled;
        ui.add_space(space::XS);
        report_path_row(app, ui, &p, report_on, &mut browse);
        if report_on && app.report_path.trim().is_empty() {
            ui.add_space(space::XS);
            let (fg, _) = Tone::Warn.colors(&p);
            widgets::wrapped(
                ui,
                RichText::new("报告路径为空：填写路径或取消勾选。")
                    .small()
                    .color(fg),
            );
        }
    });

    if let Some(value) = set_all {
        app.algorithms = [value; Algorithm::ALL.len()];
    }
    if browse {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("HTML 报告", &["html", "htm"])
            .set_file_name("DiskHash-Report.html")
            .save_file()
        {
            app.report_path = path.display().to_string();
        }
    }
}

/// Path row: the path is shown with its middle compressed so the drive and the
/// file name both stay visible; clicking the field switches to a real editor.
/// `enabled` is false when the HTML report is switched off — the row stays, it
/// just greys out.
fn report_path_row(
    app: &mut DiskHashApp,
    ui: &mut egui::Ui,
    p: &Palette,
    enabled: bool,
    browse: &mut bool,
) {
    let width = (ui.available_width() - 96.0).max(160.0);
    ui.horizontal(|ui| {
        if app.report_path_editing {
            let response = ui.add_enabled(
                enabled,
                egui::TextEdit::singleline(&mut app.report_path).desired_width(width),
            );
            if response.lost_focus() {
                app.report_path_editing = false;
            }
        } else {
            let shown = elide_path(&app.report_path, max_chars(ui, width));
            if widgets::path_field(ui, p, &shown, width, enabled).clicked() {
                app.report_path_editing = true;
            }
        }
        if widgets::secondary_button(ui, p, "浏览…", enabled).clicked() {
            *browse = true;
        }
    });
}

/// How many monospace characters fit into `width`.
fn max_chars(ui: &egui::Ui, width: f32) -> usize {
    let font_id = egui::FontId::monospace(crate::theme::font::MONO);
    let char_width = ui.fonts(|fonts| fonts.glyph_width(&font_id, '0')).max(1.0);
    (((width - 20.0) / char_width).floor() as usize).max(8)
}

/// Shorten a path in the middle, keeping the drive and the file name.
fn elide_path(path: &str, max_chars: usize) -> String {
    if path.chars().count() <= max_chars {
        return path.to_string();
    }
    let separator = if path.contains('\\') { '\\' } else { '/' };
    let parts: Vec<&str> = path.split(separator).collect();
    if parts.len() < 4 {
        return path.to_string();
    }
    let last = parts.len() - 1;
    let head = format!("{}{}{}{}", parts[0], separator, parts[1], separator);
    let candidate = format!("{head}……{}{}{}", parts[last - 1], separator, parts[last]);
    if candidate.chars().count() <= max_chars {
        return candidate;
    }
    let short = format!("{}{}……{}{}", parts[0], separator, separator, parts[last]);
    if short.chars().count() <= max_chars {
        return short;
    }
    parts[last].to_string()
}
