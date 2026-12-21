//! Deterministic mock backend, compiled only with the `mock` feature.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::Utc;
use diskhash_core::device::mock::pattern;
use diskhash_core::device::{
    compare_identity, DeviceSnapshot, IdentityCheckResult, IdentityVerdict, PartitionInfo,
};
use diskhash_core::error::{FailureInfo, FailureKind};
use diskhash_core::hashing::{HashCollection, HashResult};
use diskhash_core::report::{ReportOptions, ReportStatus};
use diskhash_core::task::{
    HashProgress, HashTaskConfig, ReadErrorAction, ReadErrorClass, ReadErrorPolicy,
    ReadErrorRecord, SplitInfo, TargetRange, TaskEvent, TaskResult, TaskState, UnreadableRange,
};
use diskhash_core::util::generate_task_id;

use crate::backend::{write_report, WorkerMsg};

pub const MOCK_DATA_LEN: usize = 8 * 1024 * 1024;
pub const MOCK_SEED: u64 = 20_261_204;

const TICK: Duration = Duration::from_millis(100);
const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    Disks,
    Success,
    Retry,
    SplitFail,
    ZeroFill,
    Cancel,
    CancelIdle,
    FailEof,
    FailDisconnect,
    IdentityMismatch,
    IdentityIndeterminate,
    ReportFail,
}

pub const SCENE_NAMES: [&str; 12] = [
    "disks",
    "success",
    "retry",
    "split_fail",
    "zero_fill",
    "cancel",
    "cancel_idle",
    "fail_eof",
    "fail_disconnect",
    "identity_mismatch",
    "identity_indeterminate",
    "report_fail",
];

impl Scene {
    pub fn name(self) -> &'static str {
        match self {
            Scene::Disks => "disks",
            Scene::Success => "success",
            Scene::Retry => "retry",
            Scene::SplitFail => "split_fail",
            Scene::ZeroFill => "zero_fill",
            Scene::Cancel => "cancel",
            Scene::CancelIdle => "cancel_idle",
            Scene::FailEof => "fail_eof",
            Scene::FailDisconnect => "fail_disconnect",
            Scene::IdentityMismatch => "identity_mismatch",
            Scene::IdentityIndeterminate => "identity_indeterminate",
            Scene::ReportFail => "report_fail",
        }
    }

    pub fn from_name(name: &str) -> Option<Scene> {
        SCENE_NAMES
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name.trim()))
            .map(|index| Scene::ALL[index])
    }

    pub const ALL: [Scene; 12] = [
        Scene::Disks,
        Scene::Success,
        Scene::Retry,
        Scene::SplitFail,
        Scene::ZeroFill,
        Scene::Cancel,
        Scene::CancelIdle,
        Scene::FailEof,
        Scene::FailDisconnect,
        Scene::IdentityMismatch,
        Scene::IdentityIndeterminate,
        Scene::ReportFail,
    ];
}

pub fn scene_from_env() -> Scene {
    std::env::var("DISKHASH_MOCK_SCENE")
        .ok()
        .and_then(|value| Scene::from_name(&value))
        .unwrap_or(Scene::Success)
}

// ───────────────────────────── 磁盘枚举 ─────────────────────────────

#[allow(clippy::too_many_arguments)]
fn snapshot(
    number: u32,
    model: &str,
    vendor: Option<&str>,
    serial: Option<&str>,
    size: u64,
    logical: u32,
    physical: Option<u32>,
    bus: &str,
    removable: bool,
    system: bool,
) -> DeviceSnapshot {
    DeviceSnapshot {
        device_number: number,
        device_path: format!(r"\\.\PhysicalDrive{number}"),
        interface_path: Some(format!(r"\\?\mock#diskhash#{number:04}")),
        model: Some(model.to_string()),
        vendor: vendor.map(str::to_string),
        serial: serial.map(str::to_string),
        pnp_instance_id: Some(format!(r"MOCK\DISKHASH\{number:04}")),
        size_bytes: size,
        logical_sector_size: Some(logical),
        physical_sector_size: physical,
        bus_type: Some(bus.to_string()),
        device_type: Some(0),
        removable: Some(removable),
        is_system_disk: Some(system),
        info_status: if serial.is_some() && physical.is_some() {
            "complete".to_string()
        } else {
            "partial".to_string()
        },
        info_note: if serial.is_some() {
            None
        } else {
            Some("序列号不可用：设备未报告，或当前权限不足以读取身份信息。".to_string())
        },
    }
}

