//! HTML rendering for the self-contained report.
//!
//! Two hard rules:
//! * every external string is HTML-escaped in a text context;
//! * the document references no external resource (no http/https, no `<link>`,
//!   no `<img>`, no `<script src>`).

use std::fmt::Write as _;
use std::time::Duration;

use crate::task::TaskState;
use crate::util::{format_utc, human_bytes, human_duration};

use super::{DigestStream, HtmlReport};

/// Render the complete standalone HTML document.
pub fn render_html(report: &HtmlReport) -> String {
    let mut h = String::with_capacity(64 * 1024);

    h.push_str("<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n");
    h.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    h.push_str("<meta name=\"generator\" content=\"DiskHash\">\n");
    let _ = writeln!(
        h,
        "<title>DiskHash 报告 — {}</title>",
        escape_html(&report.task_id)
    );
    h.push_str("<style>");
    h.push_str(REPORT_CSS);
    h.push_str("</style>\n</head>\n<body>\n<main class=\"page\">\n");

    render_masthead(&mut h, report);
    render_status(&mut h, report);
    render_task_summary(&mut h, report);
    h.push_str("<div class=\"columns\">\n");
    render_device(&mut h, report);
    render_read_summary(&mut h, report);
    h.push_str("</div>\n");
    render_hashes(&mut h, report);
    render_unreadable_ranges(&mut h, report);
    render_read_errors(&mut h, report);
    render_environment(&mut h, report);
    render_limitations(&mut h, report);

    let _ = writeln!(
        h,
        "<footer>DiskHash {} · 构建 {} · 报告 schema {} · 报告生成于 {} · 本文件不包含任何外部网络资源。</footer>",
        escape_html(&report.app_version),
        escape_html(&report.build_timestamp),
        escape_html(&report.schema_version),
        escape_html(&format_utc(&report.report_created_at)),
    );
    h.push_str("</main>\n<script>");
    h.push_str(REPORT_JS);
    h.push_str("</script>\n</body>\n</html>\n");

    h
}

fn render_masthead(h: &mut String, report: &HtmlReport) {
    h.push_str("<header class=\"masthead\">\n<div class=\"masthead-title\">\n");
    h.push_str("<div class=\"brand\">DiskHash · Physical Disk Hash</div>\n");
    h.push_str("<h1>物理磁盘哈希报告</h1>\n</div>\n");
    h.push_str("<dl class=\"masthead-meta\">\n");
    let _ = writeln!(
        h,
        "<div><dt>任务</dt><dd><code>{}</code></dd></div>",
        escape_html(&report.task_id)
    );
    let _ = writeln!(
        h,
        "<div><dt>生成于</dt><dd>{}</dd></div>",
        escape_html(&format_utc(&report.report_created_at))
    );
    h.push_str("</dl>\n</header>\n");
}

fn render_status(h: &mut String, report: &HtmlReport) {
    let class = status_class(report.hash_status);
    let _ = writeln!(h, "<section class=\"status {class}\">");
    let _ = writeln!(
        h,
        "<div class=\"status-line\"><span class=\"dot\"></span><strong>哈希状态：{}</strong></div>",
        escape_html(report.hash_status.label_zh())
    );
    let complete = !report.hashes.is_empty() && report.hashes.iter().all(|hash| hash.complete);
    if report.read.bytes_zero_filled > 0 {
        let _ = writeln!(
            h,
            "<p class=\"status-note\">设备实读 {} / 目标 {}（{}），零填充 {}，共处理 {}（{}）</p>",
            escape_html(&human_bytes(report.read.bytes_read)),
            escape_html(&human_bytes(report.read.target_bytes)),
            percent_text(report.read.bytes_read, report.read.target_bytes),
            escape_html(&human_bytes(report.read.bytes_zero_filled)),
            escape_html(&human_bytes(report.read.bytes_processed)),
            percent_text(report.read.bytes_processed, report.read.target_bytes),
        );
        if complete {
            let _ = writeln!(
                h,
                "<p class=\"status-detail\"><strong>零填充</strong>：{} 个不可读范围、{} 字节以 0x00 填充后参与摘要；被替代范围的原始内容无法确认，摘要可能与完好介质上的哈希相同，也可能不同。</p>",
                report.unreadable_ranges.len(),
                report.read.bytes_zero_filled
            );
        } else {
            let _ = writeln!(
                h,
                "<p class=\"status-detail\"><strong>零填充</strong>：{} 个不可读范围、{} 字节以 0x00 替代；任务未完成，未生成完整摘要。</p>",
                report.unreadable_ranges.len(),
                report.read.bytes_zero_filled
            );
        }
    } else {
        let _ = writeln!(
            h,
            "<p class=\"status-note\">实际读取 {} / 目标 {}（{}）</p>",
            escape_html(&human_bytes(report.read.bytes_read)),
            escape_html(&human_bytes(report.read.target_bytes)),
            percent_text(report.read.bytes_read, report.read.target_bytes)
        );
    }
    if let Some(failure) = &report.failure {
        let code = failure
            .win32_code
            .map(|code| format!("（Win32 错误 {code}）"))
            .unwrap_or_default();
        let _ = writeln!(
            h,
            "<p class=\"status-detail\"><strong>失败原因</strong>：{} — {}{}</p>",
            escape_html(failure.kind.label_zh()),
            escape_html(&failure.message),
            escape_html(&code)
        );
    }
    h.push_str("</section>\n");
}

