//! Self-contained HTML report generation.
//!
//! A report is produced for every finished task (completed, failed or
//! cancelled). It is a single HTML file with inline CSS/JS, no external
//! resources, and all device metadata HTML-escaped. Writes are atomic:
//! temp file -> flush -> fsync -> rename.

pub mod html;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::device::{DeviceSnapshot, IdentityCheckResult, PartitionInfo};
use crate::error::{FailureInfo, ReportError};
use crate::hashing::HashResult;
use crate::task::{ReadErrorPolicy, ReadErrorRecord, TaskResult, TaskState, UnreadableRange};
use crate::util::now_utc;

pub use html::render_html;

/// Version of the report data schema (stable, independent from the app version).
pub const REPORT_SCHEMA_VERSION: &str = "1.2";

/// Metadata supplied by the application layer.
#[derive(Debug, Clone)]
pub struct ReportOptions {
    pub app_version: String,
    pub build_timestamp: String,
}

impl Default for ReportOptions {
    fn default() -> Self {
        ReportOptions {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            build_timestamp: "未知".to_string(),
        }
    }
}

impl ReportOptions {
    pub fn new(app_version: impl Into<String>, build_timestamp: impl Into<String>) -> Self {
        ReportOptions {
            app_version: app_version.into(),
            build_timestamp: build_timestamp.into(),
        }
    }
}

/// Outcome of the report export, tracked separately from the hash task state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReportStatus {
    NotRequested,
    Written { path: PathBuf },
    Failed { path: PathBuf, error: String },
}

impl ReportStatus {
    pub fn label_zh(&self) -> String {
        match self {
            ReportStatus::NotRequested => "未生成报告".to_string(),
            ReportStatus::Written { path } => format!("报告已写入：{}", path.display()),
            ReportStatus::Failed { path, error } => {
                format!("报告写入失败（{}）：{error}", path.display())
            }
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            ReportStatus::NotRequested => None,
            ReportStatus::Written { path } | ReportStatus::Failed { path, .. } => {
                Some(path.as_path())
            }
        }
    }
}

/// Runtime environment captured for the report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentSnapshot {
    pub windows_version: String,
    pub architecture: String,
    pub elevated: bool,
    pub hostname: Option<String>,
    pub app_version: String,
    pub build_timestamp: String,
}

/// Machine-readable summary of the read pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadSummary {
    pub start_offset: u64,
    pub target_bytes: u64,
    /// Bytes actually returned by the device.
    pub bytes_read: u64,
    /// Bytes replaced by zero fill.
    #[serde(default)]
    pub bytes_zero_filled: u64,
    /// `bytes_read + bytes_zero_filled`: what was fed to the hashers.
    #[serde(default)]
    pub bytes_processed: u64,
    pub block_size: u64,
    pub read_calls: u64,
    pub duration_ms: u64,
    pub read_duration_ms: u64,
    pub average_bytes_per_second: f64,
}

/// Which byte stream the digests were computed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DigestStream {
    /// Every byte came from the device.
    #[default]
    DeviceBytes,
    /// Device bytes with the unreadable ranges replaced by `0x00`.
    DeviceBytesWithZeroFill,
}

impl DigestStream {
    pub fn label_zh(self) -> &'static str {
        match self {
            DigestStream::DeviceBytes => "设备原始字节流",
            DigestStream::DeviceBytesWithZeroFill => "设备原始字节流（不可读范围以 0x00 填充）",
        }
    }
}

/// The complete report document (rendered to HTML for delivery).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HtmlReport {
    pub schema_version: String,
    pub app_version: String,
    pub build_timestamp: String,
    pub task_id: String,
    pub hash_status: TaskState,
    /// Always `generated` for a written report; kept for schema stability.
    pub report_status: String,
    pub report_created_at: DateTime<Utc>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub device: DeviceSnapshot,
    #[serde(default)]
    pub identity: Option<IdentityCheckResult>,
    /// `整盘` or `分区`.
    pub target_type: String,
    pub partition: Option<PartitionInfo>,
    pub read: ReadSummary,
    /// Policy in force for this run.
    #[serde(default)]
    pub read_error_policy: ReadErrorPolicy,
    /// Effective smallest read granularity (already raised to the sector size).
    #[serde(default)]
    pub min_read_unit: u64,
    /// Which byte stream the digests cover.
    #[serde(default)]
    pub digest_stream: DigestStream,
    pub hashes: Vec<HashResult>,
    pub read_errors: Vec<ReadErrorRecord>,
    /// Detailed per-attempt records dropped by the bounded log.
    #[serde(default)]
    pub read_errors_omitted: u64,
    /// Final unreadable ranges; never truncated.
    #[serde(default)]
    pub unreadable_ranges: Vec<UnreadableRange>,
    pub failure: Option<FailureInfo>,
    pub environment: EnvironmentSnapshot,
    pub limitations: Vec<String>,
}

