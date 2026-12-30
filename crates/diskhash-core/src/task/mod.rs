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
/// Hard safety ceiling for recursive splitting. The real lower bound is
/// [`HashTaskConfig::min_read_unit`], which stops the chain as soon as a range
/// is no longer larger than the configured granularity; this only keeps a
/// pathological configuration from recursing without end.
pub const MAX_SPLIT_DEPTH: u32 = 32;
const RETRY_DELAY: Duration = Duration::from_millis(5);

/// Default smallest range the recovery chain will attempt to read.
pub const DEFAULT_MIN_READ_UNIT: u64 = 32 * 1024;
/// Finer granularity offered by the GUI / CLI.
pub const FINE_MIN_READ_UNIT: u64 = 4 * 1024;
/// Upper bound accepted for a configured minimum read unit.
pub const MAX_MIN_READ_UNIT: u64 = 64 * 1024 * 1024;
/// Fixed zero buffer reused for every fill, so a bad region never allocates.
const ZERO_BUFFER_SIZE: usize = 64 * 1024;
/// Cap on retained detailed read-error records. The final unreadable ranges
/// are always kept in full; only the per-attempt log is bounded.
pub const MAX_READ_ERROR_RECORDS: usize = 4096;

/// Win32 codes that may be replaced by zero fill once the recovery chain is
/// exhausted. Only verified media read faults belong here: a device that
/// disappeared, a denied handle or an unknown code is not a bad sector.
pub const ZERO_FILLABLE_WIN32_CODES: [u32; 3] = [
    23, // ERROR_CRC
    27, // ERROR_SECTOR_NOT_FOUND
    30, // ERROR_READ_FAULT
];

/// `true` when a failed read with this Win32 code may be zero-filled.
pub fn is_zero_fillable(code: u32) -> bool {
    ZERO_FILLABLE_WIN32_CODES.contains(&code)
}

/// What the runner did after a read attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadErrorAction {
    Retry,
    Split,
    ZeroFill,
    #[default]
    Abort,
}

impl ReadErrorAction {
    pub fn label_zh(self) -> &'static str {
        match self {
            ReadErrorAction::Retry => "重试",
            ReadErrorAction::Split => "拆分",
            ReadErrorAction::ZeroFill => "零填充",
            ReadErrorAction::Abort => "终止",
        }
    }
}

/// How the runner treats a range that stays unreadable after retries and
/// splitting have been exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadErrorPolicy {
    /// v1.1 behaviour: the task fails and no complete digest is produced.
    #[default]
    Strict,
    /// Record the unreadable range, feed an equal number of `0x00` bytes to
    /// every hasher and keep reading the rest of the target.
    #[serde(alias = "zero_fill_continue")]
    ZeroFillAndContinue,
}

impl ReadErrorPolicy {
    pub const ALL: [ReadErrorPolicy; 2] = [
        ReadErrorPolicy::Strict,
        ReadErrorPolicy::ZeroFillAndContinue,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ReadErrorPolicy::Strict => "strict",
            ReadErrorPolicy::ZeroFillAndContinue => "zero_fill_and_continue",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            ReadErrorPolicy::Strict => "严格模式",
            ReadErrorPolicy::ZeroFillAndContinue => "零填充容错模式",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let normalized: String = value
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| *c != '-' && *c != '_' && *c != ' ')
            .collect();
        match normalized.as_str() {
            "strict" => Some(ReadErrorPolicy::Strict),
            "zerofill" | "zerofillcontinue" | "zerofillandcontinue" => {
                Some(ReadErrorPolicy::ZeroFillAndContinue)
            }
            _ => None,
        }
    }
}