fn render_task_summary(h: &mut String, report: &HtmlReport) {
    section_start(h, "任务摘要");
    field(h, "任务 ID", &report.task_id);
    field(
        h,
        "哈希状态",
        &format!(
            "{}（{}）",
            report.hash_status.label_zh(),
            state_code(report.hash_status)
        ),
    );
    field_wide(h, "报告导出状态", &report.report_status);
    field(h, "报告生成时间", &format_utc(&report.report_created_at));
    field(h, "任务开始时间", &format_utc(&report.started_at));
    let finished = report
        .finished_at
        .as_ref()
        .map(format_utc)
        .unwrap_or_else(|| "—".to_string());
    field(h, "任务结束时间", &finished);
    field(
        h,
        "任务耗时",
        &human_duration(Duration::from_millis(report.read.duration_ms)),
    );
    field(h, "程序版本", &report.app_version);
    field(h, "构建时间", &report.build_timestamp);
    field(h, "报告 schema 版本", &report.schema_version);
    field(h, "目标类型", &report.target_type);
    if let Some(identity) = &report.identity {
        field(h, "设备身份判定", identity.verdict.label_zh());
        field(
            h,
            "可靠身份字段",
            &if identity.reliable_fields.is_empty() {
                "无（弱字段不足以确认身份）".to_string()
            } else {
                identity.reliable_fields.join("、")
            },
        );
        field_wide(h, "身份判定依据", &identity.reasons.join("；"));
    }
    match &report.partition {
        Some(partition) => {
            field(h, "分区表类型", partition.table_style());
            field(h, "分区编号", &partition.index.to_string());
            field(h, "分区类型", opt(&partition.partition_type));
            field(h, "分区类型标识", opt(&partition.partition_type_id));
            field(
                h,
                "分区起始偏移",
                &format!(
                    "{} 字节（{}）",
                    partition.offset_bytes,
                    human_bytes(partition.offset_bytes)
                ),
            );
            field(
                h,
                "分区长度",
                &format!(
                    "{} 字节（{}）",
                    partition.length_bytes,
                    human_bytes(partition.length_bytes)
                ),
            );
            field(h, "分区盘符", &opt_char(partition.drive_letter));
            field(h, "分区卷标", opt(&partition.label));
            field(h, "文件系统", opt(&partition.file_system));
            field(h, "加密标记", opt(&partition.encryption));
        }
        None => field(h, "目标范围", "整盘（偏移 0 至设备末尾）"),
    }
    section_end(h);
}