/// Build the report data model from a finished task result.
pub fn build_report(result: &TaskResult, options: &ReportOptions) -> HtmlReport {
    let duration = result.duration();
    let read_duration_ms = if result.read_duration_ms > 0 {
        result.read_duration_ms
    } else {
        duration.as_millis().min(u64::MAX as u128) as u64
    };
    let seconds = read_duration_ms as f64 / 1000.0;
    let average = if seconds > 0.0 {
        result.bytes_read as f64 / seconds
    } else {
        0.0
    };

    let windows = crate::device::windows_version();
    let environment = EnvironmentSnapshot {
        windows_version: windows.display(),
        architecture: std::env::consts::ARCH.to_string(),
        elevated: crate::device::is_elevated(),
        hostname: crate::util::hostname(),
        app_version: options.app_version.clone(),
        build_timestamp: options.build_timestamp.clone(),
    };
    let target_type = if result.partition.is_some() {
        "分区"
    } else {
        "整盘"
    };

    HtmlReport {
        schema_version: REPORT_SCHEMA_VERSION.to_string(),
        app_version: options.app_version.clone(),
        build_timestamp: options.build_timestamp.clone(),
        task_id: result.task_id.clone(),
        hash_status: result.state,
        report_status: "generated".to_string(),
        report_created_at: now_utc(),
        started_at: result.started_at,
        finished_at: result.finished_at,
        device: result.device.clone(),
        identity: result.identity.clone(),
        target_type: target_type.to_string(),
        partition: result.partition.clone(),
        read: ReadSummary {
            start_offset: result.target.start_offset,
            target_bytes: result.target.length.max(result.total_bytes),
            bytes_read: result.bytes_read,
            bytes_zero_filled: result.bytes_zero_filled,
            bytes_processed: result.bytes_processed(),
            block_size: result.block_size,
            read_calls: result.read_calls,
            duration_ms: duration.as_millis().min(u64::MAX as u128) as u64,
            read_duration_ms,
            average_bytes_per_second: average,
        },
        read_error_policy: result.read_error_policy,
        min_read_unit: result.min_read_unit,
        digest_stream: if result.has_zero_fill() {
            DigestStream::DeviceBytesWithZeroFill
        } else {
            DigestStream::DeviceBytes
        },
        // Never expose partial digests: a failed / cancelled task has no hashes.
        hashes: if result.has_complete_hashes() {
            result.hashes.clone()
        } else {
            Vec::new()
        },
        read_errors: result.read_errors.clone(),
        read_errors_omitted: result.read_errors_omitted,
        unreadable_ranges: result.unreadable_ranges.clone(),
        failure: result.failure.clone(),
        environment,
        limitations: limitation_texts(result),
    }
}

/// Build and atomically write the HTML report.
pub fn generate_and_write(
    result: &TaskResult,
    path: &Path,
    options: &ReportOptions,
) -> Result<HtmlReport, ReportError> {
    generate_and_write_with(result, path, options, Overwrite::Replace)
}

/// What to do when the report target already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overwrite {
    /// Refuse: an existing report is never replaced silently.
    Refuse,
    /// Replace the target; the caller has explicitly asked for it.
    Replace,
}

pub fn generate_and_write_with(
    result: &TaskResult,
    path: &Path,
    options: &ReportOptions,
    overwrite: Overwrite,
) -> Result<HtmlReport, ReportError> {
    let report = build_report(result, options);
    let html = render_html(&report);
    write_atomic_with(path, html.as_bytes(), overwrite)?;
    Ok(report)
}

