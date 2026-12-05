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

use super::HtmlReport;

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

    render_hero(&mut h, report);
    render_status(&mut h, report);
    render_task_summary(&mut h, report);
    render_device(&mut h, report);
    render_read_summary(&mut h, report);
    render_hashes(&mut h, report);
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

fn render_hero(h: &mut String, report: &HtmlReport) {
    h.push_str(
        "<header class=\"hero\">\n<div class=\"brand\">DiskHash · Physical Disk Hash</div>\n",
    );
    h.push_str("<h1>物理磁盘哈希报告</h1>\n");
    let _ = writeln!(
        h,
        "<p class=\"sub\">任务 <code>{}</code> · 生成于 {}</p>",
        escape_html(&report.task_id),
        escape_html(&format_utc(&report.report_created_at))
    );
    h.push_str("</header>\n");
}

fn render_status(h: &mut String, report: &HtmlReport) {
    let class = status_class(report.hash_status);
    let _ = writeln!(h, "<section class=\"status {}\">", class);
    let _ = writeln!(
        h,
        "<div class=\"status-line\"><span class=\"dot\"></span><strong>哈希状态：{}</strong></div>",
        escape_html(report.hash_status.label_zh())
    );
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
    let _ = writeln!(
        h,
        "<p class=\"status-note\">实际读取 {} / 目标 {}（{:.4}%）</p>",
        escape_html(&human_bytes(report.read.bytes_read)),
        escape_html(&human_bytes(report.read.target_bytes)),
        percent(report.read.bytes_read, report.read.target_bytes)
    );
    h.push_str("</section>\n");
}

fn render_task_summary(h: &mut String, report: &HtmlReport) {
    h.push_str("<h2>任务摘要</h2>\n<div class=\"table-wrap\"><table class=\"grid kv\">\n<tbody>\n");
    row(h, "任务 ID", &report.task_id);
    row(
        h,
        "哈希状态",
        &format!(
            "{}（{}）",
            report.hash_status.label_zh(),
            state_code(report.hash_status)
        ),
    );
    row(h, "报告导出状态", &report.report_status);
    row(h, "报告生成时间", &format_utc(&report.report_created_at));
    row(h, "任务开始时间", &format_utc(&report.started_at));
    let finished = report
        .finished_at
        .as_ref()
        .map(format_utc)
        .unwrap_or_else(|| "—".to_string());
    row(h, "任务结束时间", &finished);
    row(
        h,
        "任务耗时",
        &human_duration(Duration::from_millis(report.read.duration_ms)),
    );
    row(h, "程序版本", &report.app_version);
    row(h, "构建时间", &report.build_timestamp);
    row(h, "报告 schema 版本", &report.schema_version);
    row(h, "目标类型", &report.target_type);
    if let Some(identity) = &report.identity {
        row(h, "设备身份判定", identity.verdict.label_zh());
        row(
            h,
            "可靠身份字段",
            &if identity.reliable_fields.is_empty() {
                "无（弱字段不足以确认身份）".to_string()
            } else {
                identity.reliable_fields.join("、")
            },
        );
        row(h, "身份判定依据", &identity.reasons.join("；"));
    }
    match &report.partition {
        Some(partition) => {
            row(h, "分区表类型", partition.table_style());
            row(h, "分区编号", &partition.index.to_string());
            row(h, "分区类型", opt(&partition.partition_type));
            row(h, "分区类型标识", opt(&partition.partition_type_id));
            row(
                h,
                "分区起始偏移",
                &format!(
                    "{} 字节（{}）",
                    partition.offset_bytes,
                    human_bytes(partition.offset_bytes)
                ),
            );
            row(
                h,
                "分区长度",
                &format!(
                    "{} 字节（{}）",
                    partition.length_bytes,
                    human_bytes(partition.length_bytes)
                ),
            );
            row(h, "分区盘符", &opt_char(partition.drive_letter));
            row(h, "分区卷标", opt(&partition.label));
            row(h, "文件系统", opt(&partition.file_system));
            row(h, "加密标记", opt(&partition.encryption));
        }
        None => row(h, "目标范围", "整盘（偏移 0 至设备末尾）"),
    }
    h.push_str("</tbody>\n</table>\n</div>\n");
}

fn render_device(h: &mut String, report: &HtmlReport) {
    let d = &report.device;
    h.push_str("<h2>设备信息</h2>\n<div class=\"table-wrap\"><table class=\"grid kv\">\n<tbody>\n");
    row(h, "设备路径", &d.device_path);
    row(h, "设备编号", &format!("PhysicalDrive{}", d.device_number));
    row(h, "接口路径", opt(&d.interface_path));
    row(h, "型号", opt(&d.model));
    row(h, "厂商", opt(&d.vendor));
    row(h, "序列号", opt(&d.serial));
    row(
        h,
        "容量",
        &format!("{} 字节（{}）", d.size_bytes, human_bytes(d.size_bytes)),
    );
    row(h, "逻辑扇区大小", &opt_number(d.logical_sector_size));
    row(h, "物理扇区大小", &opt_number(d.physical_sector_size));
    row(h, "总线类型", opt(&d.bus_type));
    row(
        h,
        "设备类型",
        &d.device_type
            .map(|value| value.to_string())
            .unwrap_or_else(|| "未知/不可用".to_string()),
    );
    row(h, "可移动介质", yes_no(d.removable));
    row(h, "系统盘", yes_no(d.is_system_disk));
    row(
        h,
        "信息完整性",
        if d.is_complete_info() {
            "完整"
        } else {
            "部分（字段缺失时显示未知/不可用）"
        },
    );
    if let Some(note) = &d.info_note {
        row(h, "备注", note);
    }
    h.push_str("</tbody>\n</table>\n</div>\n");
}