fn render_device(h: &mut String, report: &HtmlReport) {
    let d = &report.device;
    section_start(h, "设备信息");
    field(h, "设备路径", &d.device_path);
    field(h, "设备编号", &format!("PhysicalDrive{}", d.device_number));
    field(h, "接口路径", opt(&d.interface_path));
    field(h, "型号", opt(&d.model));
    field(h, "厂商", opt(&d.vendor));
    field(h, "序列号", opt(&d.serial));
    field(
        h,
        "容量",
        &format!("{} 字节（{}）", d.size_bytes, human_bytes(d.size_bytes)),
    );
    field(h, "逻辑扇区大小", &opt_number(d.logical_sector_size));
    field(h, "物理扇区大小", &opt_number(d.physical_sector_size));
    field(h, "总线类型", opt(&d.bus_type));
    field(
        h,
        "设备类型",
        &d.device_type
            .map(|value| value.to_string())
            .unwrap_or_else(|| "未知/不可用".to_string()),
    );
    field(h, "可移动介质", yes_no(d.removable));
    field(h, "系统盘", yes_no(d.is_system_disk));
    field(
        h,
        "信息完整性",
        if d.is_complete_info() {
            "完整"
        } else {
            "部分（字段缺失时显示未知/不可用）"
        },
    );
    if let Some(note) = &d.info_note {
        field_wide(h, "备注", note);
    }
    section_end(h);
}

fn render_read_summary(h: &mut String, report: &HtmlReport) {
    let r = &report.read;
    section_start(h, "读取统计");
    field(
        h,
        "实际读取起始偏移",
        &format!("{} 字节（{}）", r.start_offset, human_bytes(r.start_offset)),
    );
    field(
        h,
        "目标范围长度",
        &format!("{} 字节（{}）", r.target_bytes, human_bytes(r.target_bytes)),
    );
    field(
        h,
        "设备实读字节数",
        &format!("{} 字节（{}）", r.bytes_read, human_bytes(r.bytes_read)),
    );
    field(
        h,
        "零填充字节数",
        &format!(
            "{} 字节（{}）",
            r.bytes_zero_filled,
            human_bytes(r.bytes_zero_filled)
        ),
    );
    field(
        h,
        "参与摘要字节数",
        &format!(
            "{} 字节（{}）",
            r.bytes_processed,
            human_bytes(r.bytes_processed)
        ),
    );
    field(
        h,
        "设备可读比例",
        &percent_text(r.bytes_read, r.target_bytes),
    );
    field(
        h,
        "读取块大小",
        &format!("{} 字节（{}）", r.block_size, human_bytes(r.block_size)),
    );
    field(
        h,
        "最小读取粒度",
        &format!(
            "{} 字节（{}）",
            report.min_read_unit,
            human_bytes(report.min_read_unit)
        ),
    );
    field(h, "读取错误策略", report.read_error_policy.label_zh());
    field(h, "读取调用次数", &r.read_calls.to_string());
    field(
        h,
        "读取耗时",
        &human_duration(Duration::from_millis(r.read_duration_ms)),
    );
    field(
        h,
        "平均吞吐",
        &format!(
            "{}/s",
            human_bytes(r.average_bytes_per_second.max(0.0) as u64)
        ),
    );
    field(
        h,
        "不可读范围数",
        &report.unreadable_ranges.len().to_string(),
    );
    field(
        h,
        "读取错误记录数",
        &if report.read_errors_omitted > 0 {
            format!(
                "{}（另有 {} 条超出上限未保留）",
                report.read_errors.len(),
                report.read_errors_omitted
            )
        } else {
            report.read_errors.len().to_string()
        },
    );
    section_end(h);
}