/// Suggested report file name for a task.
pub fn default_file_name(task_id: &str) -> String {
    format!("DiskHash-{task_id}.html")
}

/// Write bytes to `path` atomically: write a hidden temp file in the same
/// directory, flush + fsync it, then rename over the target.
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<(), ReportError> {
    write_atomic_with(path, content, Overwrite::Replace)
}

pub fn write_atomic_with(
    path: &Path,
    content: &[u8],
    overwrite: Overwrite,
) -> Result<(), ReportError> {
    if overwrite == Overwrite::Refuse && path.exists() {
        return Err(ReportError::Exists(format!(
            "{}。请手动删除该文件，或显式允许覆盖。",
            path.display()
        )));
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| ReportError::Io(format!("报告路径缺少文件名：{}", path.display())))?;

    std::fs::create_dir_all(&parent)
        .map_err(|e| ReportError::Io(format!("无法创建报告目录 {}：{e}", parent.display())))?;

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = parent.join(format!(
        ".{}.{}.{}.tmp",
        file_name.to_string_lossy(),
        std::process::id(),
        unique
    ));

    // Exclusive create: this run never truncates or reuses a temp file it did
    // not create, so the cleanup below can never remove someone else's data.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|e| {
            ReportError::Io(format!("无法创建临时报告文件 {}：{e}", temp_path.display()))
        })?;

    let written = file
        .write_all(content)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all());
    drop(file);

    if let Err(error) = written.and_then(|()| std::fs::rename(&temp_path, path)) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(ReportError::Io(format!(
            "写入报告 {} 失败：{error}",
            path.display()
        )));
    }
    Ok(())
}