fn render_read_summary(h: &mut String, report: &HtmlReport) {
    let r = &report.read;
    h.push_str("<h2>读取统计</h2>\n<div class=\"table-wrap\"><table class=\"grid kv\">\n<tbody>\n");
    row(
        h,
        "实际读取起始偏移",
        &format!("{} 字节（{}）", r.start_offset, human_bytes(r.start_offset)),
    );
    row(
        h,
        "目标范围长度",
        &format!("{} 字节（{}）", r.target_bytes, human_bytes(r.target_bytes)),
    );
    row(
        h,
        "实际读取字节数",
        &format!("{} 字节（{}）", r.bytes_read, human_bytes(r.bytes_read)),
    );
    row(
        h,
        "完成比例",
        &format!("{:.4}%", percent(r.bytes_read, r.target_bytes)),
    );
    row(
        h,
        "读取块大小",
        &format!("{} 字节（{}）", r.block_size, human_bytes(r.block_size)),
    );
    row(h, "读取调用次数", &r.read_calls.to_string());
    row(
        h,
        "读取耗时",
        &human_duration(Duration::from_millis(r.read_duration_ms)),
    );
    row(
        h,
        "平均吞吐",
        &format!(
            "{}/s",
            human_bytes(r.average_bytes_per_second.max(0.0) as u64)
        ),
    );
    row(h, "读取错误记录数", &report.read_errors.len().to_string());
    h.push_str("</tbody>\n</table>\n</div>\n");
}

fn render_hashes(h: &mut String, report: &HtmlReport) {
    h.push_str("<h2>哈希结果</h2>\n");
    if report.hashes.is_empty() {
        h.push_str(
            "<div class=\"notice\">该任务未完整成功，未生成完整摘要。已读取的部分字节不能作为目标范围哈希使用。</div>\n",
        );
        return;
    }

    h.push_str("<div class=\"table-wrap\"><table class=\"grid digest-table\">\n");
    h.push_str("<thead><tr><th>算法</th><th>摘要长度</th><th>标准</th><th>摘要值（十六进制）</th><th class=\"no-print\">操作</th></tr></thead>\n<tbody>\n");
    for (index, hash) in report.hashes.iter().enumerate() {
        let row_class = if hash.complete {
            ""
        } else {
            " class=\"incomplete\""
        };
        let _ = writeln!(
            h,
            "<tr{}><td><strong>{}</strong></td><td>{} bit（{} 字符）</td><td>{}</td><td><code class=\"digest\" id=\"hash-{}\">{}</code></td><td class=\"no-print\"><button type=\"button\" class=\"copy\" data-copy=\"hash-{}\">复制</button></td></tr>",
            row_class,
            escape_html(hash.algorithm.canonical_name()),
            hash.digest_bits,
            hash.digest_hex.len(),
            escape_html(hash.algorithm.standard_reference()),
            index,
            escape_html(&hash.digest_hex),
            index
        );
    }
    h.push_str("</tbody>\n</table>\n</div>\n");
    if report.hashes.iter().any(|hash| !hash.complete) {
        h.push_str("<div class=\"notice\">注意：存在未覆盖完整目标范围的摘要，不能作为目标范围哈希使用。</div>\n");
    }
}

fn render_read_errors(h: &mut String, report: &HtmlReport) {
    h.push_str("<h2>读取错误与重试</h2>\n");
    if report.read_errors.is_empty() {
        let _ = writeln!(
            h,
            "<p class=\"muted\">无读取错误记录。重试策略：每个范围最多重试 {} 次，并受拆分深度 {} 上限约束；任何重试、短读或拆分都会记录。</p>",
            crate::task::MAX_RETRIES_PER_READ,
            crate::task::MAX_SPLIT_DEPTH
        );
        return;
    }

    h.push_str("<div class=\"table-wrap\"><table class=\"grid\">\n");
    h.push_str("<thead><tr><th>偏移</th><th>请求字节</th><th>实际字节</th><th>Win32 错误码</th><th>分类</th><th>性质</th><th>重试</th><th>拆分</th><th>说明</th></tr></thead>\n<tbody>\n");
    for error in &report.read_errors {
        let severity = if error.fatal {
            "<span class=\"badge fatal\">致命（任务失败）</span>"
        } else {
            "<span class=\"badge\">短读（已继续）</span>"
        };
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
            severity,
            error.retries,
            escape_html(&split),
            escape_html(&error.message)
        );
    }
    h.push_str("</tbody>\n</table>\n</div>\n");
}