/// A range that stayed unreadable after the whole recovery chain. Recorded
/// once per range, never per failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadableRange {
    /// Absolute device offset of the range.
    pub offset: u64,
    pub length: u64,
    pub win32_code: u32,
    /// Retries performed on the final (smallest) range.
    pub retry_count: u32,
    /// Split depth at which the range was finally given up on.
    pub split_depth: u32,
    /// Byte value fed to the hashers in place of the unreadable data.
    pub fill_byte: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Pending,
    Opening,
    Reading,
    Finalizing,
    Cancelling,
    Completed,
    /// The whole target was processed, but at least one range was replaced by
    /// zero fill. Never presented as a plain success.
    CompletedWithZeroFill,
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
            TaskState::CompletedWithZeroFill => "完成（含零填充）",
            TaskState::Failed => "失败",
            TaskState::Cancelled => "已取消",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed
                | TaskState::CompletedWithZeroFill
                | TaskState::Failed
                | TaskState::Cancelled
        )
    }

    pub fn is_running(self) -> bool {
        matches!(
            self,
            TaskState::Opening | TaskState::Reading | TaskState::Finalizing | TaskState::Cancelling
        )
    }

    /// `true` when the task produced a complete digest over the whole target,
    /// regardless of whether any range was zero-filled.
    pub fn is_completed(self) -> bool {
        matches!(
            self,
            TaskState::Completed | TaskState::CompletedWithZeroFill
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
    /// How a range that stays unreadable after the recovery chain is treated.
    pub read_error_policy: ReadErrorPolicy,
    /// Smallest range the recovery chain will still try to read. Raised to the
    /// device logical sector size when that is larger.
    pub min_read_unit: u64,
}

impl HashTaskConfig {
    pub fn new(device: DeviceId, algorithms: Vec<Algorithm>, block_size: u64) -> Self {
        HashTaskConfig {
            device,
            algorithms,
            block_size,
            expected_snapshot: None,
            partition: None,
            read_error_policy: ReadErrorPolicy::Strict,
            min_read_unit: DEFAULT_MIN_READ_UNIT,
        }
    }

    pub fn with_policy(mut self, policy: ReadErrorPolicy) -> Self {
        self.read_error_policy = policy;
        self
    }

    pub fn with_min_read_unit(mut self, min_read_unit: u64) -> Self {
        self.min_read_unit = min_read_unit;
        self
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
    /// A media read fault (CRC, sector not found, read fault).
    MediaFault,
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
            ReadErrorClass::MediaFault => "介质读取错误",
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
    /// What the runner did with this failed attempt.
    #[serde(default)]
    pub action: ReadErrorAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashProgress {
    pub state: TaskState,
    /// Bytes actually returned by the device.
    pub bytes_read: u64,
    /// Bytes replaced by zero fill so far.
    #[serde(default)]
    pub bytes_zero_filled: u64,
    /// `bytes_read + bytes_zero_filled`: what has been fed to the hashers.
    #[serde(default)]
    pub bytes_processed: u64,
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
    /// A range was finally given up on and (optionally) zero-filled.
    UnreadableRange(UnreadableRange),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResult {
    pub task_id: String,
    pub state: TaskState,
    pub device: DeviceSnapshot,
    pub hashes: Vec<HashResult>,
    /// Bytes actually returned by the device.
    pub bytes_read: u64,
    /// Bytes replaced by zero fill.
    #[serde(default)]
    pub bytes_zero_filled: u64,
    pub total_bytes: u64,
    pub block_size: u64,
    pub read_calls: u64,
    pub read_errors: Vec<ReadErrorRecord>,
    /// Detailed per-attempt records dropped once `MAX_READ_ERROR_RECORDS` was
    /// reached. The unreadable ranges are never truncated.
    #[serde(default)]
    pub read_errors_omitted: u64,
    /// Final unreadable ranges, merged when contiguous with the same code.
    #[serde(default)]
    pub unreadable_ranges: Vec<UnreadableRange>,
    #[serde(default)]
    pub read_error_policy: ReadErrorPolicy,
    #[serde(default)]
    pub min_read_unit: u64,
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
        self.state.is_completed()
            && !self.hashes.is_empty()
            && self.hashes.iter().all(|hash| hash.complete)
    }

    /// Bytes fed to the hashers: real device data plus zero-filled ranges.
    pub fn bytes_processed(&self) -> u64 {
        self.bytes_read.saturating_add(self.bytes_zero_filled)
    }

    /// `true` when at least one range was replaced by zero fill.
    pub fn has_zero_fill(&self) -> bool {
        self.bytes_zero_filled > 0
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

    /// Progress over the whole target: zero-filled bytes count as processed.
    pub fn percent(&self) -> f64 {
        fraction(self.bytes_processed(), self.total_bytes)
    }

    /// Share of the target that really came from the device.
    pub fn device_percent(&self) -> f64 {
        fraction(self.bytes_read, self.total_bytes)
    }
}

fn emit_progress(
    emit: &mut dyn FnMut(TaskEvent),
    tracker: &mut ProgressTracker,
    state: TaskState,
    bytes_read: u64,
    bytes_zero_filled: u64,
    total_bytes: u64,
) {
    let processed = bytes_read.saturating_add(bytes_zero_filled);
    let sample = tracker.sample(Instant::now(), processed);
    emit(TaskEvent::Progress(HashProgress {
        state,
        bytes_read,
        bytes_zero_filled,
        bytes_processed: processed,
        total_bytes,
        percent: fraction(processed, total_bytes),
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
        // Media read faults: the region may still be recoverable by retrying
        // or by isolating a smaller range, so they are split like transient
        // I/O errors instead of aborting the task immediately.
        23 | 27 | 30 => ReadErrorClass::MediaFault,
        1 | 22 | 1117 => ReadErrorClass::TransientIo,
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
        ReadErrorClass::MediaFault
            | ReadErrorClass::TransientIo
            | ReadErrorClass::Timeout
            | ReadErrorClass::Driver
    )
}

enum RangeFailure {
    Cancelled,
    Fatal(FailureInfo),
}

/// Running counters of one read/hash pass.
struct ReadStats {
    /// Bytes actually returned by the device.
    bytes_read: u64,
    /// Bytes replaced by zero fill.
    bytes_zero_filled: u64,
    read_calls: u64,
}

impl ReadStats {
    /// Bytes fed to the hashers so far.
    fn processed(&self) -> u64 {
        self.bytes_read.saturating_add(self.bytes_zero_filled)
    }
}

struct ReadRunner<'a> {
    device: &'a mut dyn BlockDevice,
    buffer: &'a mut [u8],
    /// Fixed zero source reused for every fill; never sized after a range.
    zeros: &'a [u8],
    sector: u64,
    /// Smallest range the recovery chain will still attempt to read.
    min_unit: u64,
    total_bytes: u64,
    policy: ReadErrorPolicy,
    collection: &'a mut HashCollection,
    stats: &'a mut ReadStats,
    read_errors: &'a mut Vec<ReadErrorRecord>,
    read_errors_omitted: &'a mut u64,
    unreadable_ranges: &'a mut Vec<UnreadableRange>,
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
            || self.stats.processed() >= self.total_bytes
        {
            emit_progress(
                self.emit,
                self.tracker,
                TaskState::Reading,
                self.stats.bytes_read,
                self.stats.bytes_zero_filled,
                self.total_bytes,
            );
            *self.last_emit = now;
        }
    }

    fn push_error(&mut self, record: ReadErrorRecord) {
        (self.emit)(TaskEvent::ReadError(record.clone()));
        if self.read_errors.len() < MAX_READ_ERROR_RECORDS {
            self.read_errors.push(record);
        } else {
            *self.read_errors_omitted += 1;
        }
    }

    /// Record a finally unreadable range. Contiguous ranges that failed the
    /// same way are merged so the report stays readable; the merged length is
    /// exactly the sum of the parts.
    fn push_unreadable(&mut self, range: UnreadableRange) {
        (self.emit)(TaskEvent::UnreadableRange(range));
        if let Some(last) = self.unreadable_ranges.last_mut() {
            if last.offset.saturating_add(last.length) == range.offset
                && last.win32_code == range.win32_code
                && last.fill_byte == range.fill_byte
            {
                last.length = last.length.saturating_add(range.length);
                last.retry_count = last.retry_count.max(range.retry_count);
                last.split_depth = last.split_depth.max(range.split_depth);
                return;
            }
        }
        self.unreadable_ranges.push(range);
    }

    /// Feed zero bytes to every hasher until `len` is consumed or the task is
    /// cancelled. Returns how many bytes were really committed, so a cancelled
    /// fill keeps its true prefix instead of claiming the whole range.
    fn feed_zeros(&mut self, len: u64) -> Result<u64, RangeFailure> {
        let mut committed = 0u64;
        while committed < len {
            if self.cancelled() {
                return Ok(committed);
            }
            let count = (len - committed).min(self.zeros.len() as u64) as usize;
            self.collection.update(&self.zeros[..count]);
            self.stats.bytes_zero_filled = self
                .stats
                .bytes_zero_filled
                .checked_add(count as u64)
                .ok_or_else(|| {
                RangeFailure::Fatal(FailureInfo::new(
                    FailureKind::Internal,
                    "零填充字节计数溢出",
                ))
            })?;
            committed += count as u64;
        }
        Ok(committed)
    }

    /// A failed read may only be replaced by zero fill when the policy allows
    /// it and the error is a verified media read fault. A vanished device, a
    /// denied handle, an unknown code or a cancellation is never a bad sector.
    fn zero_fill_allowed(&self, error: &DeviceError) -> Option<u32> {
        if self.policy != ReadErrorPolicy::ZeroFillAndContinue {
            return None;
        }
        match error {
            DeviceError::ReadFailed { code, .. } if is_zero_fillable(*code) => Some(*code),
            _ => None,
        }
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
            self.stats.read_calls += 1;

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
                        action: ReadErrorAction::Abort,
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
                        action: ReadErrorAction::Abort,
                    };
                    self.push_error(record);
                    let end = current_start.saturating_add(remaining);
                    return Err(RangeFailure::Fatal(FailureInfo::new(
                        FailureKind::PrematureEof,
                        format!(
                            "提前结束：目标结束偏移 {end}，仅成功读取 {} 字节",
                            self.stats.processed()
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
                            action: ReadErrorAction::Abort,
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
                    self.stats.bytes_read = self
                        .stats
                        .bytes_read
                        .checked_add(take as u64)
                        .ok_or_else(|| {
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
                            action: ReadErrorAction::Retry,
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
                        && remaining > self.min_unit;
                    let fillable_code = if will_retry || can_split {
                        None
                    } else {
                        self.zero_fill_allowed(&error)
                    };
                    let action = if will_retry {
                        ReadErrorAction::Retry
                    } else if can_split {
                        ReadErrorAction::Split
                    } else if fillable_code.is_some() {
                        ReadErrorAction::ZeroFill
                    } else {
                        ReadErrorAction::Abort
                    };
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
                        fatal: action == ReadErrorAction::Abort,
                        error_class: class,
                        split,
                        action,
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
                        // Low offsets first, so the hasher input keeps the
                        // original offset order across the split.
                        self.read_range(current_start, left, depth + 1)?;
                        self.read_range(current_start + left, remaining - left, depth + 1)?;
                        return Ok(());
                    }

                    if let Some(code) = fillable_code {
                        // Commit the replacement bytes first, then record and
                        // announce exactly what was committed: a cancelled fill
                        // must not claim a range that never reached the hashers.
                        let committed = self.feed_zeros(remaining)?;
                        if committed > 0 {
                            self.push_unreadable(UnreadableRange {
                                offset: current_start,
                                length: committed,
                                win32_code: code,
                                retry_count: attempt,
                                split_depth: depth,
                                fill_byte: 0,
                            });
                        }
                        self.maybe_emit_progress(false);
                        if committed < remaining {
                            return Err(RangeFailure::Cancelled);
                        }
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
                bytes_zero_filled: 0,
                total_bytes: $total,
                block_size: config.block_size,
                read_calls: $calls,
                read_errors: $errors,
                read_errors_omitted: 0,
                unreadable_ranges: Vec::new(),
                read_error_policy: config.read_error_policy,
                min_read_unit: config.min_read_unit,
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
    if config.min_read_unit == 0 || config.min_read_unit > MAX_MIN_READ_UNIT {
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
                    "最小读取粒度 {} 字节无效（允许范围 1..={} 字节）",
                    config.min_read_unit, MAX_MIN_READ_UNIT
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
    // The recovery chain never splits below the larger of the configured
    // granularity and the device logical sector size.
    let min_unit = config.min_read_unit.max(sector);
    let desired_buffer = (config.block_size as usize)
        .saturating_add((sector as usize).saturating_mul(2))
        .max(4096);
    let mut buffer = vec![0u8; desired_buffer];
    let zeros = vec![0u8; ZERO_BUFFER_SIZE];
    let mut collection = HashCollection::new(config.algorithms.iter().copied());
    let mut tracker = ProgressTracker::new(start_instant, target.length);
    let mut stats = ReadStats {
        bytes_read: 0,
        bytes_zero_filled: 0,
        read_calls: 0,
    };
    let mut read_errors: Vec<ReadErrorRecord> = Vec::new();
    let mut read_errors_omitted: u64 = 0;
    let mut unreadable_ranges: Vec<UnreadableRange> = Vec::new();
    let mut last_emit = start_instant;
    let read_started = Instant::now();
    let mut cancelling_emitted = false;

    macro_rules! finish_pass {
        ($state:expr, $hashes:expr, $failure:expr) => {
            TaskResult {
                task_id: task_id.clone(),
                state: $state,
                device: snapshot.clone(),
                hashes: $hashes,
                bytes_read: stats.bytes_read,
                bytes_zero_filled: stats.bytes_zero_filled,
                total_bytes: target.length,
                block_size: config.block_size,
                read_calls: stats.read_calls,
                read_errors,
                read_errors_omitted,
                unreadable_ranges,
                read_error_policy: config.read_error_policy,
                min_read_unit: min_unit,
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

    emit(TaskEvent::State(TaskState::Reading));
    emit_progress(emit, &mut tracker, TaskState::Reading, 0, 0, target.length);

    let mut runner = ReadRunner {
        device: opened.device.as_mut(),
        buffer: &mut buffer,
        zeros: &zeros,
        sector,
        min_unit,
        total_bytes: target.length,
        policy: config.read_error_policy,
        collection: &mut collection,
        stats: &mut stats,
        read_errors: &mut read_errors,
        read_errors_omitted: &mut read_errors_omitted,
        unreadable_ranges: &mut unreadable_ranges,
        tracker: &mut tracker,
        cancel,
        emit,
        last_emit: &mut last_emit,
    };

    let mut terminal: Option<(TaskState, FailureInfo)> = None;
    while runner.stats.processed() < target.length {
        if runner.cancelled() {
            (runner.emit)(TaskEvent::State(TaskState::Cancelling));
            cancelling_emitted = true;
            terminal = Some((
                TaskState::Cancelled,
                FailureInfo::new(FailureKind::Cancelled, "用户取消任务"),
            ));
            break;
        }
        let processed = runner.stats.processed();
        let remaining = target.length - processed;
        let block_len = remaining.min(config.block_size);
        let block_start = target.start_offset + processed;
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
            runner.stats.bytes_read,
            runner.stats.bytes_zero_filled,
            target.length,
        );
        (runner.emit)(TaskEvent::State(state));
        drop(runner);
        return finish_pass!(state, Vec::new(), Some(failure));
    }

    if runner.stats.processed() != target.length {
        let failure = FailureInfo::new(
            FailureKind::PrematureEof,
            format!(
                "内部一致性检查失败：目标 {} 字节，已处理 {} 字节",
                target.length,
                runner.stats.processed()
            ),
        );
        emit_progress(
            runner.emit,
            runner.tracker,
            TaskState::Failed,
            runner.stats.bytes_read,
            runner.stats.bytes_zero_filled,
            target.length,
        );
        (runner.emit)(TaskEvent::State(TaskState::Failed));
        drop(runner);
        return finish_pass!(TaskState::Failed, Vec::new(), Some(failure));
    }

    if runner.cancelled() {
        (runner.emit)(TaskEvent::State(TaskState::Cancelling));
        emit_progress(
            runner.emit,
            runner.tracker,
            TaskState::Cancelled,
            runner.stats.bytes_read,
            runner.stats.bytes_zero_filled,
            target.length,
        );
        (runner.emit)(TaskEvent::State(TaskState::Cancelled));
        drop(runner);
        return finish_pass!(
            TaskState::Cancelled,
            Vec::new(),
            Some(FailureInfo::new(FailureKind::Cancelled, "用户取消任务"))
        );
    }

    let final_state = if runner.stats.bytes_zero_filled > 0 {
        TaskState::CompletedWithZeroFill
    } else {
        TaskState::Completed
    };
    (runner.emit)(TaskEvent::State(TaskState::Finalizing));
    emit_progress(
        runner.emit,
        runner.tracker,
        final_state,
        runner.stats.bytes_read,
        runner.stats.bytes_zero_filled,
        target.length,
    );
    drop(runner);
    let hashes = collection.finalize();
    emit(TaskEvent::State(final_state));
    finish_pass!(final_state, hashes, None)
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
        // The default 32 KiB floor cannot isolate a read that still fails at
        // 32 KiB, so this only recovers with the fine granularity.
        let config = config(vec![Algorithm::Sha256, Algorithm::Sm3], 64 * 1024)
            .with_min_read_unit(FINE_MIN_READ_UNIT);
        let (result, _) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Completed);
        assert_eq!(digest_map(&result), expected_map(&config.algorithms, &data));
        assert!(result.read_errors.iter().any(|error| error.split.is_some()));
    }

    #[test]
    fn default_granularity_stops_at_the_32_kib_floor() {
        let data = pattern(1_000_000, 88);
        let opener = MockOpener::new(data.clone(), 512).with_behavior(MockBehavior {
            fail_above_len_at: Some((200_000, 4096, 23, "模拟大块读取失败".to_string())),
            ..Default::default()
        });
        let config = config(vec![Algorithm::Sha256], 64 * 1024);
        let (result, _) = run(&config, &opener);

        assert_eq!(result.state, TaskState::Failed);
        assert!(result.hashes.is_empty());
        assert_eq!(result.min_read_unit, DEFAULT_MIN_READ_UNIT);
        // The last attempt is exactly the 32 KiB floor, never smaller.
        let last = result.read_errors.last().unwrap();
        assert_eq!(last.requested_bytes, DEFAULT_MIN_READ_UNIT);
        assert_eq!(last.action, ReadErrorAction::Abort);
        assert!(result.unreadable_ranges.is_empty());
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
            .any(|error| error.error_class == ReadErrorClass::MediaFault));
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
    fn task_result_serializes_with_1_2_fields() {
        let opener = MockOpener::new(pattern(10_000, 11), 512);
        let config = config(vec![Algorithm::Sha256], 4096);
        let (result, _) = run(&config, &opener);
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"state\":\"completed\""));
        assert!(json.contains("\"SHA-256\""));
        assert!(json.contains("\"target\""));
        assert!(json.contains("\"bytes_zero_filled\":0"));
        assert!(json.contains("\"read_error_policy\":\"strict\""));
        assert!(json.contains("\"min_read_unit\":32768"));
        let parsed: TaskResult = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.bytes_read, result.bytes_read);
        assert_eq!(parsed.hashes.len(), 1);
    }

    #[test]
    fn v1_1_task_result_json_still_deserializes() {
        let opener = MockOpener::new(pattern(10_000, 11), 512);
        let config = config(vec![Algorithm::Sha256], 4096);
        let (result, _) = run(&config, &opener);
        let mut value = serde_json::to_value(&result).unwrap();
        let object = value.as_object_mut().unwrap();
        for key in [
            "bytes_zero_filled",
            "read_errors_omitted",
            "unreadable_ranges",
            "read_error_policy",
            "min_read_unit",
        ] {
            object.remove(key);
        }
        let parsed: TaskResult = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.state, TaskState::Completed);
        assert_eq!(parsed.bytes_zero_filled, 0);
        assert_eq!(parsed.read_errors_omitted, 0);
        assert_eq!(parsed.read_error_policy, ReadErrorPolicy::Strict);
        assert_eq!(parsed.min_read_unit, 0);
        assert!(parsed.unreadable_ranges.is_empty());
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

    // ---- v1.2.0 zero-fill fault tolerance -------------------------------

    const MIB: u64 = 1024 * 1024;
    const KIB: u64 = 1024;

    fn bad_sector_opener(len: usize, ranges: Vec<(u64, u64, u32)>) -> MockOpener {
        MockOpener::new(pattern(len, 1234), 512).with_behavior(MockBehavior {
            bad_ranges: ranges,
            ..Default::default()
        })
    }

    fn synthetic(data: &[u8], ranges: &[(u64, u64)]) -> Vec<u8> {
        let mut out = data.to_vec();
        for (offset, length) in ranges {
            out[*offset as usize..(*offset + *length) as usize].fill(0);
        }
        out
    }

    fn synthetic_from_result(data: &[u8], result: &TaskResult) -> Vec<u8> {
        let ranges: Vec<(u64, u64)> = result
            .unreadable_ranges
            .iter()
            .map(|range| (range.offset, range.length))
            .collect();
        synthetic(data, &ranges)
    }

    /// A. No error at all: the tolerant policy must be indistinguishable from
    /// the strict one, down to the digests and the single read pass.
    #[test]
    fn tolerant_policy_without_errors_matches_strict() {
        let data = pattern(3 * 1024 * 1024 + 517, 55);
        let algorithms = Algorithm::ALL.to_vec();
        let opener = MockOpener::new(data.clone(), 512);

        let strict = config(algorithms.clone(), MIB);
        let (strict_result, _) = run(&strict, &opener);
        let tolerant =
            config(algorithms.clone(), MIB).with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        let (tolerant_result, _) = run(&tolerant, &opener);

        assert_eq!(strict_result.state, TaskState::Completed);
        assert_eq!(tolerant_result.state, TaskState::Completed);
        assert!(!tolerant_result.has_zero_fill());
        assert_eq!(tolerant_result.bytes_zero_filled, 0);
        assert!(tolerant_result.unreadable_ranges.is_empty());
        assert_eq!(
            tolerant_result.read_errors.len(),
            strict_result.read_errors.len()
        );
        assert_eq!(tolerant_result.read_calls, strict_result.read_calls);
        assert_eq!(
            digest_map(&tolerant_result),
            expected_map(&algorithms, &data)
        );
        assert_eq!(digest_map(&tolerant_result), digest_map(&strict_result));
    }

    /// B. One 32 KiB range that never reads back.
    #[test]
    fn single_bad_range_fails_strict_and_zero_fills_tolerant() {
        let len = 4 * MIB as usize;
        let bad_offset = 2 * MIB;
        let bad_len = 32 * KIB;
        let opener = bad_sector_opener(len, vec![(bad_offset, bad_len, 23)]);
        let algorithms = vec![Algorithm::Sha256, Algorithm::Sm3, Algorithm::Sha3_512];

        let strict = config(algorithms.clone(), MIB);
        let (strict_result, _) = run(&strict, &opener);
        assert_eq!(strict_result.state, TaskState::Failed);
        assert!(strict_result.hashes.is_empty());
        assert!(!strict_result.has_complete_hashes());
        assert!(strict_result.unreadable_ranges.is_empty());
        assert_eq!(strict_result.bytes_zero_filled, 0);

        let tolerant =
            config(algorithms.clone(), MIB).with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        let (result, events) = run(&tolerant, &opener);

        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        assert!(result.state.is_completed());
        assert!(result.has_complete_hashes());
        assert_eq!(result.bytes_zero_filled, bad_len);
        assert_eq!(result.bytes_read, len as u64 - bad_len);
        assert_eq!(result.bytes_processed(), len as u64);
        assert_eq!(result.bytes_processed(), result.total_bytes);
        assert_eq!(
            result.read_error_policy,
            ReadErrorPolicy::ZeroFillAndContinue
        );
        assert_eq!(result.min_read_unit, DEFAULT_MIN_READ_UNIT);

        assert_eq!(result.unreadable_ranges.len(), 1);
        let range = result.unreadable_ranges[0];
        assert_eq!(range.offset, bad_offset);
        assert_eq!(range.length, bad_len);
        assert_eq!(range.win32_code, 23);
        assert_eq!(range.fill_byte, 0);

        let synthetic = synthetic(&pattern(len, 1234), &[(bad_offset, bad_len)]);
        assert_eq!(digest_map(&result), expected_map(&algorithms, &synthetic));
        // The synthetic stream must differ from the original device content.
        assert_ne!(
            digest_map(&result),
            expected_map(&algorithms, &pattern(len, 1234))
        );

        assert!(events
            .iter()
            .any(|event| matches!(event, TaskEvent::State(TaskState::CompletedWithZeroFill))));
        assert!(events.iter().any(|event| matches!(
            event,
            TaskEvent::UnreadableRange(range) if range.offset == bad_offset && range.length == bad_len
        )));
    }

    /// C. Several ranges: separate entries, contiguous same-code ones merged
    /// with the total length preserved, every range filled exactly once.
    #[test]
    fn multiple_bad_ranges_are_recorded_and_merged() {
        let len = 4 * MIB as usize;
        let opener = bad_sector_opener(
            len,
            vec![
                (MIB, 4 * KIB, 23),
                (MIB + MIB / 2, 4 * KIB, 27),
                (2 * MIB, 4 * KIB, 23),
                (2 * MIB + 4 * KIB, 4 * KIB, 23),
            ],
        );
        let algorithms = vec![Algorithm::Sha256];
        let tolerant = config(algorithms.clone(), MIB)
            .with_policy(ReadErrorPolicy::ZeroFillAndContinue)
            .with_min_read_unit(FINE_MIN_READ_UNIT);
        let (result, _) = run(&tolerant, &opener);

        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        assert_eq!(result.unreadable_ranges.len(), 3);
        assert_eq!(result.unreadable_ranges[0].offset, MIB);
        assert_eq!(result.unreadable_ranges[0].length, 4 * KIB);
        assert_eq!(result.unreadable_ranges[0].win32_code, 23);
        assert_eq!(result.unreadable_ranges[1].offset, MIB + MIB / 2);
        assert_eq!(result.unreadable_ranges[1].length, 4 * KIB);
        assert_eq!(result.unreadable_ranges[1].win32_code, 27);
        // The two adjacent ranges with the same code became one entry.
        assert_eq!(result.unreadable_ranges[2].offset, 2 * MIB);
        assert_eq!(result.unreadable_ranges[2].length, 8 * KIB);
        assert_eq!(result.unreadable_ranges[2].win32_code, 23);

        let total: u64 = result
            .unreadable_ranges
            .iter()
            .map(|range| range.length)
            .sum();
        assert_eq!(total, 16 * KIB);
        assert_eq!(result.bytes_zero_filled, 16 * KIB);
        assert_eq!(result.bytes_processed(), len as u64);

        let synthetic = synthetic(
            &pattern(len, 1234),
            &[(MIB, 4 * KIB), (MIB + MIB / 2, 4 * KIB), (2 * MIB, 8 * KIB)],
        );
        assert_eq!(digest_map(&result), expected_map(&algorithms, &synthetic));
    }

    /// D. A range that recovers on retry must never be filled.
    #[test]
    fn retry_recovery_never_zero_fills() {
        let data = pattern(1_000_000, 77);
        let fired = Arc::new(AtomicBool::new(false));
        let opener = MockOpener::new(data.clone(), 512).with_behavior(MockBehavior {
            fail_once_at: Some((300_000, fired.clone(), 23, "模拟瞬时介质错误".to_string())),
            ..Default::default()
        });
        let algorithms = vec![Algorithm::Sha256, Algorithm::Sm3];
        let tolerant =
            config(algorithms.clone(), 64 * 1024).with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        let (result, _) = run(&tolerant, &opener);

        assert!(fired.load(Ordering::SeqCst));
        assert_eq!(result.state, TaskState::Completed);
        assert!(!result.has_zero_fill());
        assert!(result.unreadable_ranges.is_empty());
        assert_eq!(digest_map(&result), expected_map(&algorithms, &data));
        let recovered = result
            .read_errors
            .iter()
            .find(|error| error.win32_code == Some(23))
            .unwrap();
        assert_eq!(recovered.retries, 0);
        assert_eq!(recovered.action, ReadErrorAction::Retry);
        assert!(!recovered.fatal);
    }

    /// D. Retries are exhausted before any split, and a sub-range that reads
    /// back is never filled.
    #[test]
    fn retries_are_exhausted_before_splitting_and_good_halves_are_kept() {
        let len = 2 * MIB as usize;
        let opener = bad_sector_opener(len, vec![(MIB, 32 * KIB, 23)]);
        let algorithms = vec![Algorithm::Sha256];
        let tolerant =
            config(algorithms.clone(), MIB).with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        let (result, _) = run(&tolerant, &opener);

        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        // Every failing depth recorded exactly 1 + MAX_RETRIES_PER_READ attempts.
        let mut by_depth: BTreeMap<u32, usize> = BTreeMap::new();
        for error in result
            .read_errors
            .iter()
            .filter(|error| error.win32_code == Some(23))
        {
            *by_depth
                .entry(error.split.map(|split| split.depth).unwrap_or(0))
                .or_default() += 1;
        }
        assert!(!by_depth.is_empty());
        for (depth, attempts) in &by_depth {
            assert_eq!(
                *attempts,
                1 + MAX_RETRIES_PER_READ as usize,
                "depth {depth}"
            );
        }
        // The good half of the first split was read from the device, not filled.
        assert_eq!(result.bytes_read, len as u64 - 32 * KIB);
        let synthetic = synthetic(&pattern(len, 1234), &[(MIB, 32 * KIB)]);
        assert_eq!(digest_map(&result), expected_map(&algorithms, &synthetic));
    }

    /// E. Device-level and unknown failures must never become a zero-fill
    /// completion, whatever the policy says.
    #[test]
    fn fatal_and_unknown_errors_are_never_zero_filled() {
        let algorithms = vec![Algorithm::Sha256];

        let disconnected = MockOpener::new(pattern(400_000, 4), 512).with_behavior(MockBehavior {
            disconnect_at: Some(200_000),
            ..Default::default()
        });
        let (result, _) = run(
            &config(algorithms.clone(), 64 * 1024)
                .with_policy(ReadErrorPolicy::ZeroFillAndContinue),
            &disconnected,
        );
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(result.bytes_zero_filled, 0);
        assert!(result.unreadable_ranges.is_empty());
        assert!(result.hashes.is_empty());

        let unknown_code = MockOpener::new(pattern(400_000, 5), 512).with_behavior(MockBehavior {
            fail_at: Some((100_000, 9999, "模拟未知错误码".to_string())),
            ..Default::default()
        });
        let (result, _) = run(
            &config(algorithms.clone(), 64 * 1024)
                .with_policy(ReadErrorPolicy::ZeroFillAndContinue),
            &unknown_code,
        );
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(result.bytes_zero_filled, 0);
        assert!(result.unreadable_ranges.is_empty());
        assert!(result.read_errors.iter().any(|error| error.fatal));
        assert!(result
            .read_errors
            .iter()
            .all(|error| error.action != ReadErrorAction::ZeroFill));

        let access_denied = MockOpener::new(pattern(400_000, 6), 512).with_behavior(MockBehavior {
            fail_at: Some((100_000, 5, "模拟访问被拒绝".to_string())),
            ..Default::default()
        });
        let (result, _) = run(
            &config(algorithms.clone(), 64 * 1024)
                .with_policy(ReadErrorPolicy::ZeroFillAndContinue),
            &access_denied,
        );
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(result.bytes_zero_filled, 0);
        assert!(result.unreadable_ranges.is_empty());

        let eof = MockOpener::new(pattern(100_000, 7), 512).with_length_override(200_000);
        let (result, _) = run(
            &config(algorithms.clone(), 8192).with_policy(ReadErrorPolicy::ZeroFillAndContinue),
            &eof,
        );
        assert_eq!(result.state, TaskState::Failed);
        assert_eq!(result.bytes_zero_filled, 0);
        assert!(result.unreadable_ranges.is_empty());

        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_opener = MockOpener::new(pattern(400_000, 8), 512).with_behavior(MockBehavior {
            cancel_at: Some((200_000, cancelled.clone())),
            ..Default::default()
        });
        let mut tolerant =
            config(algorithms, 64 * 1024).with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        tolerant.expected_snapshot = Some(cancel_opener.snapshot());
        let result = run_hash_task(&tolerant, &cancel_opener, &cancelled, &mut |_| {});
        assert_eq!(result.state, TaskState::Cancelled);
        assert_eq!(result.bytes_zero_filled, 0);
        assert!(result.unreadable_ranges.is_empty());
        assert!(result.hashes.is_empty());
    }

    /// F. Boundary conditions: short tail block, 4Kn device, granularity
    /// raised to the sector size, and rejected configurations.
    #[test]
    fn boundary_conditions_for_zero_fill() {
        let algorithms = vec![Algorithm::Sha256];

        // A bad range inside the final, short block. The chain stops splitting
        // as soon as a range is no longer larger than the granularity, so the
        // filled region can be larger than the bad bytes themselves.
        let len = MIB as usize + 100_000;
        let tail_bad = MIB + 40_960;
        let data = pattern(len, 1234);
        let opener = bad_sector_opener(len, vec![(tail_bad, 32 * KIB, 30)]);
        let (result, _) = run(
            &config(algorithms.clone(), MIB).with_policy(ReadErrorPolicy::ZeroFillAndContinue),
            &opener,
        );
        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        assert!(!result.unreadable_ranges.is_empty());
        let filled: u64 = result
            .unreadable_ranges
            .iter()
            .map(|range| range.length)
            .sum();
        assert_eq!(result.bytes_zero_filled, filled);
        assert_eq!(result.bytes_processed(), len as u64);
        assert!(result
            .unreadable_ranges
            .iter()
            .all(|range| range.win32_code == 30 && range.fill_byte == 0));
        assert!(result
            .unreadable_ranges
            .iter()
            .all(|range| range.offset + range.length <= len as u64));
        assert_eq!(
            digest_map(&result),
            expected_map(&algorithms, &synthetic_from_result(&data, &result))
        );

        // A 4Kn device: the granularity may never drop below the sector size.
        let opener =
            MockOpener::new(pattern(2 * MIB as usize, 9), 4096).with_behavior(MockBehavior {
                bad_ranges: vec![(MIB, 4096, 23)],
                ..Default::default()
            });
        let (result, _) = run(
            &config(algorithms.clone(), MIB)
                .with_policy(ReadErrorPolicy::ZeroFillAndContinue)
                .with_min_read_unit(1),
            &opener,
        );
        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        assert_eq!(result.min_read_unit, 4096);
        assert_eq!(result.bytes_zero_filled, 4096);
        assert_eq!(result.unreadable_ranges[0].length, 4096);

        // Out-of-range granularity is rejected before any read.
        for bad in [0u64, MAX_MIN_READ_UNIT + 1] {
            let opener = MockOpener::new(pattern(100_000, 10), 512);
            let (result, _) = run(
                &config(algorithms.clone(), 8192).with_min_read_unit(bad),
                &opener,
            );
            assert_eq!(result.state, TaskState::Failed);
            assert_eq!(result.read_calls, 0);
            assert_eq!(
                result.failure.as_ref().unwrap().kind,
                FailureKind::InvalidArgument
            );
        }
    }

    /// Regression against the real v1.1.1 fault sample: an 8 MiB block that
    /// fails at 16 MiB must walk the same 8388608 → 32768 chain, record 27
    /// attempts and give up on exactly one 32 KiB range at depth 8.
    #[test]
    fn real_sample_split_chain_is_reproduced() {
        let len = 24 * MIB as usize;
        let bad_offset = 16 * MIB;
        let opener = bad_sector_opener(len, vec![(bad_offset, 32 * KIB, 23)]);
        let algorithms = vec![Algorithm::Sha256];
        let tolerant =
            config(algorithms, 8 * MIB).with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        let (result, _) = run(&tolerant, &opener);

        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        assert_eq!(result.read_errors.len(), 27);
        let failed: Vec<(u64, u32, u32)> = result
            .read_errors
            .iter()
            .map(|error| {
                (
                    error.requested_bytes,
                    error.split.map(|split| split.depth).unwrap_or(0),
                    error.retries,
                )
            })
            .collect();
        assert_eq!(failed.first().unwrap(), &(8 * MIB, 0, 0));
        assert_eq!(failed.last().unwrap(), &(32 * KIB, 8, 2));
        for (index, (bytes, depth, _)) in failed.iter().enumerate() {
            let expected_depth = (index / 3) as u32;
            assert_eq!(*depth, expected_depth, "record {index}");
            assert_eq!(*bytes, (8 * MIB) >> expected_depth, "record {index}");
        }
        assert_eq!(result.unreadable_ranges.len(), 1);
        assert_eq!(result.unreadable_ranges[0].offset, bad_offset);
        assert_eq!(result.unreadable_ranges[0].length, 32 * KIB);
        assert_eq!(result.unreadable_ranges[0].split_depth, 8);
        assert_eq!(result.unreadable_ranges[0].retry_count, 2);
    }

    /// The detailed log is bounded, but the unreadable ranges are not.
    #[test]
    fn detailed_error_log_is_bounded_but_ranges_are_not() {
        let len = 8 * MIB as usize;
        let ranges: Vec<(u64, u64, u32)> = (0..64)
            .map(|index| (index * 128 * KIB, 32 * KIB, 23))
            .collect();
        let opener = bad_sector_opener(len, ranges.clone());
        let tolerant =
            config(vec![Algorithm::Sha256], MIB).with_policy(ReadErrorPolicy::ZeroFillAndContinue);
        let (result, _) = run(&tolerant, &opener);

        assert_eq!(result.state, TaskState::CompletedWithZeroFill);
        assert_eq!(result.unreadable_ranges.len(), 64);
        assert_eq!(result.bytes_zero_filled, 64 * 32 * KIB);
        assert!(result.read_errors.len() <= MAX_READ_ERROR_RECORDS);
    }
}
