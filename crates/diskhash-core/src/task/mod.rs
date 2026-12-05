//! Task lifecycle, target range validation and the single-read multi-algorithm
//! runner.

pub mod progress;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::device::{
    compare_identity, BlockDevice, DeviceId, DeviceOpener, DeviceSnapshot, IdentityCheckResult,
    PartitionInfo,
};
use crate::error::{CoreError, DeviceError, FailureInfo, FailureKind};
use crate::hashing::{Algorithm, HashCollection, HashResult};
use crate::util::{fraction, generate_task_id, now_utc, round_up};
use progress::ProgressTracker;

pub const BLOCK_SIZE_OPTIONS_MIB: [u64; 5] = [1, 4, 8, 16, 32];
pub const DEFAULT_BLOCK_SIZE_MIB: u64 = 8;
pub const MAX_BLOCK_SIZE_BYTES: u64 = 64 * 1024 * 1024;
/// Bounded, auditable retry policy. The first attempt is not a retry.
pub const MAX_RETRIES_PER_READ: u32 = 2;
/// Bound recursive splitting so a persistently failing range cannot produce an
/// unbounded number of I/O attempts.
pub const MAX_SPLIT_DEPTH: u32 = 8;
const RETRY_DELAY: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Pending,
    Opening,
    Reading,
    Finalizing,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
}

impl TaskState {
    pub fn label_zh(self) -> &'static str {
        match self {
            TaskState::Pending => "等待开始",
            TaskState::Opening => "正在打开设备",
            TaskState::Reading => "读取与计算中",
            TaskState::Finalizing => "正在完成摘要",
            TaskState::Cancelling => "正在取消",
            TaskState::Completed => "完成",
            TaskState::Failed => "失败",
            TaskState::Cancelled => "已取消",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled
        )
    }

    pub fn is_running(self) -> bool {
        matches!(
            self,
            TaskState::Opening | TaskState::Reading | TaskState::Finalizing | TaskState::Cancelling
        )
    }
}

/// The exact byte range a task reads and hashes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRange {
    pub start_offset: u64,
    pub length: u64,
}

impl TargetRange {
    pub fn whole_device(device_length: u64) -> Self {
        TargetRange {
            start_offset: 0,
            length: device_length,
        }
    }

    pub fn from_partition(partition: &PartitionInfo) -> Self {
        TargetRange {
            start_offset: partition.offset_bytes,
            length: partition.length_bytes,
        }
    }

    pub fn end_checked(self) -> Result<u64, CoreError> {
        if self.length == 0 {
            return Err(CoreError::InvalidArgument("目标范围长度为 0".to_string()));
        }
        self.start_offset
            .checked_add(self.length)
            .ok_or_else(|| CoreError::InvalidArgument("目标偏移与长度相加溢出".to_string()))
    }