fn render_hashes(h: &mut String, report: &HtmlReport) {
    h.push_str("<section class=\"block\">\n<h2>哈希结果</h2>\n");
    if report.hashes.is_empty() {
        h.push_str(
            "<div class=\"notice\">该任务未完整成功，未生成完整摘要。已读取的部分字节不能作为目标范围哈希使用。</div>\n",
        );
        h.push_str("</section>\n");
        return;
    }

    h.push_str("<div class=\"table-wrap\"><table class=\"grid digest-table\">\n");
    h.push_str("<thead><tr><th>算法</th><th>标准</th><th>摘要值（十六进制）</th><th class=\"no-print\">操作</th></tr></thead>\n<tbody>\n");
    for (index, hash) in report.hashes.iter().enumerate() {
        let row_class = if hash.complete {
            ""
        } else {
            " class=\"incomplete\""
        };
        let _ = writeln!(
            h,
            "<tr{}><td class=\"alg\"><strong>{}</strong><span class=\"dim\">{} bit</span></td><td class=\"std\">{}</td><td><code class=\"digest\" id=\"hash-{}\">{}</code></td><td class=\"no-print\"><button type=\"button\" class=\"copy\" data-copy=\"hash-{}\">复制</button></td></tr>",
            row_class,
            escape_html(hash.algorithm.canonical_name()),
            hash.digest_bits,
            escape_html(hash.algorithm.standard_reference()),
            index,
            escape_html(&hash.digest_hex),
            index
        );
    }
    h.push_str("</tbody>\n</table>\n</div>\n");
    match report.digest_stream {
        DigestStream::DeviceBytes => {
            h.push_str(
                "<p class=\"muted\">摘要覆盖的字节流：设备实际返回的全部字节，未做任何填充或替换。</p>\n",
            );
        }
        DigestStream::DeviceBytesWithZeroFill => {
            h.push_str(
                "<div class=\"notice\">摘要覆盖的字节流：设备实际返回的字节 + 不可读范围以 0x00 填充。摘要覆盖完整目标范围，但被替代范围的原始内容无法确认：摘要可能与完好介质上的哈希相同，也可能不同，不能作为介质内容未被替换的证明。</div>\n",
            );
        }
    }
    if report.hashes.iter().any(|hash| !hash.complete) {
        h.push_str("<div class=\"notice\">注意：存在未覆盖完整目标范围的摘要，不能作为目标范围哈希使用。</div>\n");
    }
    h.push_str("</section>\n");
}

/// Final unreadable ranges: one row per range, already merged when contiguous.
/// The whole section is omitted when there is nothing to show.
fn render_unreadable_ranges(h: &mut String, report: &HtmlReport) {
    if report.unreadable_ranges.is_empty() {
        return;
    }
    h.push_str("<section class=\"block\">\n<h2>不可读范围（零填充）</h2>\n");
    let total: u64 = report
        .unreadable_ranges
        .iter()
        .map(|range| range.length)
        .fold(0u64, u64::saturating_add);
    let _ = writeln!(
        h,
        "<p class=\"muted\">共 {} 个范围、{} 字节（{}），在读取策略「{}」下以 0x00 填充。偏移为设备绝对偏移。</p>",
        report.unreadable_ranges.len(),
        total,
        escape_html(&human_bytes(total)),
        escape_html(report.read_error_policy.label_zh())
    );
    h.push_str("<div class=\"table-wrap\"><table class=\"grid\">\n");
    h.push_str("<thead><tr><th>起始偏移</th><th>长度</th><th>结束偏移</th><th>Win32 错误码</th><th>最终重试</th><th>拆分深度</th><th>填充字节</th></tr></thead>\n<tbody>\n");
    for range in &report.unreadable_ranges {
        let _ = writeln!(
            h,
            "<tr><td>{}</td><td>{}（{}）</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>0x{:02X}</td></tr>",
            range.offset,
            range.length,
            escape_html(&human_bytes(range.length)),
            range.offset.saturating_add(range.length),
            range.win32_code,
            range.retry_count,
            range.split_depth,
            range.fill_byte
        );
    }
    h.push_str("</tbody>\n</table>\n</div>\n</section>\n");
}

fn render_read_errors(h: &mut String, report: &HtmlReport) {
    h.push_str("<section class=\"block\">\n<h2>读取错误与重试</h2>\n");
    if report.read_errors.is_empty() {
        let _ = writeln!(
            h,
            "<p class=\"muted\">无读取错误记录。恢复链：每个范围最多重试 {} 次，失败后按扇区对齐拆分，直到范围不大于最小读取粒度 {} 字节；任何重试、短读或拆分都会记录。</p>",
            crate::task::MAX_RETRIES_PER_READ,
            report.min_read_unit
        );
        h.push_str("</section>\n");
        return;
    }

    if report.read_errors_omitted > 0 {
        let _ = writeln!(
            h,
            "<p class=\"muted\">仅保留前 {} 条明细，另有 {} 条超出上限未保留；不可读范围始终完整记录。</p>",
            report.read_errors.len(),
            report.read_errors_omitted
        );
    }
    h.push_str("<div class=\"table-wrap\"><table class=\"grid\">\n");
    h.push_str("<thead><tr><th>偏移</th><th>请求字节</th><th>实际字节</th><th>Win32 错误码</th><th>分类</th><th>处理</th><th>重试</th><th>拆分</th><th>说明</th></tr></thead>\n<tbody>\n");
    for error in &report.read_errors {
        let actual = error
            .actual_bytes
            .map(|v| v.to_string())
            .unwrap_or_else(|| "—".to_string());
        let code = error
            .win32_code
            .map(|v| v.to_string())
            .unwrap_or_else(|| "—".to_string());
        let split = error
            .split
            .map(|split| {
                if split.depth == 0 {
                    "原块重试".to_string()
                } else {
                    format!(
                        "深度 {}，区域 {} + {}",
                        split.depth, split.region_start, split.region_len
                    )
                }
            })
            .unwrap_or_else(|| "—".to_string());
        let _ = writeln!(
            h,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            error.offset,
            error.requested_bytes,
            escape_html(&actual),
            escape_html(&code),
            escape_html(error.error_class.label_zh()),
            action_badge(error),
            error.retries,
            escape_html(&split),
            escape_html(&error.message)
        );
    }
    h.push_str("</tbody>\n</table>\n</div>\n</section>\n");
}