pub fn enumerate_disks() -> Vec<DeviceSnapshot> {
    vec![
        snapshot(
            0,
            "Samsung SSD 990 PRO 2TB",
            Some("Samsung"),
            Some("S6Z1NJ0T123456"),
            2 * 1024 * GIB,
            512,
            Some(4096),
            "NVMe",
            false,
            true,
        ),
        snapshot(
            1,
            "Crucial MX500 1TB",
            Some("Crucial"),
            None,
            1024 * GIB,
            512,
            Some(4096),
            "SATA",
            false,
            false,
        ),
        snapshot(
            2,
            "SanDisk Extreme 64GB",
            None,
            Some("4C530001290811"),
            64 * GIB,
            512,
            None,
            "USB",
            true,
            false,
        ),
        snapshot(
            3,
            "File Backed Virtual Disk",
            Some("Microsoft"),
            Some("VIRT-0003"),
            32 * GIB,
            4096,
            Some(4096),
            "File Backed Virtual",
            false,
            false,
        ),
    ]
}

#[allow(clippy::too_many_arguments)]
fn part(
    index: u32,
    offset_mib: u64,
    length: u64,
    letter: Option<char>,
    label: Option<&str>,
    file_system: Option<&str>,
    kind: &str,
    encryption: Option<&str>,
    system: bool,
    boot: bool,
) -> PartitionInfo {
    let (partition_table_style, partition_type_id) = if kind.starts_with("GPT") {
        let id = match kind {
            "GPT EFI 系统分区" => "{C12A7328-F81F-11D2-BA4B-00A0C93EC93B}",
            "GPT Microsoft 保留分区" => "{E3C9E316-0B5C-4DB8-817D-F92DF00215AE}",
            "GPT 基本数据分区" => "{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}",
            "GPT 恢复分区" => "{DE94BBA4-06D1-4D40-A16A-BFD50179D6AC}",
            _ => "{00000000-0000-0000-0000-000000000000}",
        };
        ("GPT", id)
    } else if let Some(code) = kind.strip_prefix("MBR ").and_then(|value| value.get(..4)) {
        ("MBR", code)
    } else {
        ("Unknown", "mock")
    };
    PartitionInfo {
        index,
        offset_bytes: offset_mib * MIB,
        length_bytes: length,
        drive_letter: letter,
        label: label.map(str::to_string),
        file_system: file_system.map(str::to_string),
        partition_type: Some(kind.to_string()),
        partition_table_style: Some(partition_table_style.to_string()),
        partition_type_id: Some(partition_type_id.to_string()),
        encryption: encryption.map(str::to_string),
        is_system: system,
        is_boot: boot,
    }
}

pub fn partitions_for(device_number: u32) -> Vec<PartitionInfo> {
    match device_number {
        0 => vec![
            part(
                1,
                1,
                260 * MIB,
                None,
                None,
                Some("FAT32"),
                "GPT EFI 系统分区",
                None,
                false,
                true,
            ),
            part(
                2,
                261,
                16 * MIB,
                None,
                None,
                None,
                "GPT Microsoft 保留分区",
                None,
                false,
                false,
            ),
            part(
                3,
                277,
                1900 * GIB,
                Some('C'),
                Some("系统"),
                Some("NTFS"),
                "GPT 基本数据分区",
                Some("BitLocker"),
                true,
                false,
            ),
            part(
                4,
                1900 * 1024 + 277,
                900 * MIB,
                None,
                None,
                Some("NTFS"),
                "GPT 恢复分区",
                None,
                false,
                false,
            ),
        ],
        1 => vec![
            part(
                1,
                1,
                128 * MIB,
                None,
                None,
                Some("FAT32"),
                "MBR 0x0C FAT32",
                None,
                false,
                true,
            ),
            part(
                2,
                129,
                600 * GIB,
                Some('D'),
                Some("数据"),
                Some("NTFS"),
                "MBR 0x07 NTFS/exFAT",
                None,
                false,
                false,
            ),
            part(
                3,
                600 * 1024 + 129,
                300 * GIB,
                None,
                Some("未分配卷"),
                None,
                "MBR 0x83 Linux",
                Some("LUKS2"),
                false,
                false,
            ),
        ],
        2 => vec![part(
            1,
            1,
            64 * GIB - MIB,
            Some('E'),
            Some("USB 存储"),
            Some("exFAT"),
            "MBR 0x07 NTFS/exFAT",
            None,
            false,
            false,
        )],
        _ => vec![part(
            1,
            1,
            32 * GIB - MIB,
            None,
            Some("虚拟磁盘卷"),
            Some("NTFS"),
            "GPT 基本数据分区",
            None,
            false,
            false,
        )],
    }
}

