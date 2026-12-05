//! Command line interface: `list` and `hash`, sharing the same core as the GUI.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use diskhash_core::device::{
    enumerate_devices, enumerate_partitions, DeviceId, DeviceSnapshot, IdentityCheckResult,
    WindowsDeviceOpener,
};
use diskhash_core::error::FailureKind;
use diskhash_core::hashing::Algorithm;
use diskhash_core::report::{default_file_name, generate_and_write, ReportStatus};
use diskhash_core::task::{
    run_hash_task_with_confirmation, HashProgress, HashTaskConfig, TaskEvent, TaskResult, TaskState,
};
use diskhash_core::util::{human_bytes, human_duration};
use serde::Serialize;

use crate::support;

macro_rules! out {
    ($($arg:tt)*) => {
        {
            crate::support::write_stdout(format_args!($($arg)*));
        }
    };
}

macro_rules! outln {
    () => {
        {
            crate::support::write_stdout(format_args!(""));
            crate::support::write_stdout(format_args!("\n"));
        }
    };
    ($($arg:tt)*) => {
        {
            crate::support::write_stdout(format_args!($($arg)*));
            crate::support::write_stdout(format_args!("\n"));
        }
    };
}

macro_rules! err {
    ($($arg:tt)*) => {
        {
            crate::support::write_stderr(format_args!($($arg)*));
        }
    };
}

macro_rules! errln {
    () => {
        {
            crate::support::write_stderr(format_args!(""));
            crate::support::write_stderr(format_args!("\n"));
        }
    };
    ($($arg:tt)*) => {
        {
            crate::support::write_stderr(format_args!($($arg)*));
            crate::support::write_stderr(format_args!("\n"));
        }
    };
}

const EXIT_OK: i32 = 0;
const EXIT_GENERAL: i32 = 1;
const EXIT_ARGUMENT: i32 = 2;
const EXIT_DEVICE: i32 = 3;
const EXIT_READ: i32 = 4;
const EXIT_CANCELLED: i32 = 5;
const EXIT_REPORT: i32 = 6;

/// Ctrl+C turns into a task cancellation (exit code 5) instead of killing the
/// process mid-read; the core still releases the device handle on the way out.
mod interrupt {
    use std::sync::atomic::AtomicBool;

    pub static CANCEL: AtomicBool = AtomicBool::new(false);

    #[cfg(windows)]
    pub fn install() {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_C_EVENT};

        unsafe extern "system" fn handler(ctrl_type: u32) -> i32 {
            if ctrl_type == CTRL_C_EVENT {
                CANCEL.store(true, Ordering::SeqCst);
                1
            } else {
                0
            }
        }

        unsafe {
            SetConsoleCtrlHandler(Some(handler), 1);
        }
    }

    #[cfg(not(windows))]
    pub fn install() {}
}

#[derive(Parser)]
#[command(
    name = "diskhash",
    version,
    about = "DiskHash — Windows 物理磁盘只读哈希计算工具",
    long_about = "对物理磁盘（\\\\.\\PhysicalDriveN）的完整容量执行只读哈希计算，并生成自包含 HTML 报告。\n\n不带任何参数启动 GUI；使用 list / hash 子命令进入 CLI 模式。",
    propagate_version = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 列出 Windows 可识别的物理磁盘
    List(ListArgs),
    /// 计算指定物理磁盘的哈希
    Hash(HashArgs),
}