/// How the runner acted on a failed attempt. The fatal case keeps its own
/// styling so a reader can still tell a stopped task from a recovered one.
fn action_badge(error: &crate::task::ReadErrorRecord) -> String {
    match error.action {
        crate::task::ReadErrorAction::Abort => {
            "<span class=\"badge fatal\">终止（任务失败）</span>".to_string()
        }
        crate::task::ReadErrorAction::ZeroFill => {
            "<span class=\"badge fill\">零填充（已继续）</span>".to_string()
        }
        other => format!("<span class=\"badge\">{}</span>", other.label_zh()),
    }
}

fn render_environment(h: &mut String, report: &HtmlReport) {
    let e = &report.environment;
    section_start(h, "运行环境");
    field(h, "Windows 版本", &e.windows_version);
    field(h, "程序架构", &e.architecture);
    field(
        h,
        "权限级别",
        if e.elevated {
            "已提升（管理员）"
        } else {
            "未提升（可能无法打开物理磁盘）"
        },
    );
    field(h, "主机名", opt(&e.hostname));
    field(h, "程序版本", &e.app_version);
    field(h, "构建时间", &e.build_timestamp);
    field(h, "报告 schema 版本", &report.schema_version);
    section_end(h);
}

fn render_limitations(h: &mut String, report: &HtmlReport) {
    h.push_str("<section class=\"block\">\n<h2>一致性与使用限制</h2>\n<ol class=\"limits\">\n");
    for item in &report.limitations {
        let _ = writeln!(h, "<li>{}</li>", escape_html(item));
    }
    h.push_str("</ol>\n</section>\n");
}

fn section_start(h: &mut String, title: &str) {
    let _ = writeln!(
        h,
        "<section class=\"block\">\n<h2>{}</h2>\n<div class=\"fields\">",
        escape_html(title)
    );
}

fn section_end(h: &mut String) {
    h.push_str("</div>\n</section>\n");
}

/// One label/value pair inside a field grid.
fn field(h: &mut String, label: &str, value: &str) {
    let _ = writeln!(
        h,
        "<div class=\"field\"><span class=\"k\">{}</span><span class=\"v\">{}</span></div>",
        escape_html(label),
        escape_html(value)
    );
}

/// A field that must span the whole grid: long prose or a full path.
fn field_wide(h: &mut String, label: &str, value: &str) {
    let _ = writeln!(
        h,
        "<div class=\"field wide\"><span class=\"k\">{}</span><span class=\"v\">{}</span></div>",
        escape_html(label),
        escape_html(value)
    );
}

fn opt(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("未知/不可用")
}

fn opt_char(value: Option<char>) -> String {
    value
        .map(|letter| format!("{letter}:"))
        .unwrap_or_else(|| "未知/不可用".to_string())
}

fn opt_number(value: Option<u32>) -> String {
    value
        .map(|v| format!("{v} 字节"))
        .unwrap_or_else(|| "未知/不可用".to_string())
}

fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "是",
        Some(false) => "否",
        None => "未知",
    }
}

fn percent(bytes_read: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        bytes_read as f64 / total as f64 * 100.0
    }
}