fn limitation_texts(result: &TaskResult) -> Vec<String> {
    let target = match &result.partition {
        Some(partition) => format!(
            "本报告针对 Windows 以只读方式打开的物理磁盘设备；目标为分区 {}（起始偏移 {} 字节，长度 {} 字节）。",
            partition.index, partition.offset_bytes, partition.length_bytes
        ),
        None => "本报告针对 Windows 以只读方式打开的物理磁盘设备；读取范围为设备报告的完整容量，从偏移 0 开始。"
            .to_string(),
    };
    let mut items = vec![
        target,
        "报告反映的是读取过程中设备接口实际返回的字节序列，并不保证是某一时刻的原子快照。只读句柄不会阻止其他程序或内核组件在计算期间修改设备内容。"
            .to_string(),
        "如果需要确保介质在计算期间不被修改，请使用硬件写保护器或在受控环境中执行计算。"
            .to_string(),
        "本程序只申请读取权限，不提供写入、擦除、格式化、分区修改、卷锁定或卷卸载功能。"
            .to_string(),
        "SHA-2 算法族（SHA-256/384/512）对应 NIST FIPS 180-4；SHA-3 算法族对应 NIST FIPS 202；SM3 为 GB/T 32905-2016 中国国密标准算法。"
            .to_string(),
    ];
    if result.has_zero_fill() && result.has_complete_hashes() {
        items.push(format!(
            "本任务在{}下完成：共 {} 个不可读范围、{} 字节无法从设备读取，这些范围按 0x00 填充后参与摘要计算。因此摘要覆盖的是「设备可读字节 + 不可读范围的零填充」；被替代范围的原始内容无法确认，摘要可能与该目标范围在完好介质上的哈希相同，也可能不同。",
            result.read_error_policy.label_zh(),
            result.unreadable_ranges.len(),
            result.bytes_zero_filled
        ));
        items.push(
            "零填充只针对已确认的介质读取错误（Win32 错误 23/27/30）；设备断开、句柄被拒绝、未知错误码与用户取消都不会被零填充，而是直接终止任务。"
                .to_string(),
        );
        items.push(
            "如需与完好介质的哈希比对，请先修复或更换介质后重新计算；本报告的摘要仅用于识别「同一份含坏块的读取结果」，不可用于证明介质内容未被替换。"
                .to_string(),
        );
    } else if result.has_zero_fill() {
        items.push(format!(
            "本任务未完成：已处理 {} / {} 字节，其中 {} 个不可读范围共 {} 字节以 0x00 替代。未生成完整摘要，已处理的部分不能作为目标范围哈希使用。",
            result.bytes_processed(),
            result.total_bytes,
            result.unreadable_ranges.len(),
            result.bytes_zero_filled
        ));
        items.push(
            "零填充只针对已确认的介质读取错误（Win32 错误 23/27/30）；设备断开、句柄被拒绝、未知错误码与用户取消都不会被零填充，而是直接终止任务。"
                .to_string(),
        );
    } else {
        items.push(
            "仅当设备实际读取字节数严格等于目标范围长度时，才会生成并展示完整目标摘要。失败或取消的任务不产生完整摘要，任何中间状态都不能作为目标范围哈希使用。"
                .to_string(),
        );
    }
    items.push(
        "本报告是当前读取结果的离线记录，不构成取证证据链、认证声明或法律结论；如需证据保全，请另行遵循组织的取证流程。"
            .to_string(),
    );
    items.push(
        "设备编号（\\\\.\\PhysicalDriveN）不是稳定身份，可能因重启、热插拔或枚举顺序变化而改变；请结合型号、序列号与容量核对设备。"
            .to_string(),
    );
    items.push(
        "不同工具、驱动或操作系统版本对同一设备的可读范围可能存在差异；如需交叉验证，请使用独立的只读工具对同一设备计算并比对摘要。"
            .to_string(),
    );
    items
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::device::mock::{pattern, MockBehavior, MockOpener};
    use crate::device::{DeviceId, PartitionInfo};
    use crate::hashing::Algorithm;
    use crate::task::{
        run_hash_task, run_hash_task_with_confirmation, HashTaskConfig, ReadErrorPolicy,
    };

    fn run(opener: &MockOpener, algorithms: Vec<Algorithm>, block_size: u64) -> TaskResult {
        let mut config = HashTaskConfig::new(DeviceId::new(9), algorithms, block_size);
        config.expected_snapshot = Some(opener.snapshot());
        let cancel = AtomicBool::new(false);
        run_hash_task(&config, opener, &cancel, &mut |_| {})
    }

    fn completed_result() -> TaskResult {
        let opener = MockOpener::new(pattern(200_000, 21), 512);
        let result = run(&opener, vec![Algorithm::Sha256, Algorithm::Sm3], 8192);
        assert!(result.has_complete_hashes());
        result
    }

    fn failed_result() -> TaskResult {
        let opener = MockOpener::new(pattern(1000, 1), 512).with_length_override(5000);
        let result = run(&opener, vec![Algorithm::Sha256], 4096);
        assert_eq!(result.state, TaskState::Failed);
        result
    }

    fn options() -> ReportOptions {
        ReportOptions::new("1.1.0-test", "2026-12-03T00:00:00Z")
    }

    fn zero_filled_result() -> TaskResult {
        let data = pattern(4 * 1024 * 1024, 1234);
        let opener = MockOpener::new(data, 512).with_behavior(MockBehavior {
            bad_ranges: vec![(2 * 1024 * 1024, 32 * 1024, 23)],
            ..Default::default()
        });
        let mut config = HashTaskConfig::new(
            DeviceId::new(9),
            vec![Algorithm::Sha256, Algorithm::Sm3],
            1024 * 1024,
        )
        .with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        config.expected_snapshot = Some(opener.snapshot());
        let cancel = AtomicBool::new(false);
        let result = run_hash_task(&config, &opener, &cancel, &mut |_| {});
        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        result
    }

    #[test]
    fn completed_report_is_self_contained_and_contains_digests() {
        let result = completed_result();
        let report = build_report(&result, &options());
        let html = render_html(&report);

        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains(&result.task_id));
        assert!(html.contains("SHA-256"));
        assert!(html.contains("SM3"));
        assert!(html.contains("GB/T 32905-2016"));
        assert!(html.contains("NIST FIPS 180-4"));
        assert!(html.contains("报告导出状态"));
        for hash in &result.hashes {
            assert!(
                html.contains(&hash.digest_hex),
                "digest {} missing",
                hash.algorithm
            );
        }
        assert!(html.contains("data-copy"));
        assert!(html.contains("navigator.clipboard"));
        // Fully offline: no external resources of any kind.
        let lower = html.to_ascii_lowercase();
        assert!(!lower.contains("http://"));
        assert!(!lower.contains("https://"));
        assert!(!lower.contains("<script src"));
        assert!(!lower.contains("<link "));
        assert!(!lower.contains("<img "));
        // No partial-report notice on success.
        assert!(!html.contains("未生成完整摘要"));
        assert_eq!(report.hashes.len(), 2);
        assert_eq!(report.read.target_bytes, 200_000);
    }

    #[test]
    fn failed_report_never_shows_a_complete_digest() {
        let result = failed_result();
        let report = build_report(&result, &options());
        let html = render_html(&report);

        assert!(report.hashes.is_empty());
        assert!(html.contains("未生成完整摘要"));
        assert!(html.contains("失败"));
        assert!(html.contains("提前结束"));
        assert!(html.contains("失败原因"));
        // No digest table (and therefore no copy buttons / anchors).
        assert!(!html.contains("id=\"hash-"));
        assert!(!html.contains("class=\"copy\""));
    }

    #[test]
    fn device_metadata_is_html_escaped() {
        let mut result = completed_result();
        result.device.model = Some("<script>alert('model')</script>".to_string());
        result.device.serial = Some("\"&<>".to_string());
        result.device.vendor = Some("<img src=x onerror=alert(1)>".to_string());
        let html = render_html(&build_report(&result, &options()));

        assert!(!html.contains("<script>alert"));
        assert!(!html.contains("<img src=x"));
        assert!(html.contains("&lt;script&gt;alert"));
        assert!(html.contains("&#x27;model&#x27;"));
        assert!(html.contains("&quot;&amp;&lt;&gt;"));
    }

    #[test]
    fn write_report_atomically_and_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.html");

        let first_result = completed_result();
        generate_and_write(&first_result, &path, &options()).unwrap();
        assert!(path.is_file());
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.contains(&first_result.task_id));
        assert!(first.contains(&first_result.hashes[0].digest_hex));

        // Overwrite with a failed report; the previous content must be replaced.
        let failed = failed_result();
        generate_and_write(&failed, &path, &options()).unwrap();
        let second = std::fs::read_to_string(&path).unwrap();
        assert!(second.contains("未生成完整摘要"));
        assert!(second.contains(&failed.task_id));
        assert_ne!(first, second);

        // No temporary files left behind.
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn write_failure_is_reported_not_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not_a_dir");
        std::fs::write(&blocker, b"x").unwrap();
        let path = blocker.join("report.html");

        let error = generate_and_write(&completed_result(), &path, &options()).unwrap_err();
        assert!(matches!(error, ReportError::Io(_)));
    }

    #[test]
    fn report_status_serializes_with_tagged_shape() {
        let written = ReportStatus::Written {
            path: PathBuf::from("D:/Reports/r.html"),
        };
        let json = serde_json::to_string(&written).unwrap();
        assert!(json.contains("\"status\":\"written\""));

        let failed = ReportStatus::Failed {
            path: PathBuf::from("D:/Reports/r.html"),
            error: "denied".into(),
        };
        let json = serde_json::to_string(&failed).unwrap();
        assert!(json.contains("\"status\":\"failed\""));

        assert!(serde_json::to_string(&ReportStatus::NotRequested)
            .unwrap()
            .contains("not_requested"));
    }

    #[test]
    fn partition_report_contains_target_metadata_and_read_offset() {
        let data = pattern(200_000, 91);
        let opener = MockOpener::new(data, 512);
        let mut config = HashTaskConfig::new(DeviceId::new(9), vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(opener.snapshot());
        config.partition = Some(PartitionInfo {
            index: 3,
            offset_bytes: 20_000,
            length_bytes: 100_000,
            drive_letter: Some('D'),
            label: Some("Data".to_string()),
            file_system: Some("NTFS".to_string()),
            partition_type: Some("GPT 基本数据分区".to_string()),
            partition_table_style: Some("GPT".to_string()),
            partition_type_id: Some("{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}".to_string()),
            encryption: Some("BitLocker".to_string()),
            is_system: false,
            is_boot: false,
        });
        let cancel = AtomicBool::new(false);
        let expected_partition = config.partition.clone().unwrap();
        let result = run_hash_task_with_confirmation(
            &config,
            &opener,
            &cancel,
            &mut |_| {},
            &mut |_| false,
            &mut |_| Ok(vec![expected_partition.clone()]),
        );
        assert!(result.has_complete_hashes());

        let report = build_report(&result, &options());
        assert_eq!(report.target_type, "分区");
        assert_eq!(report.read.start_offset, 20_000);
        assert_eq!(report.read.target_bytes, 100_000);
        assert_eq!(report.schema_version, "1.2");
        let html = render_html(&report);
        assert!(html.contains("分区表类型"));
        assert!(html.contains("GPT"));
        assert!(html.contains("20000"));
        assert!(html.contains("100000"));
        assert!(html.contains("BitLocker"));
    }

    #[test]
    fn zero_fill_report_states_the_digest_semantics() {
        let result = zero_filled_result();
        let report = build_report(&result, &options());
        let html = render_html(&report);

        assert_eq!(report.schema_version, "1.2");
        assert_eq!(report.digest_stream, DigestStream::DeviceBytesWithZeroFill);
        assert_eq!(
            report.read_error_policy,
            ReadErrorPolicy::ZeroFillAndContinue
        );
        assert_eq!(report.read.bytes_zero_filled, 32 * 1024);
        assert_eq!(report.read.bytes_processed, report.read.target_bytes);
        assert_eq!(report.unreadable_ranges.len(), 1);
        assert_eq!(report.unreadable_ranges[0].offset, 2 * 1024 * 1024);
        assert_eq!(report.unreadable_ranges[0].length, 32 * 1024);

        // The semantics must be visible in the digest area, not only in the
        // closing limitations.
        assert!(html.contains("完成（含零填充）"));
        assert!(html.contains("不可读范围（零填充）"));
        assert!(html.contains("零填充容错模式"));
        assert!(html.contains("设备实际返回的字节 + 不可读范围以 0x00 填充"));
        for hash in &result.hashes {
            assert!(html.contains(&hash.digest_hex));
        }
        assert!(html.contains("id=\"hash-0\""));

        let lower = html.to_ascii_lowercase();
        assert!(!lower.contains("http://"));
        assert!(!lower.contains("https://"));
        assert!(!lower.contains("<script src"));
        assert!(!lower.contains("<link "));
        assert!(!lower.contains("<img "));
    }

    #[test]
    fn strict_report_never_mentions_zero_fill_semantics() {
        let report = build_report(&completed_result(), &options());
        let html = render_html(&report);

        assert_eq!(report.digest_stream, DigestStream::DeviceBytes);
        assert!(report.unreadable_ranges.is_empty());
        assert!(html.contains("设备实际返回的全部字节，未做任何填充或替换"));
        assert!(!html.contains("不可读范围（零填充）"));
        assert!(!html.contains("0x00 填充"));
    }

    #[test]
    fn v1_1_report_json_still_deserializes() {
        let report = build_report(&completed_result(), &options());
        let mut value = serde_json::to_value(&report).unwrap();
        let object = value.as_object_mut().unwrap();
        for key in [
            "read_error_policy",
            "min_read_unit",
            "digest_stream",
            "read_errors_omitted",
            "unreadable_ranges",
        ] {
            object.remove(key);
        }
        object["read"]
            .as_object_mut()
            .unwrap()
            .remove("bytes_zero_filled")
            .unwrap();
        object["read"]
            .as_object_mut()
            .unwrap()
            .remove("bytes_processed")
            .unwrap();

        let parsed: HtmlReport = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.schema_version, "1.2");
        assert_eq!(parsed.digest_stream, DigestStream::DeviceBytes);
        assert_eq!(parsed.read_error_policy, ReadErrorPolicy::Strict);
        assert_eq!(parsed.min_read_unit, 0);
        assert_eq!(parsed.read.bytes_zero_filled, 0);
        assert_eq!(parsed.read.bytes_processed, 0);
        assert!(parsed.unreadable_ranges.is_empty());
        assert_eq!(parsed.hashes.len(), 2);
    }
}