#[derive(Args)]
struct ListArgs {
    /// 以 JSON 输出（稳定 schema，便于脚本处理）
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct HashArgs {
    /// 磁盘编号或设备路径，例如 2 或 \\.\PhysicalDrive2
    #[arg(long, value_name = "DISK")]
    disk: String,

    /// 哈希算法，逗号分隔：sha256,sha384,sha512,sha3-256,sha3-384,sha3-512,sm3
    #[arg(long, value_name = "LIST", value_delimiter = ',', required = true)]
    algorithms: Vec<String>,

    /// 读取块大小（MiB，范围 1–64）
    #[arg(long, value_name = "MIB", default_value_t = 8)]
    block_size_mib: u64,

    /// HTML 报告输出路径
    #[arg(long, value_name = "PATH", conflicts_with = "no_report")]
    report: Option<PathBuf>,

    /// 明确不生成 HTML 报告
    #[arg(long, conflicts_with = "report")]
    no_report: bool,

    /// 将机器可读的任务摘要输出到 stdout（不替代 HTML 报告）
    #[arg(long)]
    json: bool,

    /// 跳过交互确认（仅用于自动化，不绕过设备打开或完整性校验）
    #[arg(long)]
    yes: bool,

    /// 非交互模式下，当无法可靠验证设备身份时仍允许继续（仍需配合 --yes）
    #[arg(long)]
    allow_indeterminate: bool,

    /// 减少进度输出，保留错误与最终状态
    #[arg(long)]
    quiet: bool,
}

pub fn run(args: &[OsString]) -> i32 {
    match Cli::try_parse_from(args) {
        Ok(cli) => match cli.command {
            Some(Command::List(args)) => run_list(args),
            Some(Command::Hash(args)) => run_hash(args),
            None => {
                use clap::CommandFactory;
                let help = Cli::command().render_help().to_string();
                out!("{help}");
                outln!();
                EXIT_OK
            }
        },
        Err(error) => {
            let rendered = error.render().to_string();
            if error.use_stderr() {
                err!("{rendered}");
                EXIT_ARGUMENT
            } else {
                out!("{rendered}");
                EXIT_OK
            }
        }
    }
}

// ---------------------------------------------------------------------------
// list
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct DiskListJson<'a> {
    schema_version: &'static str,
    disks: &'a [DeviceSnapshot],
}

fn run_list(args: ListArgs) -> i32 {
    let disks = match enumerate_devices() {
        Ok(disks) => disks,
        Err(error) => {
            errln!("磁盘枚举失败：{error}");
            return EXIT_DEVICE;
        }
    };

    if args.json {
        let payload = DiskListJson {
            schema_version: "1.1",
            disks: &disks,
        };
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => outln!("{text}"),
            Err(error) => {
                errln!("JSON 序列化失败：{error}");
                return EXIT_GENERAL;
            }
        }
    } else {
        if disks.is_empty() {
            outln!("未发现物理磁盘。");
        }
        for (index, disk) in disks.iter().enumerate() {
            if index > 0 {
                outln!();
            }
            outln!("{}  {}", disk.device_path, disk.display_model());
            outln!(
                "  容量: {} 字节（{}）",
                disk.size_bytes,
                human_bytes(disk.size_bytes)
            );
            outln!("  型号: {}", opt_text(&disk.model));
            outln!("  厂商: {}", opt_text(&disk.vendor));
            outln!("  序列号: {}", opt_text(&disk.serial));
            outln!("  逻辑扇区: {}", opt_sector(disk.logical_sector_size));
            outln!("  物理扇区: {}", opt_sector(disk.physical_sector_size));
            outln!("  总线: {}", opt_text(&disk.bus_type));
            outln!("  可移动: {}", opt_bool(disk.removable));
            outln!("  系统盘: {}", opt_bool(disk.is_system_disk));
            if disk.info_status != "complete" {
                outln!(
                    "  信息: {}",
                    disk.info_note.as_deref().unwrap_or("部分字段不可用")
                );
            }
        }
        if !diskhash_core::device::is_elevated() {
            errln!("提示：当前进程未以管理员身份运行，部分设备信息可能不可用。");
        }
    }
    EXIT_OK
}

// ---------------------------------------------------------------------------
// hash
// ---------------------------------------------------------------------------

enum ReportTarget {
    None,
    Explicit(PathBuf),
    /// Default name derived from the task id, placed in this directory.
    DefaultDirectory(PathBuf),
}

impl ReportTarget {
    fn describe(&self) -> String {
        match self {
            ReportTarget::None => "不生成（--no-report）".to_string(),
            ReportTarget::Explicit(path) => path.display().to_string(),
            ReportTarget::DefaultDirectory(dir) => {
                format!(
                    "{}（默认文件名：{}）",
                    dir.display(),
                    "DiskHash-<任务ID>.html"
                )
            }
        }
    }

    fn explicit_path(&self) -> Option<&PathBuf> {
        match self {
            ReportTarget::Explicit(path) => Some(path),
            _ => None,
        }
    }