/// Percentage for display. Never renders `100.0000%` unless the byte count
/// really equals a non-zero target: rounding up would claim coverage the read
/// pass does not have.
fn percent_text(bytes: u64, total: u64) -> String {
    if total == 0 {
        return "0.0000%".to_string();
    }
    if bytes >= total {
        return "100.0000%".to_string();
    }
    let rendered = format!("{:.4}%", percent(bytes, total));
    if rendered == "100.0000%" {
        "<100.0000%".to_string()
    } else {
        rendered
    }
}

fn status_class(state: TaskState) -> &'static str {
    match state {
        TaskState::Completed => "ok",
        TaskState::CompletedWithZeroFill => "warn",
        TaskState::Failed => "bad",
        TaskState::Cancelled => "warn",
        _ => "pending",
    }
}

fn state_code(state: TaskState) -> &'static str {
    match state {
        TaskState::Pending => "pending",
        TaskState::Opening => "opening",
        TaskState::Reading => "reading",
        TaskState::Finalizing => "finalizing",
        TaskState::Cancelling => "cancelling",
        TaskState::Completed => "completed",
        TaskState::CompletedWithZeroFill => "completed_with_zero_fill",
        TaskState::Failed => "failed",
        TaskState::Cancelled => "cancelled",
    }
}

/// Escape a string for HTML text / attribute contexts.
pub(crate) fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 16);
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            // Strip control characters that could corrupt the document; keep tabs/newlines.
            c if c.is_control() && c != '\n' && c != '\t' => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