// ───────────────────────────── 任务脚本 ─────────────────────────────

enum Action {
    NonFatal {
        retries: u32,
        depth: u32,
    },
    /// The recovery chain gave up on a range and the policy filled it.
    ZeroFill {
        win32_code: u32,
        depth: u32,
    },
    Fatal {
        kind: FailureKind,
        win32_code: Option<u32>,
        class: ReadErrorClass,
        depth: u32,
        message: String,
    },
    AutoCancel,
}

fn script(scene: Scene) -> Vec<(f64, Action)> {
    match scene {
        Scene::Retry => vec![
            (
                0.30,
                Action::NonFatal {
                    retries: 2,
                    depth: 1,
                },
            ),
            (
                0.55,
                Action::NonFatal {
                    retries: 2,
                    depth: 1,
                },
            ),
        ],
        Scene::ZeroFill => vec![
            (
                0.35,
                Action::ZeroFill {
                    win32_code: 23,
                    depth: 8,
                },
            ),
            (
                0.70,
                Action::ZeroFill {
                    win32_code: 27,
                    depth: 8,
                },
            ),
        ],
        Scene::SplitFail => vec![(
            0.70,
            Action::Fatal {
                kind: FailureKind::ReadFailed,
                win32_code: Some(23),
                class: ReadErrorClass::TransientIo,
                depth: 3,
                message: "读取失败（拆分到深度 3 后仍然失败）".to_string(),
            },
        )],
        Scene::FailEof => vec![(
            0.60,
            Action::Fatal {
                kind: FailureKind::PrematureEof,
                win32_code: None,
                class: ReadErrorClass::Other,
                depth: 0,
                message: "设备提前返回 EOF：读取长度为 0".to_string(),
            },
        )],
        Scene::FailDisconnect => vec![(
            0.45,
            Action::Fatal {
                kind: FailureKind::DeviceDisconnected,
                win32_code: Some(1167),
                class: ReadErrorClass::Disconnected,
                depth: 0,
                message: "设备断开（Win32 错误 1167）：设备已不在系统中".to_string(),
            },
        )],
        Scene::Cancel => vec![(0.40, Action::AutoCancel)],
        _ => Vec::new(),
    }
}

fn real_duration(scene: Scene) -> f64 {
    match scene {
        Scene::Retry | Scene::Cancel | Scene::ZeroFill => 8.0,
        _ => 6.0,
    }
}

fn sim_speed_for(snapshot: &DeviceSnapshot) -> f64 {
    let gib = 1024.0 * 1024.0 * 1024.0;
    match snapshot.bus_type.as_deref() {
        Some("NVMe") => 2.2 * gib,
        Some("SATA") => 0.48 * gib,
        Some("USB") => 0.09 * gib,
        _ => 1.2 * gib,
    }
}

struct Run {
    tx: Sender<WorkerMsg>,
    cancel: Arc<AtomicBool>,
    snapshot: DeviceSnapshot,
    partition: Option<PartitionInfo>,
    target: TargetRange,
    identity: Option<IdentityCheckResult>,
    total: u64,
    block_size: u64,
    policy: ReadErrorPolicy,
    min_read_unit: u64,
    sim_speed: f64,
    real_duration: f64,
    start: Instant,
    data: Vec<u8>,
    collection: HashCollection,
    hashed: usize,
    bytes_read: u64,
    bytes_zero_filled: u64,
    read_errors: Vec<ReadErrorRecord>,
    unreadable_ranges: Vec<UnreadableRange>,
}

impl Run {
    fn send(&self, event: TaskEvent) {
        let _ = self.tx.send(WorkerMsg::Event(event));
    }

    fn fraction(&self) -> f64 {
        (self.start.elapsed().as_secs_f64() / self.real_duration).clamp(0.0, 1.0)
    }

    fn processed(&self) -> u64 {
        self.bytes_read.saturating_add(self.bytes_zero_filled)
    }