    fn resolve(&self, task_id: &str) -> Option<PathBuf> {
        match self {
            ReportTarget::None => None,
            ReportTarget::Explicit(path) => Some(path.clone()),
            ReportTarget::DefaultDirectory(dir) => Some(dir.join(default_file_name(task_id))),
        }
    }
}

#[derive(Serialize)]
struct HashSummaryJson<'a> {
    schema_version: &'static str,
    exit_code: i32,
    #[serde(flatten)]
    result: &'a TaskResult,
    report: &'a ReportStatus,
}

fn run_hash(args: HashArgs) -> i32 {
    let interactive = crate::support::stdin_is_terminal();
    if !args.yes && !interactive {
        errln!("参数错误：非交互环境需要显式使用 --yes 才能开始任务。");
        return EXIT_ARGUMENT;
    }

    let algorithms = match parse_algorithms(&args.algorithms) {
        Ok(algorithms) => algorithms,
        Err(message) => {
            errln!("参数错误：{message}");
            return EXIT_ARGUMENT;
        }
    };
    let device = match DeviceId::parse(&args.disk) {
        Ok(device) => device,
        Err(error) => {
            errln!("参数错误：{error}");
            return EXIT_ARGUMENT;
        }
    };
    if args.block_size_mib == 0 || args.block_size_mib > 64 {
        errln!("参数错误：--block-size-mib 必须在 1–64 之间。");
        return EXIT_ARGUMENT;
    }
    let block_size = args.block_size_mib * 1024 * 1024;

    let report_target = if args.no_report {
        ReportTarget::None
    } else if let Some(path) = args.report.clone() {
        ReportTarget::Explicit(path)
    } else {
        ReportTarget::DefaultDirectory(support::current_dir())
    };

    let snapshot = match resolve_snapshot(&device) {
        Ok(snapshot) => snapshot,
        Err(code) => return code,
    };

    errln!("DiskHash {} — 物理磁盘只读哈希计算", support::app_version());
    print_device_banner(&snapshot);
    errln!(
        "算法：{}",
        algorithms
            .iter()
            .map(|a| a.canonical_name())
            .collect::<Vec<_>>()
            .join(", ")
    );
    errln!("读取块大小：{} MiB", args.block_size_mib);
    errln!("报告：{}", report_target.describe());
    if let Some(path) = report_target.explicit_path() {
        if path.exists() {
            errln!("注意：报告文件已存在，将被原子替换。");
        }
    }
    if snapshot.size_bytes == 0 {
        errln!("提示：枚举阶段未获取到容量，实际容量将在打开设备后重新查询。");
    }
    if !diskhash_core::device::is_elevated() {
        errln!("警告：当前进程未以管理员身份运行，打开物理磁盘可能失败。");
    }
    if snapshot.is_system_disk == Some(true) {
        errln!("警告：该磁盘是当前系统盘（包含正在运行的 Windows）。程序只读访问，不会修改磁盘，但请确认设备选择正确。");
    }

    if !args.yes {
        err!("继续？[y/N]：");
        crate::support::flush_stderr();
        let confirmed = crate::support::read_stdin_line()
            .map(|line| {
                matches!(
                    line.trim().to_lowercase().as_str(),
                    "y" | "yes" | "是" | "继续"
                )
            })
            .unwrap_or(false);
        if !confirmed {
            errln!("已取消。");
            return EXIT_CANCELLED;
        }
    }

    interrupt::CANCEL.store(false, std::sync::atomic::Ordering::SeqCst);
    interrupt::install();

    let config = task_config(device, &snapshot, algorithms.clone(), block_size);
    let opener = WindowsDeviceOpener;
    let show_progress = !args.quiet && crate::support::stderr_is_terminal();
    let mut last_print = Instant::now();
    let mut last_line_len = 0usize;
    let mut short_reads = 0u64;

    let allow_indeterminate = args.allow_indeterminate;
    let mut confirm_indeterminate = |check: &IdentityCheckResult| {
        errln!("{INDETERMINATE_PROMPT}");
        for reason in &check.reasons {
            errln!("  依据：{reason}");
        }
        match indeterminate_action(interactive, allow_indeterminate) {
            IndeterminateAction::Continue => {
                errln!(
                    "非交互模式：已显式使用 --allow-indeterminate，继续执行（身份判定会写入结果）。"
                );
                true
            }
            IndeterminateAction::Reject => {
                errln!(
                    "非交互模式默认拒绝执行：无法可靠验证设备身份；如确需继续，请同时传入 --allow-indeterminate。"
                );
                false
            }
            IndeterminateAction::Prompt => {
                err!("继续？[y/N]：");
                crate::support::flush_stderr();
                crate::support::read_stdin_line()
                    .map(|line| {
                        matches!(
                            line.trim().to_lowercase().as_str(),
                            "y" | "yes" | "是" | "继续"
                        )
                    })
                    .unwrap_or(false)
            }
        }
    };

    let result = run_hash_task_with_confirmation(
        &config,
        &opener,
        &interrupt::CANCEL,
        &mut |event| match event {
            TaskEvent::Progress(progress) => {
                if !show_progress {
                    return;
                }
                let now = Instant::now();
                if now.duration_since(last_print) >= Duration::from_millis(200)
                    || progress.bytes_read >= progress.total_bytes
                {
                    let line = progress_line(&progress);
                    let width = line.chars().count();
                    let padding = last_line_len.saturating_sub(width);
                    err!("\r{line}{}", " ".repeat(padding));
                    crate::support::flush_stderr();
                    last_line_len = width;
                    last_print = now;
                }
            }
            TaskEvent::ReadError(error) => {
                if error.fatal {
                    if show_progress && last_line_len > 0 {
                        errln!();
                        last_line_len = 0;
                    }
                    errln!("读取错误：偏移 {} 字节：{}", error.offset, error.message);
                } else {
                    short_reads += 1;
                }
            }
            TaskEvent::State(_) | TaskEvent::DeviceOpened(_) => {}
        },
        &mut confirm_indeterminate,
        &mut |number| enumerate_partitions(number),
    );

    if show_progress && last_line_len > 0 {
        errln!();
    }

    let report_path = report_target.resolve(&result.task_id);
    let report_status = match &report_path {
        Some(path) => match generate_and_write(&result, path, &support::report_options()) {
            Ok(_) => {
                errln!("报告已写入：{}", path.display());
                ReportStatus::Written { path: path.clone() }
            }
            Err(error) => {
                errln!("报告写入失败：{error}");
                errln!("提示：哈希结果仍保留在本次输出中，可稍后重新导出报告。");
                ReportStatus::Failed {
                    path: path.clone(),
                    error: error.to_string(),
                }
            }
        },
        None => ReportStatus::NotRequested,
    };

    if short_reads > 0 {
        errln!("发生 {short_reads} 次短读，已按实际读取字节继续；详细记录见结果与报告。");
    }

    let code = compute_exit_code(&result, &report_status);
    if args.json {
        let summary = HashSummaryJson {
            schema_version: "1.1",
            exit_code: code,
            result: &result,
            report: &report_status,
        };
        match serde_json::to_string_pretty(&summary) {
            Ok(text) => outln!("{text}"),
            Err(error) => {
                errln!("JSON 序列化失败：{error}");
                return EXIT_GENERAL;
            }
        }
    } else {
        print_human_result(&result, &report_status);
    }
    code
}