fn render_environment(h: &mut String, report: &HtmlReport) {
    let e = &report.environment;
    h.push_str("<h2>运行环境</h2>\n<div class=\"table-wrap\"><table class=\"grid kv\">\n<tbody>\n");
    row(h, "Windows 版本", &e.windows_version);
    row(h, "程序架构", &e.architecture);
    row(
        h,
        "权限级别",
        if e.elevated {
            "已提升（管理员）"
        } else {
            "未提升（可能无法打开物理磁盘）"
        },
    );
    row(h, "主机名", opt(&e.hostname));
    row(h, "程序版本", &e.app_version);
    row(h, "构建时间", &e.build_timestamp);
    row(h, "报告 schema 版本", &report.schema_version);
    h.push_str("</tbody>\n</table>\n</div>\n");
}

fn render_limitations(h: &mut String, report: &HtmlReport) {
    h.push_str("<h2>一致性与使用限制</h2>\n<ol class=\"limits\">\n");
    for item in &report.limitations {
        let _ = writeln!(h, "<li>{}</li>", escape_html(item));
    }
    h.push_str("</ol>\n");
}

fn row(h: &mut String, label: &str, value: &str) {
    let _ = writeln!(
        h,
        "<tr><th>{}</th><td>{}</td></tr>",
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
        (bytes_read as f64 / total as f64 * 10_000.0).round() / 100.0
    }
}

fn status_class(state: TaskState) -> &'static str {
    match state {
        TaskState::Completed => "ok",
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
  font-size: 15px;
  line-height: 1.55;
}
.page { max-width: 1040px; margin: 0 auto; padding: 32px 28px 48px; }
.hero { border-bottom: 2px solid var(--line); padding-bottom: 18px; margin-bottom: 22px; }
.brand { font-size: 13px; font-weight: 700; letter-spacing: 3px; text-transform: uppercase; color: var(--muted); }
h1 { font-size: 28px; margin: 6px 0 8px; }
.sub { color: var(--muted); margin: 0; }
.sub code { font-family: Consolas, "Cascadia Mono", monospace; }
h2 { font-size: 19px; margin: 30px 0 12px; padding-bottom: 6px; border-bottom: 1px solid var(--line); }
.status {
  border: 1px solid var(--line);
  border-left-width: 6px;
  border-radius: 8px;
  background: var(--panel);
  padding: 14px 18px;
  margin: 18px 0 8px;
}
.status.ok { border-left-color: var(--ok); background: var(--ok-bg); }
.status.bad { border-left-color: var(--bad); background: var(--bad-bg); }
.status.warn { border-left-color: var(--warn); background: var(--warn-bg); }
.status.pending { border-left-color: var(--muted); }
.status-line { font-size: 17px; }
.status-detail { margin: 8px 0 0; }
.status-note { margin: 6px 0 0; color: var(--muted); }
.notice {
  border: 1px solid #e3c26b;
  background: #fff8e1;
  border-radius: 8px;
  padding: 12px 16px;
  font-weight: 600;
  margin: 10px 0;
}
.muted { color: var(--muted); }
.table-wrap { overflow-x: auto; }
table.grid {
  width: 100%;
  border-collapse: collapse;
  background: var(--panel);
  border: 1px solid var(--line);
  border-radius: 8px;
}
table.grid th, table.grid td {
  text-align: left;
  vertical-align: top;
  padding: 9px 12px;
  border-bottom: 1px solid var(--line);
}
table.grid thead th { background: #eef2f6; font-size: 13px; letter-spacing: .4px; }
table.grid tbody tr:last-child th, table.grid tbody tr:last-child td { border-bottom: none; }
table.kv th { width: 210px; color: var(--muted); font-weight: 600; background: #fafbfc; }
.digest-table td { word-break: break-all; }
code.digest {
  font-family: Consolas, "Cascadia Mono", monospace;
  font-size: 13px;
  background: #f3f5f8;
  border: 1px solid var(--line);
  border-radius: 6px;
  padding: 6px 8px;
  display: inline-block;
}
button.copy {
  font: inherit;
  font-size: 13px;
  padding: 5px 12px;
  border-radius: 6px;
  border: 1px solid #8ea3b8;
  background: #fff;
  color: var(--ink);
  cursor: pointer;
}
button.copy:hover { background: #eef4fa; }
tr.incomplete td { background: #fff4d6; }
.badge {
  display: inline-block;
  font-size: 12px;
  padding: 1px 8px;
  border-radius: 999px;
  border: 1px solid var(--line);
  background: #eef2f6;
}
.badge.fatal { color: var(--bad); background: var(--bad-bg); border-color: #efb4ae; }
ol.limits { padding-left: 22px; }
ol.limits li { margin: 6px 0; }
footer {
  margin-top: 36px;
  padding-top: 14px;
  border-top: 1px solid var(--line);
  color: var(--muted);
  font-size: 12.5px;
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
