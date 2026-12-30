//! Command line interface: `list` and `hash`, sharing the same core as the GUI.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use diskhash_core::device::{
    disks_backing_path, enumerate_devices, enumerate_partitions, DeviceId, DeviceSnapshot,
    IdentityCheckResult, WindowsDeviceOpener,
};
use diskhash_core::error::FailureKind;
use diskhash_core::hashing::Algorithm;
use diskhash_core::report::{default_file_name, generate_and_write_with, Overwrite, ReportStatus};
use diskhash_core::task::{
    run_hash_task_with_confirmation, HashProgress, HashTaskConfig, ReadErrorAction, ReadErrorClass,
    ReadErrorPolicy, ReadErrorRecord, TaskEvent, TaskResult, TaskState, DEFAULT_MIN_READ_UNIT,
    MAX_MIN_READ_UNIT,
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
/// The whole target was processed, but at least one range was zero-filled.
/// Distinct from 0 so a script never mistakes a synthetic digest for a clean
/// one.
const EXIT_ZERO_FILL: i32 = 7;
/// stdout could not be written in full, so anything on stdout is incomplete.
/// Never reported as a successful run.
const EXIT_OUTPUT: i32 = 8;
/// Refused before reading: an output target sits on the disk being measured.
const EXIT_SAME_DISK: i32 = 9;
/// Refused before reading: the report target already exists.
const EXIT_REPORT_EXISTS: i32 = 10;

/// Machine-readable schema of `hash --json`.
const HASH_SCHEMA_VERSION: &str = "1.2";
/// Machine-readable schema of `list --json` (unchanged in 1.2).
const LIST_SCHEMA_VERSION: &str = "1.1";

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

    /// 不可读范围的处理策略：zero-fill（默认，记录并以 0x00 填充后继续）或 strict（任务失败）
    #[arg(long, value_name = "POLICY", default_value = "zero-fill")]
    read_error_policy: String,

    /// 坏块定位粒度（字节）。默认 32768（32 KiB），精细模式可用 4096；不得小于设备逻辑扇区大小
    #[arg(long, value_name = "BYTES", default_value_t = DEFAULT_MIN_READ_UNIT)]
    min_read_unit: u64,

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

    /// 允许报告或重定向输出位于被测物理盘（会改变被测盘内容，摘要不可信）
    #[arg(long)]
    allow_same_disk_report: bool,

    /// 允许覆盖已存在的报告文件（会销毁上一次报告）
    #[arg(long)]
    overwrite_report: bool,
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
            schema_version: LIST_SCHEMA_VERSION,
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

/// Refuse before any read when an output target sits on the disk being
/// measured, or when the report would replace an existing file. Both are
/// decided before the device is opened, so a refused run never touches the
/// measured disk.
fn check_output_safety(
    device: &DeviceId,
    report_target: &ReportTarget,
    allow_same_disk: bool,
    overwrite: bool,
) -> Result<(), i32> {
    let mut probes: Vec<(String, PathBuf)> = Vec::new();
    match report_target {
        ReportTarget::None => {}
        ReportTarget::Explicit(path) => probes.push(("报告".to_string(), path.clone())),
        ReportTarget::DefaultDirectory(dir) => probes.push(("报告目录".to_string(), dir.clone())),
    }
    if let Some(path) = support::redirected_stdout_path() {
        probes.push(("标准输出重定向".to_string(), path));
    }
    if let Some(path) = support::redirected_stderr_path() {
        probes.push(("标准错误重定向".to_string(), path));
    }

    for (label, path) in &probes {
        match disks_backing_path(path) {
            Ok(disks) if disks.contains(&device.number) => {
                if !allow_same_disk {
                    errln!(
                        "拒绝执行：{} {} 与被测磁盘 PhysicalDrive{} 位于同一物理盘。",
                        label,
                        path.display(),
                        device.number
                    );
                    errln!("写入该位置会改变被测盘内容，本次摘要与后续比对都不可信。");
                    errln!("请改用另一块物理盘上的位置（或使用 --no-report）；确认无误后可用 --allow-same-disk-report 强制继续。");
                    return Err(EXIT_SAME_DISK);
                }
                errln!(
                    "警告：{} {} 与被测磁盘位于同一物理盘，已按 --allow-same-disk-report 强制继续。",
                    label,
                    path.display()
                );
                errln!("警告：写入该位置会改变被测盘内容，本次摘要与后续比对都不可信。");
            }
            Ok(_) => {}
            Err(error) => {
                errln!(
                    "提示：无法验证{} {} 所在的物理盘（{error}）；继续执行。",
                    label,
                    path.display()
                );
            }
        }
    }

    if let Some(path) = report_target.explicit_path() {
        if path.exists() {
            if !overwrite {
                errln!("拒绝执行：报告目标已存在：{}", path.display());
                errln!("覆盖会销毁上一次报告。请手动删除该文件、改用其他路径，或使用 --overwrite-report 显式覆盖。");
                return Err(EXIT_REPORT_EXISTS);
            }
            errln!(
                "警告：将覆盖已存在的报告 {}（已按 --overwrite-report 显式允许）。",
                path.display()
            );
        }
    }
    Ok(())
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

    let policy = match ReadErrorPolicy::parse(&args.read_error_policy) {
        Some(policy) => policy,
        None => {
            errln!(
                "参数错误：未知的 --read-error-policy「{}」（支持：strict、zero-fill）。",
                args.read_error_policy
            );
            return EXIT_ARGUMENT;
        }
    };
    if args.min_read_unit == 0 || args.min_read_unit > MAX_MIN_READ_UNIT {
        errln!(
            "参数错误：--min-read-unit 必须在 1–{} 字节之间。",
            MAX_MIN_READ_UNIT
        );
        return EXIT_ARGUMENT;
    }

    let report_target = if args.no_report {
        ReportTarget::None
    } else if let Some(path) = args.report.clone() {
        ReportTarget::Explicit(path)
    } else {
        ReportTarget::DefaultDirectory(support::current_dir())
    };

    if let Err(code) = check_output_safety(
        &device,
        &report_target,
        args.allow_same_disk_report,
        args.overwrite_report,
    ) {
        return code;
    }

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
    errln!(
        "读取错误策略：{} · 坏块定位粒度：{} 字节",
        policy.label_zh(),
        args.min_read_unit
    );
    if policy == ReadErrorPolicy::ZeroFillAndContinue {
        errln!(
            "提示：不可读范围将以 0x00 填充后参与摘要，所得摘要对应合成数据流；完成时退出码为 7。"
        );
    }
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

    let config = task_config(
        device,
        &snapshot,
        algorithms.clone(),
        block_size,
        policy,
        args.min_read_unit,
    );
    let opener = WindowsDeviceOpener;
    let show_progress = !args.quiet && crate::support::stderr_is_terminal();
    let mut last_print = Instant::now();
    let mut last_line_len = 0usize;
    let mut tally = ReadTally::default();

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
                    || progress.bytes_processed >= progress.total_bytes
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
                tally.record(&error);
                if error.fatal {
                    if show_progress && last_line_len > 0 {
                        errln!();
                        last_line_len = 0;
                    }
                    errln!("读取错误：偏移 {} 字节：{}", error.offset, error.message);
                }
            }
            TaskEvent::UnreadableRange(range) => {
                if show_progress && last_line_len > 0 {
                    errln!();
                    last_line_len = 0;
                }
                errln!(
                    "不可读范围：偏移 {} 字节，长度 {} 字节，Win32 错误 {}，已以 0x{:02X} 填充。",
                    range.offset,
                    range.length,
                    range.win32_code,
                    range.fill_byte
                );
            }
            TaskEvent::State(_) | TaskEvent::DeviceOpened(_) => {}
        },
        &mut confirm_indeterminate,
        &mut |number| enumerate_partitions(number),
    );

    if show_progress && last_line_len > 0 {
        errln!();
    }

    let overwrite = if args.overwrite_report {
        Overwrite::Replace
    } else {
        Overwrite::Refuse
    };
    let report_path = report_target.resolve(&result.task_id);
    let report_status = match &report_path {
        Some(path) => {
            match generate_and_write_with(&result, path, &support::report_options(), overwrite) {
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
            }
        }
        None => ReportStatus::NotRequested,
    };

    if tally.short_reads > 0 {
        errln!(
            "发生 {} 次短读，已按实际读取字节继续；详细记录见结果与报告。",
            tally.short_reads
        );
    }
    if tally.retries > 0 || tally.splits > 0 {
        errln!(
            "读取恢复：重试 {} 次、拆分 {} 次；详细记录见结果与报告。",
            tally.retries,
            tally.splits
        );
    }

    let code = compute_exit_code(&result, &report_status);
    if args.json {
        let summary = HashSummaryJson {
            schema_version: HASH_SCHEMA_VERSION,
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
    if support::stdout_failed() {
        errln!("标准输出写入失败：本次结果摘要可能不完整。");
        return EXIT_OUTPUT;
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
    read_error_policy: ReadErrorPolicy,
    min_read_unit: u64,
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
        read_error_policy,
        min_read_unit,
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
        TaskState::CompletedWithZeroFill => EXIT_ZERO_FILL,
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
    } else if base == EXIT_ZERO_FILL && matches!(report, ReportStatus::Failed { .. }) {
        // The zero-fill outcome must stay recognisable even when the report
        // also failed, so it is never downgraded to the plain report code.
        EXIT_ZERO_FILL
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
    let filled = if progress.bytes_zero_filled > 0 {
        format!("  零填充 {}", human_bytes(progress.bytes_zero_filled))
    } else {
        String::new()
    };
    format!(
        "{}  {:.2}%  {} / {}{}  速度 {}/s  平均 {}/s  ETA {}  已运行 {}",
        progress.state.label_zh(),
        progress.percent * 100.0,
        human_bytes(progress.bytes_processed),
        human_bytes(progress.total_bytes),
        filled,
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
        "设备实读：{} 字节（{:.4}%）",
        result.bytes_read,
        result.device_percent() * 100.0
    );
    outln!("零填充：{} 字节", result.bytes_zero_filled);
    outln!(
        "参与摘要：{} 字节（{:.4}%）",
        result.bytes_processed(),
        result.percent() * 100.0
    );
    outln!("读取错误策略：{}", result.read_error_policy.label_zh());
    outln!("最小恢复粒度：{} 字节", result.min_read_unit);
    outln!("读取块大小：{} 字节", result.block_size);
    outln!("读取调用：{} 次", result.read_calls);
    outln!(
        "读取错误：{} 条{}",
        result.read_errors.len(),
        if result.read_errors_omitted > 0 {
            format!("（另有 {} 条超出上限未保留）", result.read_errors_omitted)
        } else {
            String::new()
        }
    );
    outln!("任务耗时：{}", human_duration(result.duration()));

    for range in &result.unreadable_ranges {
        outln!(
            "不可读范围：偏移 {} 字节，长度 {} 字节，Win32 错误 {}，重试 {}，拆分深度 {}，填充 0x{:02X}",
            range.offset,
            range.length,
            range.win32_code,
            range.retry_count,
            range.split_depth,
            range.fill_byte
        );
    }

    if result.has_complete_hashes() {
        if result.has_zero_fill() {
            outln!("摘要类型：零填充数据流摘要（设备可读字节 + 不可读范围的 0x00 填充）");
            outln!("注意：该摘要不代表源介质不可读区域的真实内容。");
        } else {
            outln!("摘要类型：原始数据流摘要");
        }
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

/// A media fault that was retried, split or zero-filled is not a short read:
/// only `PartialRead` means the device returned fewer bytes than requested.
#[derive(Default)]
struct ReadTally {
    short_reads: u64,
    retries: u64,
    splits: u64,
}

impl ReadTally {
    fn record(&mut self, error: &ReadErrorRecord) {
        if error.fatal {
            return;
        }
        if error.error_class == ReadErrorClass::PartialRead {
            self.short_reads += 1;
            return;
        }
        match error.action {
            ReadErrorAction::Retry => self.retries += 1,
            ReadErrorAction::Split => self.splits += 1,
            ReadErrorAction::ZeroFill | ReadErrorAction::Abort => {}
        }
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
        let config = task_config(
            device,
            &snapshot,
            vec![Algorithm::Sha256],
            8 * 1024 * 1024,
            ReadErrorPolicy::Strict,
            DEFAULT_MIN_READ_UNIT,
        );
        assert!(
            config.expected_snapshot.is_some(),
            "an empty snapshot must still enter Core identity comparison"
        );
        assert_eq!(config.expected_snapshot.unwrap().serial, None);
        assert_eq!(config.read_error_policy, ReadErrorPolicy::Strict);
        assert_eq!(config.min_read_unit, DEFAULT_MIN_READ_UNIT);
    }

    #[test]
    fn policy_argument_accepts_the_documented_spellings() {
        assert_eq!(
            ReadErrorPolicy::parse("strict"),
            Some(ReadErrorPolicy::Strict)
        );
        for value in ["zero-fill", "zero_fill", "zerofill", "ZeroFill"] {
            assert_eq!(
                ReadErrorPolicy::parse(value),
                Some(ReadErrorPolicy::ZeroFillAndContinue),
                "{value}"
            );
        }
        assert_eq!(ReadErrorPolicy::parse("nonsense"), None);
    }

    #[test]
    fn indeterminate_prompt_uses_the_required_wording() {
        assert_eq!(
            INDETERMINATE_PROMPT,
            "无法可靠验证当前磁盘与任务创建时的设备身份，是否仍要继续？"
        );
    }

    #[test]
    fn media_fault_recoveries_are_not_counted_as_short_reads() {
        let record = |error_class, action, fatal| ReadErrorRecord {
            offset: 20610809856,
            requested_bytes: 8 * 1024 * 1024,
            actual_bytes: None,
            win32_code: Some(23),
            message: String::new(),
            retries: 2,
            fatal,
            error_class,
            split: None,
            action,
        };
        let mut tally = ReadTally::default();
        tally.record(&record(
            ReadErrorClass::MediaFault,
            ReadErrorAction::Retry,
            false,
        ));
        tally.record(&record(
            ReadErrorClass::MediaFault,
            ReadErrorAction::Split,
            false,
        ));
        tally.record(&record(
            ReadErrorClass::MediaFault,
            ReadErrorAction::ZeroFill,
            false,
        ));
        tally.record(&record(
            ReadErrorClass::MediaFault,
            ReadErrorAction::Abort,
            true,
        ));
        assert_eq!(
            (tally.short_reads, tally.retries, tally.splits),
            (0, 1, 1),
            "重试/拆分/零填充都不得计入短读"
        );

        let mut partial = record(ReadErrorClass::PartialRead, ReadErrorAction::Retry, false);
        partial.actual_bytes = Some(4096);
        partial.win32_code = None;
        tally.record(&partial);
        assert_eq!((tally.short_reads, tally.retries, tally.splits), (1, 1, 1));
    }
}