    pub fn validate(self, device_length: u64) -> Result<(), CoreError> {
        let end = self.end_checked()?;
        if end > device_length {
            return Err(CoreError::InvalidArgument(format!(
                "目标范围结束于 {} 字节，超过设备长度 {} 字节",
                end, device_length
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct HashTaskConfig {
    pub device: DeviceId,
    pub algorithms: Vec<Algorithm>,
    pub block_size: u64,
    /// Snapshot frozen when the task is created. `None` still goes through the
    /// same three-state identity check (it becomes `Indeterminate`, because no
    /// reliable identifier was captured); it never bypasses verification.
    pub expected_snapshot: Option<DeviceSnapshot>,
    /// `None` means whole disk; `Some` means the frozen partition target.
    pub partition: Option<PartitionInfo>,
}

impl HashTaskConfig {
    pub fn new(device: DeviceId, algorithms: Vec<Algorithm>, block_size: u64) -> Self {
        HashTaskConfig {
            device,
            algorithms,
            block_size,
            expected_snapshot: None,
            partition: None,
        }
    }

    pub fn target_for(&self, device_length: u64) -> Result<TargetRange, CoreError> {
        let target = self
            .partition
            .as_ref()
            .map(TargetRange::from_partition)
            .unwrap_or_else(|| TargetRange::whole_device(device_length));
        target.validate(device_length)?;
        Ok(target)
    }

    fn provisional_target(&self) -> TargetRange {
        self.partition
            .as_ref()
            .map(TargetRange::from_partition)
            .unwrap_or_else(|| {
                TargetRange::whole_device(
                    self.expected_snapshot
                        .as_ref()
                        .map(|snapshot| snapshot.size_bytes)
                        .unwrap_or(0),
                )
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadErrorClass {
    TransientIo,
    Disconnected,
    AccessDenied,
    Timeout,
    Driver,
    PartialRead,
    Other,
}

impl ReadErrorClass {
    pub fn label_zh(self) -> &'static str {
        match self {
            ReadErrorClass::TransientIo => "瞬时 I/O 错误",
            ReadErrorClass::Disconnected => "设备断开",
            ReadErrorClass::AccessDenied => "访问被拒绝",
            ReadErrorClass::Timeout => "超时",
            ReadErrorClass::Driver => "驱动错误",
            ReadErrorClass::PartialRead => "短读",
            ReadErrorClass::Other => "其他",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitInfo {
    /// `0` means the original block was retried without splitting.
    pub depth: u32,
    pub region_start: u64,
    pub region_len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadErrorRecord {
    pub offset: u64,
    pub requested_bytes: u64,
    pub actual_bytes: Option<u64>,
    pub win32_code: Option<u32>,
    pub message: String,
    pub retries: u32,
    /// `true` only for an error that stops the task.
    pub fatal: bool,
    pub error_class: ReadErrorClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashProgress {
    pub state: TaskState,
    pub bytes_read: u64,
    pub total_bytes: u64,
    pub percent: f64,
    pub instant_bytes_per_second: f64,
    pub average_bytes_per_second: f64,
    pub elapsed_seconds: f64,
    pub eta_seconds: Option<f64>,
}

#[derive(Debug, Clone)]
pub enum TaskEvent {
    State(TaskState),
    DeviceOpened(DeviceSnapshot),
    Progress(HashProgress),
    ReadError(ReadErrorRecord),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResult {
    pub task_id: String,
    pub state: TaskState,
    pub device: DeviceSnapshot,
    pub hashes: Vec<HashResult>,
    pub bytes_read: u64,
    pub total_bytes: u64,
    pub block_size: u64,
    pub read_calls: u64,
    pub read_errors: Vec<ReadErrorRecord>,
    pub failure: Option<FailureInfo>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub identity: Option<IdentityCheckResult>,
    #[serde(default)]
    pub target: TargetRange,
    /// Frozen partition metadata; `None` for a whole-disk target.
    #[serde(default)]
    pub partition: Option<PartitionInfo>,
    /// Time spent in the read/hash pass, separate from finalization/reporting.
    #[serde(default)]
    pub read_duration_ms: u64,
}

impl TaskResult {
    pub fn has_complete_hashes(&self) -> bool {
        self.state == TaskState::Completed
            && !self.hashes.is_empty()
            && self.hashes.iter().all(|hash| hash.complete)
    }

    pub fn duration(&self) -> Duration {
        match self.finished_at {
            Some(finished) => {
                let millis = (finished - self.started_at).num_milliseconds();
                Duration::from_millis(millis.max(0) as u64)
            }
            None => Duration::ZERO,
        }
    }

    pub fn percent(&self) -> f64 {
        fraction(self.bytes_read, self.total_bytes)
    }
}

fn emit_progress(
    emit: &mut dyn FnMut(TaskEvent),
    tracker: &mut ProgressTracker,
    state: TaskState,
    bytes_read: u64,
    total_bytes: u64,
) {
    let sample = tracker.sample(Instant::now(), bytes_read);
    emit(TaskEvent::Progress(HashProgress {
        state,
        bytes_read,
        total_bytes,
        percent: fraction(bytes_read, total_bytes),
        instant_bytes_per_second: sample.instant_bytes_per_second,
        average_bytes_per_second: sample.average_bytes_per_second,
        elapsed_seconds: sample.elapsed_seconds,
        eta_seconds: sample.eta_seconds,
    }));
}

fn classify_device_error(error: &DeviceError) -> ReadErrorClass {
    match error {
        DeviceError::PermissionDenied { .. } => ReadErrorClass::AccessDenied,
        DeviceError::Disconnected { .. } => ReadErrorClass::Disconnected,
        DeviceError::ReadFailed { code, .. } => classify_win32_read_code(*code),
        DeviceError::PrematureEof { .. } => ReadErrorClass::Other,
        _ => ReadErrorClass::Other,
    }
}

fn classify_win32_read_code(code: u32) -> ReadErrorClass {
    match code {
        5 => ReadErrorClass::AccessDenied,
        1167 => ReadErrorClass::Disconnected,
        121 => ReadErrorClass::Timeout,
        23 | 1 | 22 | 1117 => ReadErrorClass::TransientIo,
        3 | 1112 | 1119 => ReadErrorClass::Driver,
        _ => ReadErrorClass::Other,
    }
}

fn retryable(class: ReadErrorClass) -> bool {
    !matches!(
        class,
        ReadErrorClass::Disconnected | ReadErrorClass::AccessDenied
    )
}

fn splittable(class: ReadErrorClass) -> bool {
    matches!(
        class,
        ReadErrorClass::TransientIo | ReadErrorClass::Timeout | ReadErrorClass::Driver
    )
}

enum RangeFailure {
    Cancelled,
    Fatal(FailureInfo),
}

struct ReadRunner<'a> {
    device: &'a mut dyn BlockDevice,
    buffer: &'a mut [u8],
    sector: u64,
    total_bytes: u64,
    collection: &'a mut HashCollection,
    bytes_read: &'a mut u64,
    read_calls: &'a mut u64,
    read_errors: &'a mut Vec<ReadErrorRecord>,
    tracker: &'a mut ProgressTracker,
    cancel: &'a AtomicBool,
    emit: &'a mut dyn FnMut(TaskEvent),
    last_emit: &'a mut Instant,
}

impl ReadRunner<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn maybe_emit_progress(&mut self, force: bool) {
        let now = Instant::now();
        if force
            || now.saturating_duration_since(*self.last_emit) >= Duration::from_millis(100)
            || *self.bytes_read >= self.total_bytes
        {
            emit_progress(
                self.emit,
                self.tracker,
                TaskState::Reading,
                *self.bytes_read,
                self.total_bytes,
            );
            *self.last_emit = now;
        }
    }

    fn push_error(&mut self, record: ReadErrorRecord) {
        (self.emit)(TaskEvent::ReadError(record.clone()));
        self.read_errors.push(record);
    }

    fn read_range(
        &mut self,
        start_offset: u64,
        length: u64,
        depth: u32,
    ) -> Result<(), RangeFailure> {
        if length == 0 {
            return Ok(());
        }
        let mut current_start = start_offset;
        let mut remaining = length;
        let mut attempt = 0u32;

        loop {
            if self.cancelled() {
                return Err(RangeFailure::Cancelled);
            }
            let aligned_start = current_start - (current_start % self.sector);
            let skip = (current_start - aligned_start) as usize;
            let desired = remaining.checked_add(skip as u64).ok_or_else(|| {
                RangeFailure::Fatal(FailureInfo::new(
                    FailureKind::Internal,
                    "读取范围长度计算溢出",
                ))
            })?;
            let read_len = round_up(desired, self.sector)
                .min(self.buffer.len() as u64)
                .max(self.sector);
            if read_len > self.buffer.len() as u64 || read_len > u32::MAX as u64 {
                return Err(RangeFailure::Fatal(FailureInfo::new(
                    FailureKind::Internal,
                    format!(
                        "读取缓冲区不足：需要 {} 字节，实际 {} 字节",
                        read_len,
                        self.buffer.len()
                    ),
                )));
            }
            let read_len = read_len as usize;
            *self.read_calls += 1;

            match self
                .device
                .read_at(aligned_start, &mut self.buffer[..read_len])
            {
                Ok(n) if n > read_len => {
                    let record = ReadErrorRecord {
                        offset: current_start,
                        requested_bytes: remaining,
                        actual_bytes: Some(n as u64),
                        win32_code: None,
                        message: "底层读取返回的长度超过请求长度（驱动异常）".to_string(),
                        retries: attempt,
                        fatal: true,
                        error_class: ReadErrorClass::Driver,
                        split: None,
                    };
                    self.push_error(record);
                    return Err(RangeFailure::Fatal(FailureInfo::new(
                        FailureKind::Internal,
                        "驱动返回了无效的读取长度",
                    )));
                }
                Ok(0) => {
                    let record = ReadErrorRecord {
                        offset: current_start,
                        requested_bytes: remaining,
                        actual_bytes: Some(0),
                        win32_code: None,
                        message: "设备提前返回 EOF：读取长度为 0".to_string(),
                        retries: attempt,
                        fatal: true,
                        error_class: ReadErrorClass::Other,
                        split: None,
                    };
                    self.push_error(record);
                    let end = current_start.saturating_add(remaining);
                    return Err(RangeFailure::Fatal(FailureInfo::new(
                        FailureKind::PrematureEof,
                        format!(
                            "提前结束：目标结束偏移 {end}，仅成功读取 {} 字节",
                            *self.bytes_read
                        ),
                    )));
                }
                Ok(n) => {
                    if self.cancelled() {
                        return Err(RangeFailure::Cancelled);
                    }
                    if n <= skip {
                        let record = ReadErrorRecord {
                            offset: current_start,
                            requested_bytes: remaining,
                            actual_bytes: Some(n as u64),
                            win32_code: None,
                            message: "重新对齐读取未返回新数据".to_string(),
                            retries: attempt,
                            fatal: true,
                            error_class: ReadErrorClass::Other,
                            split: None,
                        };
                        self.push_error(record);
                        return Err(RangeFailure::Fatal(FailureInfo::new(
                            FailureKind::PrematureEof,
                            format!("读取未返回新数据（偏移 {current_start}）"),
                        )));
                    }

                    let available = n - skip;
                    let take = available.min(remaining as usize);
                    self.collection.update(&self.buffer[skip..skip + take]);
                    *self.bytes_read =
                        self.bytes_read.checked_add(take as u64).ok_or_else(|| {
                            RangeFailure::Fatal(FailureInfo::new(
                                FailureKind::Internal,
                                "已读取字节计数溢出",
                            ))
                        })?;
                    self.maybe_emit_progress(take as u64 == remaining);

                    if take < remaining as usize {
                        let split = (depth > 0).then_some(SplitInfo {
                            depth,
                            region_start: current_start,
                            region_len: remaining,
                        });
                        self.push_error(ReadErrorRecord {
                            offset: current_start,
                            requested_bytes: remaining,
                            actual_bytes: Some(take as u64),
                            win32_code: None,
                            message: "短读：已按实际读取字节继续".to_string(),
                            retries: attempt,
                            fatal: false,
                            error_class: ReadErrorClass::PartialRead,
                            split,
                        });
                        current_start += take as u64;
                        remaining -= take as u64;
                        attempt = 0;
                        continue;
                    }
                    return Ok(());
                }
                Err(error) => {
                    if self.cancelled() {
                        return Err(RangeFailure::Cancelled);
                    }
                    let class = classify_device_error(&error);
                    let will_retry = attempt < MAX_RETRIES_PER_READ && retryable(class);
                    let can_split = !will_retry
                        && splittable(class)
                        && depth < MAX_SPLIT_DEPTH
                        && remaining > self.sector;
                    let split = (will_retry || can_split || depth > 0).then_some(SplitInfo {
                        depth,
                        region_start: current_start,
                        region_len: remaining,
                    });
                    let record = ReadErrorRecord {
                        offset: current_start,
                        requested_bytes: remaining,
                        actual_bytes: None,
                        win32_code: error.win32_code(),
                        message: error.to_string(),
                        retries: attempt,
                        fatal: !(will_retry || can_split),
                        error_class: class,
                        split,
                    };
                    self.push_error(record);

                    if will_retry {
                        if self.cancelled() {
                            return Err(RangeFailure::Cancelled);
                        }
                        std::thread::sleep(RETRY_DELAY);
                        if self.cancelled() {
                            return Err(RangeFailure::Cancelled);
                        }
                        attempt += 1;
                        continue;
                    }

                    if can_split {
                        let half = remaining / 2;
                        let mut left = (half / self.sector) * self.sector;
                        if left == 0 {
                            left = self.sector;
                        }
                        if left >= remaining {
                            left = remaining - 1;
                        }
                        if left == 0 {
                            return Err(RangeFailure::Fatal(error.to_failure_info()));
                        }
                        self.read_range(current_start, left, depth + 1)?;
                        self.read_range(current_start + left, remaining - left, depth + 1)?;
                        return Ok(());
                    }

                    return Err(RangeFailure::Fatal(error.to_failure_info()));
                }
            }
        }
    }
}

/// Run a task with the default policy: an indeterminate identity is rejected.
///
/// This wrapper is kept for callers that do not have an interactive
/// confirmation channel. GUI and CLI use
/// [`run_hash_task_with_confirmation`] so the same identity rule can be
/// surfaced to the user.
pub fn run_hash_task<O: DeviceOpener + ?Sized>(
    config: &HashTaskConfig,
    opener: &O,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(TaskEvent),
) -> TaskResult {
    run_hash_task_with_confirmation(
        config,
        opener,
        cancel,
        emit,
        &mut |_| false,
        &mut |number| crate::device::enumerate_partitions(number),
    )
}

/// Run a full hash task over the configured target range.
///
/// The same opened handle is used for identity verification and all reads. No
/// digest is finalized for a failed or cancelled task. `confirm_indeterminate`
/// is invoked only when the identity is [`crate::device::IdentityVerdict::Indeterminate`];
/// it must return `true` to proceed, and `false` rejects the task before any
/// data read.
#[allow(clippy::drop_non_drop)] // Explicit drop ends the runner's mutable borrows.
pub fn run_hash_task_with_confirmation<O: DeviceOpener + ?Sized>(
    config: &HashTaskConfig,
    opener: &O,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(TaskEvent),
    confirm_indeterminate: &mut dyn FnMut(&IdentityCheckResult) -> bool,
    partition_query: &mut dyn FnMut(u32) -> Result<Vec<PartitionInfo>, CoreError>,
) -> TaskResult {
    let task_id = generate_task_id();
    let started_at = now_utc();
    let start_instant = Instant::now();
    let mut snapshot = DeviceSnapshot::unknown(&config.device);
    let mut identity: Option<IdentityCheckResult> = None;
    let mut target = config.provisional_target();
    let mut read_duration_ms = 0u64;

    macro_rules! finish {
        ($state:expr, $hashes:expr, $bytes:expr, $total:expr, $calls:expr, $errors:expr, $failure:expr) => {
            TaskResult {
                task_id: task_id.clone(),
                state: $state,
                device: snapshot.clone(),
                hashes: $hashes,
                bytes_read: $bytes,
                total_bytes: $total,
                block_size: config.block_size,
                read_calls: $calls,
                read_errors: $errors,
                failure: $failure,
                started_at,
                finished_at: Some(now_utc()),
                identity: identity.clone(),
                target,
                partition: config.partition.clone(),
                read_duration_ms,
            }
        };
    }

    if config.algorithms.is_empty() {
        return finish!(
            TaskState::Failed,
            Vec::new(),
            0,
            target.length,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::InvalidArgument,
                "未选择任何哈希算法"
            ))
        );
    }
    if config.block_size == 0 || config.block_size > MAX_BLOCK_SIZE_BYTES {
        return finish!(
            TaskState::Failed,
            Vec::new(),
            0,
            target.length,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::InvalidArgument,
                format!(
                    "读取块大小 {} 字节无效（允许范围 1..={} 字节）",
                    config.block_size, MAX_BLOCK_SIZE_BYTES
                )
            ))
        );
    }
    if cancel.load(Ordering::SeqCst) {
        return finish!(
            TaskState::Cancelled,
            Vec::new(),
            0,
            target.length,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::Cancelled,
                "任务在开始前被取消"
            ))
        );
    }

    emit(TaskEvent::State(TaskState::Opening));
    let mut opened = match opener.open(&config.device) {
        Ok(opened) => opened,
        Err(error) => {
            emit(TaskEvent::State(TaskState::Failed));
            return finish!(
                TaskState::Failed,
                Vec::new(),
                0,
                target.length,
                0,
                Vec::new(),
                Some(error.to_failure_info())
            );
        }
    };
    snapshot = opened.snapshot;
    emit(TaskEvent::DeviceOpened(snapshot.clone()));

    if cancel.load(Ordering::SeqCst) {
        emit(TaskEvent::State(TaskState::Cancelling));
        emit(TaskEvent::State(TaskState::Cancelled));
        return finish!(
            TaskState::Cancelled,
            Vec::new(),
            0,
            target.length,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::Cancelled,
                "任务在打开设备后被取消"
            ))
        );
    }

    // `None` is not a bypass: use an empty snapshot so the same three-state
    // comparison records Indeterminate and requires explicit confirmation.
    let expected = config
        .expected_snapshot
        .clone()
        .unwrap_or_else(|| DeviceSnapshot::unknown(&config.device));
    let mut check = compare_identity(&expected, &snapshot);
    if check.verdict == crate::device::IdentityVerdict::Mismatch {
        identity = Some(check.clone());
        emit(TaskEvent::State(TaskState::Failed));
        return finish!(
            TaskState::Failed,
            Vec::new(),
            0,
            target.length,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::DeviceIdentityMismatch,
                format!(
                    "设备身份与创建任务时的快照不一致：{}",
                    check.reasons.join("；")
                )
            ))
        );
    }
    if check.verdict == crate::device::IdentityVerdict::Indeterminate {
        if !confirm_indeterminate(&check) {
            check
                .reasons
                .push("身份不确定未获确认，任务未执行".to_string());
            identity = Some(check.clone());
            emit(TaskEvent::State(TaskState::Failed));
            return finish!(
                TaskState::Failed,
                Vec::new(),
                0,
                target.length,
                0,
                Vec::new(),
                Some(FailureInfo::new(
                    FailureKind::DeviceIdentityIndeterminate,
                    format!(
                        "无法确认设备身份且未获继续确认，任务未执行：{}",
                        check.reasons.join("；")
                    )
                ))
            );
        }
        check
            .reasons
            .push("身份不确定，已获得显式确认，继续执行".to_string());
    }
    identity = Some(check);

    if let Some(expected_partition) = config.partition.as_ref() {
        if let Err(failure) =
            validate_partition_layout(expected_partition, snapshot.device_number, partition_query)
        {
            emit(TaskEvent::State(TaskState::Failed));
            return finish!(
                TaskState::Failed,
                Vec::new(),
                0,
                target.length,
                0,
                Vec::new(),
                Some(failure)
            );
        }
    }

    let device_length = opened.device.length();
    if device_length == 0 {
        emit(TaskEvent::State(TaskState::Failed));
        return finish!(
            TaskState::Failed,
            Vec::new(),
            0,
            0,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::ZeroLength,
                "设备报告的长度为零，拒绝执行"
            ))
        );
    }
    if device_length > i64::MAX as u64 {
        emit(TaskEvent::State(TaskState::Failed));
        return finish!(
            TaskState::Failed,
            Vec::new(),
            0,
            target.length,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::CapacityQuery,
                "设备长度超出支持范围"
            ))
        );
    }

    target = match config.target_for(device_length) {
        Ok(target) => target,
        Err(error) => {
            emit(TaskEvent::State(TaskState::Failed));
            return finish!(
                TaskState::Failed,
                Vec::new(),
                0,
                target.length,
                0,
                Vec::new(),
                Some(FailureInfo::new(
                    FailureKind::InvalidArgument,
                    error.to_string()
                ))
            );
        }
    };
    if target.length == 0 {
        emit(TaskEvent::State(TaskState::Failed));
        return finish!(
            TaskState::Failed,
            Vec::new(),
            0,
            0,
            0,
            Vec::new(),
            Some(FailureInfo::new(
                FailureKind::ZeroLength,
                "目标范围长度为零，拒绝执行"
            ))
        );
    }

    let sector = u64::from(opened.device.sector_size().max(1));
    let desired_buffer = (config.block_size as usize)
        .saturating_add((sector as usize).saturating_mul(2))
        .max(4096);
    let mut buffer = vec![0u8; desired_buffer];
    let mut collection = HashCollection::new(config.algorithms.iter().copied());
    let mut tracker = ProgressTracker::new(start_instant, target.length);
    let mut bytes_read: u64 = 0;
    let mut read_calls: u64 = 0;
    let mut read_errors: Vec<ReadErrorRecord> = Vec::new();
    let mut last_emit = start_instant;
    let read_started = Instant::now();
    let mut cancelling_emitted = false;

    emit(TaskEvent::State(TaskState::Reading));
    emit_progress(emit, &mut tracker, TaskState::Reading, 0, target.length);

    let mut runner = ReadRunner {
        device: opened.device.as_mut(),
        buffer: &mut buffer,
        sector,
        total_bytes: target.length,
        collection: &mut collection,
        bytes_read: &mut bytes_read,
        read_calls: &mut read_calls,
        read_errors: &mut read_errors,
        tracker: &mut tracker,
        cancel,
        emit,
        last_emit: &mut last_emit,
    };

    let mut terminal: Option<(TaskState, FailureInfo)> = None;
    while *runner.bytes_read < target.length {
        if runner.cancelled() {
            (runner.emit)(TaskEvent::State(TaskState::Cancelling));
            cancelling_emitted = true;
            terminal = Some((
                TaskState::Cancelled,
                FailureInfo::new(FailureKind::Cancelled, "用户取消任务"),
            ));
            break;
        }
        let remaining = target.length - *runner.bytes_read;
        let block_len = remaining.min(config.block_size);
        let block_start = target.start_offset + *runner.bytes_read;
        match runner.read_range(block_start, block_len, 0) {
            Ok(()) => {}
            Err(RangeFailure::Cancelled) => {
                if !cancelling_emitted {
                    (runner.emit)(TaskEvent::State(TaskState::Cancelling));
                    cancelling_emitted = true;
                }
                terminal = Some((
                    TaskState::Cancelled,
                    FailureInfo::new(FailureKind::Cancelled, "用户取消任务"),
                ));
                break;
            }
            Err(RangeFailure::Fatal(failure)) => {
                terminal = Some((TaskState::Failed, failure));
                break;
            }
        }
    }

    read_duration_ms = read_started.elapsed().as_millis().min(u64::MAX as u128) as u64;

    if let Some((state, failure)) = terminal {
        if state == TaskState::Cancelled && !cancelling_emitted {
            (runner.emit)(TaskEvent::State(TaskState::Cancelling));
        }
        emit_progress(
            runner.emit,
            runner.tracker,
            state,
            *runner.bytes_read,
            target.length,
        );
        (runner.emit)(TaskEvent::State(state));
        let bytes = *runner.bytes_read;
        let calls = *runner.read_calls;
        drop(runner);
        return finish!(
            state,
            Vec::new(),
            bytes,
            target.length,
            calls,
            read_errors,
            Some(failure)
        );
    }

    if *runner.bytes_read != target.length {
        let failure = FailureInfo::new(
            FailureKind::PrematureEof,
            format!(
                "内部一致性检查失败：目标 {} 字节，实际 {} 字节",
                target.length, *runner.bytes_read
            ),
        );
        emit_progress(
            runner.emit,
            runner.tracker,
            TaskState::Failed,
            *runner.bytes_read,
            target.length,
        );
        (runner.emit)(TaskEvent::State(TaskState::Failed));
        let bytes = *runner.bytes_read;
        let calls = *runner.read_calls;
        drop(runner);
        return finish!(
            TaskState::Failed,
            Vec::new(),
            bytes,
            target.length,
            calls,
            read_errors,
            Some(failure)
        );
    }

    if runner.cancelled() {
        (runner.emit)(TaskEvent::State(TaskState::Cancelling));
        emit_progress(
            runner.emit,
            runner.tracker,
            TaskState::Cancelled,
            *runner.bytes_read,
            target.length,
        );
        (runner.emit)(TaskEvent::State(TaskState::Cancelled));
        let bytes = *runner.bytes_read;
        let calls = *runner.read_calls;
        drop(runner);
        return finish!(
            TaskState::Cancelled,
            Vec::new(),
            bytes,
            target.length,
            calls,
            read_errors,
            Some(FailureInfo::new(FailureKind::Cancelled, "用户取消任务"))
        );
    }

    let bytes = *runner.bytes_read;
    let calls = *runner.read_calls;
    (runner.emit)(TaskEvent::State(TaskState::Finalizing));
    drop(runner);
    let hashes = collection.finalize();
    emit_progress(
        emit,
        &mut tracker,
        TaskState::Completed,
        bytes,
        target.length,
    );
    emit(TaskEvent::State(TaskState::Completed));
    finish!(
        TaskState::Completed,
        hashes,
        bytes,
        target.length,
        calls,
        read_errors,
        None
    )
}