fn resolve_snapshot(device: &DeviceId) -> Result<DeviceSnapshot, i32> {
    match enumerate_devices() {
        Ok(disks) => match disks
            .into_iter()
            .find(|disk| disk.device_number == device.number)
        {
            Some(snapshot) => Ok(snapshot),
            None => {
                errln!(
                    "未找到物理磁盘 {}；可运行 `diskhash list` 查看当前可识别的设备。",
                    device.number
                );
                Err(EXIT_DEVICE)
            }
        },
        Err(error) => {
            errln!(
                "警告：磁盘枚举失败（{error}）。将只读打开设备后复核身份；若无法可靠确认，必须交互确认或显式使用 --allow-indeterminate。"
            );
            Ok(DeviceSnapshot::unknown(device))
        }
    }
}

const INDETERMINATE_PROMPT: &str = "无法可靠验证当前磁盘与任务创建时的设备身份，是否仍要继续？";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndeterminateAction {
    Prompt,
    Continue,
    Reject,
}

fn indeterminate_action(interactive: bool, allow_indeterminate: bool) -> IndeterminateAction {
    if interactive {
        IndeterminateAction::Prompt
    } else if allow_indeterminate {
        IndeterminateAction::Continue
    } else {
        IndeterminateAction::Reject
    }
}