const REPORT_CSS: &str = r#"
:root {
  color-scheme: light;
  --bg: #f4f6f8;
  --panel: #ffffff;
  --ink: #1c2430;
  --muted: #5c6a7a;
  --line: #d8dfe7;
  --ok: #1d7a46;
  --ok-bg: #e7f5ec;
  --bad: #b3261e;
  --bad-bg: #fdecea;
  --warn: #8a5a00;
  --warn-bg: #fff4d6;
}
* { box-sizing: border-box; }
html, body { margin: 0; padding: 0; }
body {
  background: var(--bg);
  color: var(--ink);
  font-family: "Segoe UI", "Microsoft YaHei", system-ui, -apple-system, sans-serif;
  font-size: 13px;
  line-height: 1.45;
}
.page { max-width: 1200px; margin: 0 auto; padding: 16px 18px 24px; }
.masthead {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  justify-content: space-between;
  gap: 6px 24px;
  border-bottom: 2px solid var(--line);
  padding-bottom: 8px;
  margin-bottom: 10px;
}
.brand { font-size: 11px; font-weight: 700; letter-spacing: 2px; text-transform: uppercase; color: var(--muted); }
h1 { font-size: 20px; margin: 2px 0 0; }
.masthead-meta { display: flex; flex-wrap: wrap; gap: 4px 20px; margin: 0; }
.masthead-meta div { display: flex; gap: 6px; align-items: baseline; }
.masthead-meta dt { color: var(--muted); font-size: 12px; }
.masthead-meta dd { margin: 0; font-size: 12px; }
.masthead-meta code { font-family: Consolas, "Cascadia Mono", monospace; }
.status {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 4px 18px;
  border: 1px solid var(--line);
  border-left-width: 5px;
  border-radius: 6px;
  background: var(--panel);
  padding: 7px 12px;
  margin: 0 0 10px;
}
.status.ok { border-left-color: var(--ok); background: var(--ok-bg); }
.status.bad { border-left-color: var(--bad); background: var(--bad-bg); }
.status.warn { border-left-color: var(--warn); background: var(--warn-bg); }
.status.pending { border-left-color: var(--muted); }
.status-line { font-size: 14px; display: flex; align-items: center; gap: 7px; }
.status .dot { width: 8px; height: 8px; border-radius: 50%; background: currentColor; opacity: .7; }
.status.ok .status-line { color: var(--ok); }
.status.bad .status-line { color: var(--bad); }
.status.warn .status-line { color: var(--warn); }
.status-note { margin: 0; color: var(--muted); font-size: 12px; }
.status-detail { margin: 0; flex-basis: 100%; font-size: 12.5px; }
.notice {
  border: 1px solid #e3c26b;
  background: #fff8e1;
  border-radius: 6px;
  padding: 7px 10px;
  font-weight: 600;
  margin: 8px 0 0;
}
.muted { color: var(--muted); margin: 0; font-size: 12px; }
.columns { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(380px, 100%), 1fr)); gap: 10px; }
.block {
  background: var(--panel);
  border: 1px solid var(--line);
  border-radius: 6px;
  padding: 9px 12px 10px;
  margin: 0 0 10px;
  min-width: 0;
}
.columns .block { margin-bottom: 0; }
h2 {
  font-size: 13px;
  font-weight: 700;
  letter-spacing: .5px;
  margin: 0 0 7px;
  padding-bottom: 4px;
  border-bottom: 1px solid var(--line);
}
.fields {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(250px, 100%), 1fr));
  gap: 2px 16px;
}
.field {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
  padding: 1px 0;
  border-bottom: 1px dotted var(--line);
}
.field.wide { grid-column: 1 / -1; }
.field .k { flex: 0 0 auto; min-width: 92px; color: var(--muted); font-size: 12px; }
.field .v { min-width: 0; overflow-wrap: anywhere; }
.table-wrap { overflow-x: auto; }
table.grid { width: 100%; border-collapse: collapse; font-size: 12px; }
table.grid th, table.grid td {
  text-align: left;
  vertical-align: top;
  padding: 4px 8px;
  border-bottom: 1px solid var(--line);
}
table.grid thead th { background: #eef2f6; font-size: 12px; white-space: nowrap; }
table.grid tbody tr:last-child th, table.grid tbody tr:last-child td { border-bottom: none; }
.digest-table td.alg { white-space: nowrap; }
.digest-table td.alg .dim { color: var(--muted); margin-left: 6px; }
.digest-table td.std { white-space: nowrap; color: var(--muted); }
.digest-table td { word-break: break-all; }
code.digest {
  font-family: Consolas, "Cascadia Mono", monospace;
  font-size: 12px;
  background: #f3f5f8;
  border: 1px solid var(--line);
  border-radius: 4px;
  padding: 2px 6px;
  display: inline-block;
}
button.copy {
  font: inherit;
  font-size: 12px;
  padding: 2px 10px;
  border-radius: 4px;
  border: 1px solid #8ea3b8;
  background: #fff;
  color: var(--ink);
  cursor: pointer;
  white-space: nowrap;
}
button.copy:hover { background: #eef4fa; }
tr.incomplete td { background: #fff4d6; }
.badge {
  display: inline-block;
  font-size: 11px;
  padding: 0 7px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: #eef2f6;
  white-space: nowrap;
}
.badge.fatal { color: var(--bad); background: var(--bad-bg); border-color: #efb4ae; }
.badge.fill { color: var(--warn); background: var(--warn-bg); border-color: #e3c26b; }
ol.limits { margin: 0; padding-left: 18px; font-size: 12px; }
ol.limits li { margin: 2px 0; }
footer {
  margin-top: 12px;
  padding-top: 8px;
  border-top: 1px solid var(--line);
  color: var(--muted);
  font-size: 11.5px;
}
@media print {
  body { background: #fff; }
  .page { max-width: none; padding: 0; }
  .no-print, button.copy { display: none !important; }
  h2 { break-after: avoid; }
  section, table, ol.limits li { break-inside: avoid; }
  a { color: inherit; text-decoration: none; }
}
"#;

const REPORT_JS: &str = r#"
(function () {
  function fallbackCopy(text) {
    var area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.left = '-9999px';
    document.body.appendChild(area);
    area.select();
    var ok = false;
    try {
      ok = document.execCommand('copy');
    } catch (e) {
      ok = false;
    }
    document.body.removeChild(area);
    return ok;
  }
  var buttons = document.querySelectorAll('button.copy');
  for (var i = 0; i < buttons.length; i++) {
    (function (button) {
      button.addEventListener('click', function () {
        var target = document.getElementById(button.getAttribute('data-copy'));
        if (!target) {
          return;
        }
        var text = target.textContent || '';
        var finish = function (ok) {
          var previous = button.textContent;
          button.textContent = ok ? '已复制' : '复制失败，请手动选择';
          window.setTimeout(function () {
            button.textContent = previous;
          }, 1600);
        };
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).then(
            function () { finish(true); },
            function () { finish(fallbackCopy(text)); }
          );
        } else {
          finish(fallbackCopy(text));
        }
      });
    })(buttons[i]);
  }
})();
"#;