/// Re-read the current partition layout before a partition task starts.
///
/// The task snapshot freezes the user's selection. This check deliberately
/// compares the stable range and raw table/type identifiers, not volume
/// labels, drive letters, partition display names or other metadata that can
/// legitimately change without changing the target bytes.
fn validate_partition_layout(
    expected: &PartitionInfo,
    device_number: u32,
    partition_query: &mut dyn FnMut(u32) -> Result<Vec<PartitionInfo>, CoreError>,
) -> Result<(), FailureInfo> {
    let partitions = partition_query(device_number).map_err(|error| {
        FailureInfo::new(
            FailureKind::PartitionLayoutUnverified,
            format!("无法重新读取分区布局，拒绝开始读取：{error}"),
        )
    })?;
    let Some(actual) = partitions
        .iter()
        .find(|partition| partition.index == expected.index)
    else {
        return Err(FailureInfo::new(
            FailureKind::PartitionLayoutChanged,
            format!(
                "任务创建时的分区 {} 已不存在；请刷新磁盘列表并重新创建任务",
                expected.index
            ),
        ));
    };

    let mut changes = Vec::new();
    let mut unverified = Vec::new();
    if actual.offset_bytes != expected.offset_bytes {
        changes.push(format!(
            "起始偏移由 {} 变为 {}",
            expected.offset_bytes, actual.offset_bytes
        ));
    }
    if actual.length_bytes != expected.length_bytes {
        changes.push(format!(
            "长度由 {} 变为 {}",
            expected.length_bytes, actual.length_bytes
        ));
    }
    match (
        expected.partition_table_style.as_deref(),
        actual.partition_table_style.as_deref(),
    ) {
        (Some(expected_style), Some(actual_style))
            if expected_style.eq_ignore_ascii_case(actual_style) => {}
        (Some(expected_style), Some(actual_style)) => {
            changes.push(format!(
                "分区表类型由「{expected_style}」变为「{actual_style}」"
            ));
        }
        _ => unverified.push("分区表类型"),
    }
    match (
        expected.partition_type_id.as_deref(),
        actual.partition_type_id.as_deref(),
    ) {
        (Some(expected_id), Some(actual_id)) if expected_id.eq_ignore_ascii_case(actual_id) => {}
        (Some(expected_id), Some(actual_id)) => {
            changes.push(format!(
                "分区类型标识由「{expected_id}」变为「{actual_id}」"
            ));
        }
        _ => unverified.push("分区类型标识"),
    }
    if !unverified.is_empty() {
        return Err(FailureInfo::new(
            FailureKind::PartitionLayoutUnverified,
            format!(
                "分区 {} 布局字段不完整，无法确认目标未变化；请刷新磁盘列表并重新创建任务（缺少：{}）",
                expected.index,
                unverified.join("、")
            ),
        ));
    }

    if changes.is_empty() {
        Ok(())
    } else {
        Err(FailureInfo::new(
            FailureKind::PartitionLayoutChanged,
            format!(
                "分区 {} 布局已变化，已拒绝读取；请刷新磁盘列表并重新创建任务（{}）",
                expected.index,
                changes.join("；")
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    use super::*;
    use crate::device::mock::{pattern, FailingOpener, MockBehavior, MockOpener};
    use crate::hashing::hash_bytes;

    fn config(algorithms: Vec<Algorithm>, block_size: u64) -> HashTaskConfig {
        HashTaskConfig::new(DeviceId::new(9), algorithms, block_size)
    }

    fn digest_map(result: &TaskResult) -> BTreeMap<Algorithm, String> {
        result
            .hashes
            .iter()
            .map(|hash| (hash.algorithm, hash.digest_hex.clone()))
            .collect()
    }

    fn expected_map(algorithms: &[Algorithm], data: &[u8]) -> BTreeMap<Algorithm, String> {
        hash_bytes(algorithms, data)
            .into_iter()
            .map(|hash| (hash.algorithm, hash.digest_hex))
            .collect()
    }

    fn run_with_partitions(
        config: &HashTaskConfig,
        opener: &MockOpener,
        partitions: Vec<PartitionInfo>,
        mut confirm: impl FnMut(&IdentityCheckResult) -> bool,
    ) -> (TaskResult, Vec<TaskEvent>) {
        let mut config = config.clone();
        if config.expected_snapshot.is_none() {
            config.expected_snapshot = Some(opener.snapshot());
        }
        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let result = run_hash_task_with_confirmation(
            &config,
            opener,
            &cancel,
            &mut |event| events.push(event),
            &mut confirm,
            &mut |_| Ok(partitions.clone()),
        );
        (result, events)
    }

    fn run(config: &HashTaskConfig, opener: &MockOpener) -> (TaskResult, Vec<TaskEvent>) {
        let partitions = config.partition.iter().cloned().collect();
        run_with_partitions(config, opener, partitions, |_| false)
    }

    #[test]
    fn full_read_multi_algorithm_matches_direct_hash() {
        let data = pattern(3 * 1024 * 1024 + 123, 42);
        let opener = MockOpener::new(data.clone(), 512);
        let config = config(
            vec![Algorithm::Sha256, Algorithm::Sm3, Algorithm::Sha3_512],
            1024 * 1024,
        );
        let (result, events) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Completed);
        assert!(result.has_complete_hashes());
        assert_eq!(result.bytes_read, data.len() as u64);
        assert_eq!(result.total_bytes, data.len() as u64);
        assert_eq!(digest_map(&result), expected_map(&config.algorithms, &data));
        assert!(result.failure.is_none());
        assert!(result.read_errors.is_empty());
        assert_eq!(result.target, TargetRange::whole_device(data.len() as u64));

        let states: Vec<TaskState> = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::State(state) => Some(*state),
                _ => None,
            })
            .collect();
        assert_eq!(
            states,
            vec![
                TaskState::Opening,
                TaskState::Reading,
                TaskState::Finalizing,
                TaskState::Completed
            ]
        );

        let progress: Vec<&HashProgress> = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::Progress(progress) => Some(progress),
                _ => None,
            })
            .collect();
        assert!(!progress.is_empty());
        assert_eq!(progress.first().unwrap().bytes_read, 0);
        assert_eq!(progress.last().unwrap().bytes_read, data.len() as u64);
        for window in progress.windows(2) {
            assert!(window[0].bytes_read <= window[1].bytes_read);
            assert!(window[1].percent <= 1.0);
        }
    }

    #[test]
    fn identity_match_is_recorded() {
        let data = pattern(100_000, 1);
        let opener = MockOpener::new(data, 512);
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(opener.snapshot());
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Completed);
        let identity = result.identity.as_ref().unwrap();
        assert!(identity.is_match());
        assert!(!identity.reasons.is_empty());
    }

    #[test]
    fn identity_mismatch_prevents_reads_and_hashes() {
        let data = pattern(100_000, 1);
        let opener = MockOpener::new(data, 512);
        let mut expected = opener.snapshot();
        expected.model = Some("Different Disk".to_string());
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(expected);
        let (result, _) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Failed);
        assert!(result.hashes.is_empty());
        assert_eq!(result.read_calls, 0);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::DeviceIdentityMismatch
        );
        assert_eq!(
            result.identity.as_ref().unwrap().verdict,
            crate::device::IdentityVerdict::Mismatch
        );
    }

    #[test]
    fn identity_indeterminate_prevents_reads_and_hashes() {
        let data = pattern(100_000, 1);
        let opener = MockOpener::new(data, 512);
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(DeviceSnapshot::unknown(&DeviceId::new(9)));
        let (result, _) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Failed);
        assert!(result.hashes.is_empty());
        assert_eq!(result.read_calls, 0);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::DeviceIdentityIndeterminate
        );
    }

    #[test]
    fn weak_fields_only_are_indeterminate_not_match() {
        let data = pattern(100_000, 1);
        let opener = MockOpener::new(data, 512);
        let mut expected = opener.snapshot();
        expected.serial = None;
        expected.pnp_instance_id = None;
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(expected);
        let (result, _) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(result.read_calls, 0);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::DeviceIdentityIndeterminate
        );
        let identity = result.identity.as_ref().unwrap();
        assert_eq!(
            identity.verdict,
            crate::device::IdentityVerdict::Indeterminate
        );
        assert!(identity.reliable_fields.is_empty());
        assert!(identity
            .reasons
            .iter()
            .any(|reason| reason.contains("弱字段不足以确认设备身份")));
    }

    #[test]
    fn indeterminate_after_confirmation_completes_and_records_decision() {
        let data = pattern(100_000, 1);
        let opener = MockOpener::new(data, 512);
        let mut expected = opener.snapshot();
        expected.serial = None;
        expected.pnp_instance_id = None;
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(expected);
        let (result, _) = run_with_partitions(&config, &opener, Vec::new(), |_| true);

        assert_eq!(result.state, TaskState::Completed);
        assert!(result.read_calls > 0);
        let identity = result.identity.as_ref().unwrap();
        assert_eq!(
            identity.verdict,
            crate::device::IdentityVerdict::Indeterminate
        );
        assert!(identity
            .reasons
            .iter()
            .any(|reason| reason.contains("已获得显式确认")));
    }

    #[test]
    fn absent_snapshot_is_indeterminate_and_cannot_bypass_confirmation() {
        let opener = MockOpener::new(pattern(10_000, 2), 512);
        let config = config(vec![Algorithm::Sha256], 4096);
        assert!(config.expected_snapshot.is_none());
        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let result = run_hash_task(&config, &opener, &cancel, &mut |event| events.push(event));

        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(result.read_calls, 0);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::DeviceIdentityIndeterminate
        );
        assert!(result
            .identity
            .as_ref()
            .unwrap()
            .reasons
            .iter()
            .any(|reason| reason.contains("任务创建时未提供")));
    }

    #[test]
    fn partition_target_hashes_exact_slice() {
        let data = pattern(300_000, 31);
        let opener = MockOpener::new(data.clone(), 512);
        let partition = PartitionInfo {
            index: 2,
            offset_bytes: 10_000,
            length_bytes: 120_007,
            drive_letter: Some('D'),
            label: Some("Data".to_string()),
            file_system: Some("NTFS".to_string()),
            partition_type: Some("GPT 基本数据分区".to_string()),
            partition_table_style: Some("GPT".to_string()),
            partition_type_id: Some("{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}".to_string()),
            encryption: None,
            is_system: false,
            is_boot: false,
        };
        let mut config = config(vec![Algorithm::Sha256, Algorithm::Sm3], 8192);
        config.partition = Some(partition.clone());
        let (result, _) = run(&config, &opener);
        let slice = &data[10_000..10_000 + 120_007];

        assert_eq!(result.state, TaskState::Completed);
        assert_eq!(result.bytes_read, 120_007);
        assert_eq!(result.total_bytes, 120_007);
        assert_eq!(
            result.target,
            TargetRange {
                start_offset: 10_000,
                length: 120_007
            }
        );
        assert_eq!(result.partition.as_ref(), Some(&partition));
        assert_eq!(digest_map(&result), expected_map(&config.algorithms, slice));
    }

    #[test]
    fn invalid_partition_ranges_are_rejected() {
        let opener = MockOpener::new(pattern(100_000, 3), 512);
        for (start, length) in [(95_000u64, 10_000u64), (u64::MAX, 2), (0, 0)] {
            let mut config = config(vec![Algorithm::Sha256], 4096);
            config.partition = Some(PartitionInfo {
                index: 1,
                offset_bytes: start,
                length_bytes: length,
                drive_letter: None,
                label: None,
                file_system: None,
                partition_type: Some("GPT 基本数据分区".to_string()),
                partition_table_style: Some("GPT".to_string()),
                partition_type_id: Some("{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}".to_string()),
                encryption: None,
                is_system: false,
                is_boot: false,
            });
            let (result, _) = run(&config, &opener);
            assert_eq!(result.state, TaskState::Failed);
            assert!(result.hashes.is_empty());
            assert!(result.read_calls == 0);
            assert_eq!(
                result.failure.as_ref().unwrap().kind,
                FailureKind::InvalidArgument
            );
        }
    }

    fn sample_partition(index: u32, offset: u64, length: u64) -> PartitionInfo {
        PartitionInfo {
            index,
            offset_bytes: offset,
            length_bytes: length,
            drive_letter: Some('D'),
            label: Some("Data".to_string()),
            file_system: Some("NTFS".to_string()),
            partition_type: Some("GPT 基本数据分区".to_string()),
            partition_table_style: Some("GPT".to_string()),
            partition_type_id: Some("{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}".to_string()),
            encryption: None,
            is_system: false,
            is_boot: false,
        }
    }

    #[test]
    fn partition_layout_change_is_rejected_before_read() {
        let opener = MockOpener::new(pattern(300_000, 32), 512);
        let expected = sample_partition(2, 10_000, 120_007);
        let mut actual = expected.clone();
        actual.offset_bytes += 512;
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.partition = Some(expected);
        let (result, _) = run_with_partitions(&config, &opener, vec![actual], |_| false);

        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(result.read_calls, 0);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::PartitionLayoutChanged
        );
    }

    #[test]
    fn partition_missing_or_type_change_is_rejected() {
        let opener = MockOpener::new(pattern(300_000, 33), 512);
        let expected = sample_partition(2, 10_000, 120_007);

        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.partition = Some(expected.clone());
        let (missing, _) = run_with_partitions(&config, &opener, Vec::new(), |_| false);
        assert_eq!(
            missing.failure.as_ref().unwrap().kind,
            FailureKind::PartitionLayoutChanged
        );

        let mut changed = expected;
        changed.partition_type_id = Some("{C12A7328-F81F-11D2-BA4B-00A0C93EC93B}".to_string());
        let (changed_result, _) = run_with_partitions(&config, &opener, vec![changed], |_| false);
        assert_eq!(
            changed_result.failure.as_ref().unwrap().kind,
            FailureKind::PartitionLayoutChanged
        );
        assert!(changed_result.read_calls == 0);
    }

    #[test]
    fn partition_layout_query_failure_or_missing_type_is_unverified() {
        let expected = sample_partition(2, 10_000, 120_007);
        let query_failure = validate_partition_layout(&expected, 9, &mut |_| {
            Err(CoreError::PartitionQuery("mock query failure".to_string()))
        })
        .unwrap_err();
        assert_eq!(query_failure.kind, FailureKind::PartitionLayoutUnverified);

        let mut incomplete = expected.clone();
        incomplete.partition_table_style = None;
        incomplete.partition_type_id = None;
        let incomplete_failure =
            validate_partition_layout(&expected, 9, &mut |_| Ok(vec![incomplete.clone()]))
                .unwrap_err();
        assert_eq!(
            incomplete_failure.kind,
            FailureKind::PartitionLayoutUnverified
        );
    }

    #[test]
    fn block_size_not_multiple_of_sector_hashes_exact_device_bytes() {
        let data = pattern(100_037, 7);
        for (sector, block) in [(512u32, 997u64), (4096, 1), (512, 333), (4096, 1000)] {
            let opener = MockOpener::new(data.clone(), sector);
            let config = config(
                vec![Algorithm::Sha256, Algorithm::Sha3_384, Algorithm::Sm3],
                block,
            );
            let (result, _) = run(&config, &opener);
            assert_eq!(
                result.state,
                TaskState::Completed,
                "sector={sector} block={block}"
            );
            assert_eq!(
                result.bytes_read,
                data.len() as u64,
                "sector={sector} block={block}"
            );
            assert_eq!(
                digest_map(&result),
                expected_map(&config.algorithms, &data),
                "sector={sector} block={block}"
            );
        }
    }

    #[test]
    fn short_reads_still_complete() {
        let data = pattern(1_234_567, 99);
        let opener = MockOpener::new(data.clone(), 512).with_behavior(MockBehavior {
            max_read: Some(1000),
            ..Default::default()
        });
        let config = config(vec![Algorithm::Sha512, Algorithm::Sm3], 8192);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Completed);
        assert_eq!(result.bytes_read, data.len() as u64);
        assert_eq!(digest_map(&result), expected_map(&config.algorithms, &data));
        assert!(result.read_errors.iter().any(|error| !error.fatal));
        assert!(result.read_errors.iter().all(|error| !error.fatal));
        assert!(result
            .read_errors
            .iter()
            .all(|error| error.error_class == ReadErrorClass::PartialRead));
    }

    #[test]
    fn transient_error_retries_then_completes() {
        let data = pattern(500_000, 77);
        let fired = Arc::new(AtomicBool::new(false));
        let opener = MockOpener::new(data.clone(), 512).with_behavior(MockBehavior {
            fail_once_at: Some((100_000, fired.clone(), 23, "模拟瞬时错误".to_string())),
            ..Default::default()
        });
        let config = config(vec![Algorithm::Sha256], 64 * 1024);
        let (result, _) = run(&config, &opener);

        assert!(fired.load(Ordering::SeqCst));
        assert_eq!(result.state, TaskState::Completed);
        assert_eq!(digest_map(&result), expected_map(&config.algorithms, &data));
        assert!(result
            .read_errors
            .iter()
            .any(|error| error.retries == 0 && !error.fatal));
    }

    #[test]
    fn split_recovery_completes_with_contiguous_digest() {
        let data = pattern(1_000_000, 88);
        let opener = MockOpener::new(data.clone(), 512).with_behavior(MockBehavior {
            fail_above_len_at: Some((200_000, 4096, 23, "模拟大块读取失败".to_string())),
            ..Default::default()
        });
        let config = config(vec![Algorithm::Sha256, Algorithm::Sm3], 64 * 1024);
        let (result, _) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Completed);
        assert_eq!(digest_map(&result), expected_map(&config.algorithms, &data));
        assert!(result.read_errors.iter().any(|error| error.split.is_some()));
    }

    #[test]
    fn permanent_io_error_fails_without_digests() {
        let data = pattern(1_048_576, 3);
        let opener = MockOpener::new(data, 512).with_behavior(MockBehavior {
            fail_at: Some((100_000, 23, "模拟 CRC 错误".to_string())),
            ..Default::default()
        });
        let config = config(vec![Algorithm::Sha256], 8192);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Failed);
        assert!(result.hashes.is_empty());
        let failure = result.failure.as_ref().unwrap();
        assert_eq!(failure.kind, FailureKind::ReadFailed);
        assert_eq!(failure.win32_code, Some(23));
        assert!(result.read_errors.iter().any(|error| error.fatal));
        assert!(result
            .read_errors
            .iter()
            .any(|error| error.error_class == ReadErrorClass::TransientIo));
    }

    #[test]
    fn disconnect_is_classified_and_not_retried() {
        let data = pattern(400_000, 4);
        let opener = MockOpener::new(data, 4096).with_behavior(MockBehavior {
            disconnect_at: Some(200_000),
            ..Default::default()
        });
        let config = config(vec![Algorithm::Sm3], 64 * 1024);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Failed);
        assert!(result.hashes.is_empty());
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::DeviceDisconnected
        );
        assert!(result
            .read_errors
            .iter()
            .any(|error| error.error_class == ReadErrorClass::Disconnected));
    }

    #[test]
    fn premature_eof_fails_without_digests() {
        let data = pattern(100_000, 1);
        let opener = MockOpener::new(data, 512).with_length_override(200_000);
        let config = config(vec![Algorithm::Sha256], 8192);
        let (result, _) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Failed);
        assert!(result.hashes.is_empty());
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::PrematureEof
        );
        assert_eq!(result.bytes_read, 100_000);
        assert_eq!(result.total_bytes, 200_000);
        assert!(result.read_errors.iter().any(|error| error.fatal));
    }

    #[test]
    fn cancel_before_start() {
        let opener = MockOpener::new(pattern(10_000, 5), 512);
        let cancel = AtomicBool::new(true);
        let config = config(vec![Algorithm::Sha256], 4096);
        let mut events = Vec::new();
        let result = run_hash_task(&config, &opener, &cancel, &mut |event| events.push(event));
        assert_eq!(result.state, TaskState::Cancelled);
        assert_eq!(result.bytes_read, 0);
        assert!(result.hashes.is_empty());
        assert!(events.is_empty());
    }

    #[test]
    fn cancel_mid_task_emits_cancelling_and_no_digests() {
        let data = pattern(4 * 1024 * 1024, 6);
        let cancel = Arc::new(AtomicBool::new(false));
        let opener = MockOpener::new(data, 512).with_behavior(MockBehavior {
            cancel_at: Some((1024 * 1024, cancel.clone())),
            ..Default::default()
        });
        let mut config = config(vec![Algorithm::Sha256, Algorithm::Sha512], 64 * 1024);
        config.expected_snapshot = Some(opener.snapshot());
        let mut events = Vec::new();
        let result = run_hash_task(&config, &opener, &cancel, &mut |event| events.push(event));

        assert_eq!(result.state, TaskState::Cancelled);
        assert!(result.hashes.is_empty());
        assert_eq!(result.bytes_read, 1024 * 1024);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::Cancelled
        );
        let states: Vec<TaskState> = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::State(state) => Some(*state),
                _ => None,
            })
            .collect();
        assert!(states.contains(&TaskState::Cancelling));
        assert_eq!(states.last(), Some(&TaskState::Cancelled));
    }

    #[test]
    fn cancellation_during_retry_stops_without_digest() {
        let data = pattern(500_000, 9);
        let cancel = Arc::new(AtomicBool::new(false));
        let opener = MockOpener::new(data, 512).with_behavior(MockBehavior {
            fail_at: Some((100_000, 23, "模拟错误并请求取消".to_string())),
            cancel_on_error: Some(cancel.clone()),
            ..Default::default()
        });
        let mut config = config(vec![Algorithm::Sha256], 64 * 1024);
        config.expected_snapshot = Some(opener.snapshot());
        let mut events = Vec::new();
        let result = run_hash_task(&config, &opener, &cancel, &mut |event| events.push(event));
        assert_eq!(result.state, TaskState::Cancelled);
        assert!(result.hashes.is_empty());
        let states: Vec<TaskState> = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::State(state) => Some(*state),
                _ => None,
            })
            .collect();
        assert!(states.contains(&TaskState::Cancelling));
        assert_eq!(states.last(), Some(&TaskState::Cancelled));
    }

    #[test]
    fn zero_algorithms_is_invalid() {
        let opener = MockOpener::new(pattern(1000, 1), 512);
        let config = config(Vec::new(), 4096);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::InvalidArgument
        );
        assert_eq!(result.read_calls, 0);
    }

    #[test]
    fn invalid_block_sizes_are_rejected() {
        let opener = MockOpener::new(pattern(1000, 1), 512);
        for block in [0u64, MAX_BLOCK_SIZE_BYTES + 1] {
            let config = config(vec![Algorithm::Sm3], block);
            let (result, _) = run(&config, &opener);
            assert_eq!(result.state, TaskState::Failed);
            assert_eq!(
                result.failure.as_ref().unwrap().kind,
                FailureKind::InvalidArgument
            );
        }
    }

    #[test]
    fn open_failure_is_reported() {
        let opener = FailingOpener::default();
        let cancel = AtomicBool::new(false);
        let config = config(vec![Algorithm::Sha256], 4096);
        let mut events = Vec::new();
        let result = run_hash_task(&config, &opener, &cancel, &mut |event| events.push(event));
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::DeviceOpen
        );
        assert!(result.hashes.is_empty());
    }

    #[test]
    fn device_shorter_than_block_completes_without_padding() {
        let data = pattern(5000, 9);
        let opener = MockOpener::new(data.clone(), 512);
        let config = config(vec![Algorithm::Sha256, Algorithm::Sm3], 8192);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Completed);
        assert_eq!(result.bytes_read, 5000);
        assert_eq!(digest_map(&result), expected_map(&config.algorithms, &data));
    }

    #[test]
    fn huge_capacity_does_not_overflow() {
        let five_tib = 5 * 1024_u64.pow(4);
        let opener = MockOpener::new(pattern(64 * 1024, 8), 512).with_length_override(five_tib);
        let config = config(vec![Algorithm::Sha256], 1024 * 1024);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.total_bytes, five_tib);
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::PrematureEof
        );
        assert!(result.bytes_read < five_tib);
    }

    #[test]
    fn progress_is_monotonic_and_bounded() {
        let data = pattern(2 * 1024 * 1024, 10);
        let opener = MockOpener::new(data.clone(), 512);
        let config = config(vec![Algorithm::Sha512, Algorithm::Sha3_256], 256 * 1024);
        let (_, events) = run(&config, &opener);
        let mut last = 0u64;
        for event in &events {
            if let TaskEvent::Progress(progress) = event {
                assert!(progress.bytes_read >= last);
                last = progress.bytes_read;
                assert!(progress.bytes_read <= progress.total_bytes);
                assert!((0.0..=1.0).contains(&progress.percent));
                assert!(progress.elapsed_seconds >= 0.0);
            }
        }
        assert_eq!(last, data.len() as u64);
    }

    #[test]
    fn task_result_serializes_with_1_1_fields() {
        let opener = MockOpener::new(pattern(10_000, 11), 512);
        let config = config(vec![Algorithm::Sha256], 4096);
        let (result, _) = run(&config, &opener);
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"state\":\"completed\""));
        assert!(json.contains("\"SHA-256\""));
        assert!(json.contains("\"target\""));
        let parsed: TaskResult = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.bytes_read, result.bytes_read);
        assert_eq!(parsed.hashes.len(), 1);
    }

    #[test]
    fn missing_serial_with_matching_pnp_is_match() {
        let data = pattern(100_000, 21);
        let opener = MockOpener::new(data, 512);
        let mut expected = opener.snapshot();
        expected.serial = None;
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(expected);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Completed);
        let identity = result.identity.as_ref().unwrap();
        assert_eq!(identity.verdict, crate::device::IdentityVerdict::Match);
        assert!(identity
            .reliable_fields
            .iter()
            .any(|field| field.contains("PnP")));
        assert!(identity
            .reasons
            .iter()
            .any(|reason| reason.contains("序列号不可用")));
    }

    #[test]
    fn serial_mismatch_is_a_mismatch() {
        let data = pattern(100_000, 22);
        let opener = MockOpener::new(data, 512);
        let mut expected = opener.snapshot();
        expected.serial = Some("DIFFERENT-SERIAL".to_string());
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(expected);
        let (result, _) = run(&config, &opener);
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(
            result.failure.as_ref().unwrap().kind,
            FailureKind::DeviceIdentityMismatch
        );
    }

    struct DropDevice {
        data: Vec<u8>,
        drops: Arc<std::sync::atomic::AtomicUsize>,
        cancel: Arc<AtomicBool>,
    }

    impl BlockDevice for DropDevice {
        fn length(&self) -> u64 {
            self.data.len() as u64
        }

        fn sector_size(&self) -> u32 {
            512
        }

        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, DeviceError> {
            self.cancel.store(true, Ordering::SeqCst);
            let start = offset as usize;
            if start >= self.data.len() {
                return Ok(0);
            }
            let take = (self.data.len() - start).min(buf.len());
            buf[..take].copy_from_slice(&self.data[start..start + take]);
            Ok(take)
        }
    }

    impl Drop for DropDevice {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct DropOpener {
        snapshot: DeviceSnapshot,
        data: Vec<u8>,
        drops: Arc<std::sync::atomic::AtomicUsize>,
        cancel: Arc<AtomicBool>,
    }

    impl DeviceOpener for DropOpener {
        fn open(&self, _id: &DeviceId) -> Result<crate::device::OpenedDevice, DeviceError> {
            Ok(crate::device::OpenedDevice {
                device: Box::new(DropDevice {
                    data: self.data.clone(),
                    drops: self.drops.clone(),
                    cancel: self.cancel.clone(),
                }),
                snapshot: self.snapshot.clone(),
            })
        }
    }

    #[test]
    fn cancelled_task_drops_open_handle_before_returning() {
        let opener = MockOpener::new(pattern(1000, 1), 512);
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let opener = DropOpener {
            snapshot: opener.snapshot(),
            data: pattern(100_000, 23),
            drops: drops.clone(),
            cancel: cancel.clone(),
        };
        let mut config = config(vec![Algorithm::Sha256], 8192);
        config.expected_snapshot = Some(opener.snapshot.clone());
        let mut events = Vec::new();
        let result = run_hash_task(&config, &opener, &cancel, &mut |event| events.push(event));
        assert_eq!(result.state, TaskState::Cancelled);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(events
            .iter()
            .any(|event| matches!(event, TaskEvent::State(TaskState::Cancelled))));
    }
}