fn task_config(
    device: DeviceId,
    snapshot: &DeviceSnapshot,
    algorithms: Vec<Algorithm>,
    block_size: u64,
) -> HashTaskConfig {
    // An enumeration failure still yields a snapshot with the requested
    // device number/path, but no reliable identifier. Core therefore
    // classifies it as Indeterminate instead of silently skipping the
    // identity gate.
    HashTaskConfig {
        device,
        algorithms,
        block_size,
        expected_snapshot: Some(snapshot.clone()),
        partition: None,
    }
}

fn parse_algorithms(values: &[String]) -> Result<Vec<Algorithm>, String> {
    let mut selected = [false; Algorithm::ALL.len()];
    let mut unknown = Vec::new();
    for value in values {
        for token in value.split(',') {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            match Algorithm::parse(token) {
                Some(algorithm) => {
                    if let Some(index) = Algorithm::ALL
                        .iter()
                        .position(|candidate| *candidate == algorithm)
                    {
                        selected[index] = true;
                    }
                }
                None => unknown.push(token.to_string()),
            }
        }
    }
    if !unknown.is_empty() {
        let supported = Algorithm::ALL
            .iter()
            .map(|algorithm| algorithm.canonical_name())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "未知算法：{}（支持：{supported}）",
            unknown.join("、")
        ));
    }
    let algorithms: Vec<Algorithm> = Algorithm::ALL
        .iter()
        .enumerate()
        .filter(|(index, _)| selected[*index])
        .map(|(_, algorithm)| *algorithm)
        .collect();
    if algorithms.is_empty() {
        return Err("至少需要选择一种哈希算法。".to_string());
    }
    Ok(algorithms)
}

fn compute_exit_code(result: &TaskResult, report: &ReportStatus) -> i32 {
    let base = match result.state {
        TaskState::Completed => EXIT_OK,
        TaskState::Cancelled => EXIT_CANCELLED,
        TaskState::Failed => match result.failure.as_ref().map(|failure| failure.kind) {
            Some(
                FailureKind::PermissionDenied
                | FailureKind::DeviceNotFound
                | FailureKind::DeviceOpen
                | FailureKind::CapacityQuery
                | FailureKind::ZeroLength
                | FailureKind::DeviceIdentityMismatch
                | FailureKind::DeviceIdentityIndeterminate
                | FailureKind::PartitionLayoutChanged
                | FailureKind::PartitionLayoutUnverified,
            ) => EXIT_DEVICE,
            Some(
                FailureKind::ReadFailed
                | FailureKind::PrematureEof
                | FailureKind::DeviceDisconnected,
            ) => EXIT_READ,
            Some(FailureKind::InvalidArgument) => EXIT_ARGUMENT,
            Some(FailureKind::Cancelled) => EXIT_CANCELLED,
            Some(FailureKind::ReportFailed) => EXIT_REPORT,
            _ => EXIT_GENERAL,
        },
        _ => EXIT_GENERAL,
    };
    if base == EXIT_OK && matches!(report, ReportStatus::Failed { .. }) {
        EXIT_REPORT
    } else {
        base
    }
}

fn progress_line(progress: &HashProgress) -> String {
    let instant = human_bytes(progress.instant_bytes_per_second.max(0.0) as u64);
    let average = human_bytes(progress.average_bytes_per_second.max(0.0) as u64);
    let eta = match progress.eta_seconds {
        Some(seconds) if seconds.is_finite() => human_duration(Duration::from_secs_f64(
            seconds.clamp(0.0, 86400.0 * 365.0 * 10.0),
        )),
        _ => "计算中".to_string(),
    };
    format!(
        "{}  {:.2}%  {} / {}  速度 {}/s  平均 {}/s  ETA {}  已运行 {}",
        progress.state.label_zh(),
        progress.percent * 100.0,
        human_bytes(progress.bytes_read),
        human_bytes(progress.total_bytes),
        instant,
        average,
        eta,
        human_duration(Duration::from_secs_f64(progress.elapsed_seconds.max(0.0)))
    )
}