    fn advance(&mut self, fraction: f64) {
        let processed = (self.total as f64 * fraction) as u64;
        self.bytes_read = processed.saturating_sub(self.bytes_zero_filled);
        let target = (self.data.len() as f64 * fraction) as usize;
        if target > self.hashed {
            self.collection.update(&self.data[self.hashed..target]);
            self.hashed = target;
        }
    }

    fn sim_elapsed(&self) -> f64 {
        if self.sim_speed <= 0.0 {
            return 0.0;
        }
        (self.total as f64 / self.sim_speed) * self.read_fraction()
    }

    fn read_fraction(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.processed() as f64 / self.total as f64
        }
    }

    fn progress(&self, state: TaskState) -> HashProgress {
        let fraction = self.read_fraction();
        let sim_elapsed = self.sim_elapsed();
        let instant = self.sim_speed * (1.0 + 0.05 * (fraction * 37.0).sin());
        let average = if sim_elapsed > 0.0 {
            self.bytes_read as f64 / sim_elapsed
        } else {
            0.0
        };
        let remaining = self.total.saturating_sub(self.processed());
        let eta_seconds = (instant > 0.0).then_some(remaining as f64 / instant);
        HashProgress {
            state,
            bytes_read: self.bytes_read,
            bytes_zero_filled: self.bytes_zero_filled,
            bytes_processed: self.processed(),
            total_bytes: self.total,
            percent: fraction,
            instant_bytes_per_second: instant,
            average_bytes_per_second: average,
            elapsed_seconds: sim_elapsed,
            eta_seconds,
        }
    }

    fn push_error(&mut self, mut record: ReadErrorRecord, class: ReadErrorClass, depth: u32) {
        record.error_class = class;
        if depth > 0 && record.split.is_none() {
            record.split = Some(SplitInfo {
                depth,
                region_start: record.offset,
                region_len: record.requested_bytes,
            });
        }
        self.send(TaskEvent::ReadError(record.clone()));
        self.read_errors.push(record);
    }

    fn read_calls(&self) -> u64 {
        if self.processed() == 0 {
            0
        } else {
            (self.processed() / self.block_size.max(1)).max(1)
        }
    }

    fn finish(
        &mut self,
        state: TaskState,
        hashes: Vec<HashResult>,
        failure: Option<FailureInfo>,
    ) -> TaskResult {
        let sim_elapsed = self.sim_elapsed();
        let finished_at = Utc::now();
        let started_at =
            finished_at - chrono::Duration::milliseconds((sim_elapsed * 1000.0) as i64);
        TaskResult {
            task_id: generate_task_id(),
            state,
            device: self.snapshot.clone(),
            hashes,
            bytes_read: self.bytes_read,
            bytes_zero_filled: self.bytes_zero_filled,
            total_bytes: self.total,
            block_size: self.block_size,
            read_calls: self.read_calls(),
            read_errors: self.read_errors.clone(),
            read_errors_omitted: 0,
            unreadable_ranges: self.unreadable_ranges.clone(),
            read_error_policy: self.policy,
            min_read_unit: self.min_read_unit,
            failure,
            started_at,
            finished_at: Some(finished_at),
            identity: self.identity.clone(),
            target: self.target,
            partition: self.partition.clone(),
            read_duration_ms: (sim_elapsed * 1000.0) as u64,
        }
    }

    fn deliver(&self, result: TaskResult, report_status: ReportStatus) {
        let _ = self.tx.send(WorkerMsg::Finished {
            result: Box::new(result),
            report_status,
        });
    }
}

pub fn spawn_task(
    config: HashTaskConfig,
    report_path: Option<PathBuf>,
    report_options: ReportOptions,
    cancel: Arc<AtomicBool>,
    tx: Sender<WorkerMsg>,
) -> JoinHandle<()> {
    std::thread::spawn(move || run(config, report_path, report_options, cancel, tx))
}