fn print_human_result(result: &TaskResult, report: &ReportStatus) {
    outln!("任务 ID：{}", result.task_id);
    outln!("状态：{}", result.state.label_zh());
    if let Some(failure) = &result.failure {
        let code = failure
            .win32_code
            .map(|code| format!("（Win32 错误 {code}）"))
            .unwrap_or_default();
        outln!(
            "原因：{} — {}{}",
            failure.kind.label_zh(),
            failure.message,
            code
        );
    }
    outln!(
        "设备：{}  {}",
        result.device.device_path,
        result.device.display_model()
    );
    if let Some(identity) = &result.identity {
        outln!("身份判定：{}", identity.verdict.label_zh());
        if !identity.reliable_fields.is_empty() {
            outln!("可靠标识：{}", identity.reliable_fields.join("、"));
        }
        for reason in &identity.reasons {
            outln!("身份依据：{reason}");
        }
    }
    outln!(
        "容量：{} 字节（{}）",
        result.total_bytes,
        human_bytes(result.total_bytes)
    );
    match &result.partition {
        Some(partition) => outln!(
            "目标：分区 {}，类型 {}，偏移 {} 字节，长度 {} 字节",
            partition.index,
            partition.table_style(),
            result.target.start_offset,
            result.target.length
        ),
        None => outln!(
            "目标：整盘，偏移 {} 字节，长度 {} 字节",
            result.target.start_offset,
            result.target.length
        ),
    }
    outln!(
        "实际读取：{} 字节（{:.4}%）",
        result.bytes_read,
        result.percent() * 100.0
    );
    outln!("读取块大小：{} 字节", result.block_size);
    outln!("读取调用：{} 次", result.read_calls);
    outln!("读取错误：{} 条", result.read_errors.len());
    outln!("任务耗时：{}", human_duration(result.duration()));

    if result.has_complete_hashes() {
        for hash in &result.hashes {
            outln!("{}：{}", hash.algorithm.canonical_name(), hash.digest_hex);
        }
    } else {
        outln!("未生成完整摘要（任务未完整成功，任何中间状态不能作为整盘哈希）。");
    }
    outln!("报告：{}", report.label_zh());
}

fn print_device_banner(snapshot: &DeviceSnapshot) {
    errln!("设备：{}", snapshot.device_path);
    errln!("型号：{}", opt_text(&snapshot.model));
    errln!("序列号：{}", opt_text(&snapshot.serial));
    errln!("PnP 实例 ID：{}", opt_text(&snapshot.pnp_instance_id));
    errln!(
        "容量：{} 字节（{}）",
        snapshot.size_bytes,
        human_bytes(snapshot.size_bytes)
    );
    errln!("逻辑扇区：{}", opt_sector(snapshot.logical_sector_size));
    errln!("总线：{}", opt_text(&snapshot.bus_type));
}

fn opt_text(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("未知/不可用")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_interactive_indeterminate_is_fail_closed_without_explicit_flag() {
        assert_eq!(
            indeterminate_action(false, false),
            IndeterminateAction::Reject
        );
        assert_eq!(
            indeterminate_action(false, true),
            IndeterminateAction::Continue
        );
        assert_eq!(
            indeterminate_action(true, false),
            IndeterminateAction::Prompt
        );
        assert_eq!(
            indeterminate_action(true, true),
            IndeterminateAction::Prompt
        );
    }

    #[test]
    fn enumeration_failure_snapshot_is_still_checked() {
        let device = DeviceId::new(7);
        let snapshot = DeviceSnapshot::unknown(&device);
        let config = task_config(device, &snapshot, vec![Algorithm::Sha256], 8 * 1024 * 1024);
        assert!(
            config.expected_snapshot.is_some(),
            "an empty snapshot must still enter Core identity comparison"
        );
        assert_eq!(config.expected_snapshot.unwrap().serial, None);
    }

    #[test]
    fn indeterminate_prompt_uses_the_required_wording() {
        assert_eq!(
            INDETERMINATE_PROMPT,
            "无法可靠验证当前磁盘与任务创建时的设备身份，是否仍要继续？"
        );
    }
}