fn run(
    config: HashTaskConfig,
    report_path: Option<PathBuf>,
    report_options: ReportOptions,
    cancel: Arc<AtomicBool>,
    tx: Sender<WorkerMsg>,
) {
    let scene = scene_from_env();
    let snapshot = config
        .expected_snapshot
        .clone()
        .or_else(|| enumerate_disks().into_iter().next())
        .unwrap_or_else(|| enumerate_disks().remove(0));
    let target = config
        .partition
        .as_ref()
        .map(TargetRange::from_partition)
        .unwrap_or_else(|| TargetRange::whole_device(snapshot.size_bytes));
    let identity = config
        .expected_snapshot
        .as_ref()
        .map(|expected| compare_identity(expected, &snapshot));

    let mut state = Run {
        tx,
        cancel,
        snapshot: snapshot.clone(),
        partition: config.partition.clone(),
        target,
        identity: identity.clone(),
        total: target.length.max(1),
        block_size: config.block_size.max(1),
        policy: config.read_error_policy,
        min_read_unit: config.min_read_unit,
        sim_speed: sim_speed_for(&snapshot),
        real_duration: real_duration(scene),
        start: Instant::now(),
        data: pattern(MOCK_DATA_LEN, MOCK_SEED),
        collection: HashCollection::new(config.algorithms.iter().copied()),
        hashed: 0,
        bytes_read: 0,
        bytes_zero_filled: 0,
        read_errors: Vec::new(),
        unreadable_ranges: Vec::new(),
    };

    state.send(TaskEvent::State(TaskState::Opening));

    if let Some((kind, check)) = identity_rejection(scene) {
        std::thread::sleep(Duration::from_millis(500));
        state.identity = Some(check.clone());
        state.send(TaskEvent::DeviceOpened(snapshot.clone()));
        state.send(TaskEvent::State(TaskState::Failed));
        let failure = FailureInfo::new(
            kind,
            format!("身份复核未通过：{}", check.reasons.join("；")),
        );
        let result = state.finish(TaskState::Failed, Vec::new(), Some(failure));
        state.deliver(result, ReportStatus::NotRequested);
        return;
    }

    let opening_wait = if scene == Scene::CancelIdle {
        Duration::from_millis(1200)
    } else {
        Duration::from_millis(400)
    };
    std::thread::sleep(opening_wait);

    if scene == Scene::CancelIdle {
        state.cancel.store(true, Ordering::SeqCst);
    }
    if state.cancel.load(Ordering::SeqCst) {
        state.send(TaskEvent::State(TaskState::Cancelling));
        std::thread::sleep(Duration::from_millis(400));
        state.send(TaskEvent::State(TaskState::Cancelled));
        let failure = FailureInfo::new(FailureKind::Cancelled, "任务在开始前被取消");
        let result = state.finish(TaskState::Cancelled, Vec::new(), Some(failure));
        state.deliver(result, ReportStatus::NotRequested);
        return;
    }

    state.send(TaskEvent::DeviceOpened(snapshot.clone()));
    state.send(TaskEvent::State(TaskState::Reading));
    state.send(TaskEvent::Progress(state.progress(TaskState::Reading)));

    let actions = script(scene);
    let mut next_action = 0usize;
    let mut terminal: Option<FailureInfo> = None;

    loop {
        std::thread::sleep(TICK);
        let fraction = state.fraction();

        while next_action < actions.len() && fraction >= actions[next_action].0 {
            match &actions[next_action].1 {
                Action::NonFatal { retries, depth } => {
                    let record = ReadErrorRecord {
                        offset: state.bytes_read,
                        requested_bytes: state.block_size,
                        actual_bytes: Some(state.block_size / 2),
                        win32_code: Some(23),
                        message: "瞬时错误：已重试恢复".to_string(),
                        retries: *retries,
                        fatal: false,
                        error_class: ReadErrorClass::TransientIo,
                        split: None,
                        action: ReadErrorAction::Retry,
                    };
                    state.push_error(record, ReadErrorClass::TransientIo, *depth);
                }
                Action::ZeroFill { win32_code, depth } => {
                    let offset = state.processed();
                    let length = state.min_read_unit.max(1);
                    let record = ReadErrorRecord {
                        offset,
                        requested_bytes: length,
                        actual_bytes: None,
                        win32_code: Some(*win32_code),
                        message: "介质读取错误：恢复链已用尽，按策略零填充".to_string(),
                        retries: MAX_RETRIES_DISPLAY,
                        fatal: false,
                        error_class: ReadErrorClass::MediaFault,
                        split: Some(SplitInfo {
                            depth: *depth,
                            region_start: offset,
                            region_len: length,
                        }),
                        action: ReadErrorAction::ZeroFill,
                    };
                    state.push_error(record, ReadErrorClass::MediaFault, *depth);
                    let range = UnreadableRange {
                        offset,
                        length,
                        win32_code: *win32_code,
                        retry_count: MAX_RETRIES_DISPLAY,
                        split_depth: *depth,
                        fill_byte: 0,
                    };
                    state.send(TaskEvent::UnreadableRange(range));
                    state.unreadable_ranges.push(range);
                    state.bytes_zero_filled = state
                        .bytes_zero_filled
                        .saturating_add(length)
                        .min(state.total);
                }
                Action::Fatal {
                    kind,
                    win32_code,
                    class,
                    depth,
                    message,
                } => {
                    let record = ReadErrorRecord {
                        offset: state.bytes_read,
                        requested_bytes: state.block_size,
                        actual_bytes: None,
                        win32_code: *win32_code,
                        message: message.clone(),
                        retries: MAX_RETRIES_DISPLAY,
                        fatal: true,
                        error_class: *class,
                        split: (*depth > 0).then_some(SplitInfo {
                            depth: *depth,
                            region_start: state.bytes_read,
                            region_len: state.block_size,
                        }),
                        action: ReadErrorAction::Abort,
                    };
                    state.push_error(record, *class, *depth);
                    let mut info = FailureInfo::new(*kind, message.clone());
                    info.win32_code = *win32_code;
                    terminal = Some(info);
                }
                Action::AutoCancel => state.cancel.store(true, Ordering::SeqCst),
            }
            next_action += 1;
        }

        if let Some(failure) = terminal {
            state.send(TaskEvent::Progress(state.progress(TaskState::Failed)));
            state.send(TaskEvent::State(TaskState::Failed));
            let result = state.finish(TaskState::Failed, Vec::new(), Some(failure));
            state.deliver(result, ReportStatus::NotRequested);
            return;
        }

        if state.cancel.load(Ordering::SeqCst) {
            state.send(TaskEvent::State(TaskState::Cancelling));
            std::thread::sleep(Duration::from_secs(3));
            state.send(TaskEvent::Progress(state.progress(TaskState::Cancelled)));
            state.send(TaskEvent::State(TaskState::Cancelled));
            let failure = FailureInfo::new(FailureKind::Cancelled, "用户取消任务");
            let result = state.finish(TaskState::Cancelled, Vec::new(), Some(failure));
            state.deliver(result, ReportStatus::NotRequested);
            return;
        }

        if fraction >= 1.0 {
            break;
        }
        state.advance(fraction);
        state.send(TaskEvent::Progress(state.progress(TaskState::Reading)));
    }

    state.advance(1.0);
    state.send(TaskEvent::State(TaskState::Finalizing));
    std::thread::sleep(Duration::from_millis(250));
    let collection = std::mem::replace(&mut state.collection, HashCollection::new([]));
    let hashes = collection.finalize();
    let final_state = if state.bytes_zero_filled > 0 {
        TaskState::CompletedWithZeroFill
    } else {
        TaskState::Completed
    };
    state.send(TaskEvent::Progress(state.progress(final_state)));
    state.send(TaskEvent::State(final_state));

    let result = state.finish(final_state, hashes, None);
    let effective_path = if scene == Scene::ReportFail {
        Some(invalid_report_path(report_path.as_deref()))
    } else {
        report_path
    };
    let report_status = write_report(&result, effective_path.as_deref(), &report_options);
    state.deliver(result, report_status);
}

/// Maximum retry count shown in mock diagnostics.
const MAX_RETRIES_DISPLAY: u32 = 2;

fn identity_rejection(scene: Scene) -> Option<(FailureKind, IdentityCheckResult)> {
    match scene {
        Scene::IdentityMismatch => Some((
            FailureKind::DeviceIdentityMismatch,
            IdentityCheckResult {
                verdict: IdentityVerdict::Mismatch,
                reasons: vec![
                    "型号不一致：选择时为「Samsung SSD 990 PRO 2TB」，打开后为「Mock Disk 3000」"
                        .to_string(),
                    "容量不一致：选择时为 2147483648000 字节，打开后为 1073741824000 字节"
                        .to_string(),
                ],
                reliable_fields: Vec::new(),
            },
        )),
        Scene::IdentityIndeterminate => Some((
            FailureKind::DeviceIdentityIndeterminate,
            IdentityCheckResult {
                verdict: IdentityVerdict::Indeterminate,
                reasons: vec![
                    "序列号不可用：设备未报告序列号".to_string(),
                    "容量不可用：无法核对容量".to_string(),
                ],
                reliable_fields: Vec::new(),
            },
        )),
        _ => None,
    }
}

fn invalid_report_path(base: Option<&Path>) -> PathBuf {
    let parent = base
        .and_then(Path::parent)
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    parent.join("DiskHash-Mock-Report?.html")
}
