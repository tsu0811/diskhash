//! Application state, background polling and the eframe entry point.
//!
//! The UI thread only draws and handles input: disk enumeration and the hash
//! task run on background threads and communicate through channels (spec 5.3).
//! All data crossing that boundary uses the shared `diskhash_core` types.

use std::collections::HashMap;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use diskhash_core::device::{DeviceSnapshot, IdentityCheckResult, PartitionInfo};
use diskhash_core::error::FailureKind;
use diskhash_core::hashing::Algorithm;
use diskhash_core::report::{ReportOptions, ReportStatus};
use diskhash_core::task::{
    HashProgress, HashTaskConfig, ReadErrorPolicy, ReadErrorRecord, TaskEvent, TaskResult,
    TaskState, UnreadableRange,
};
use eframe::egui;

use crate::backend::{self, BackendMode, WorkerMsg};
use crate::dialogs;
use crate::panels;
use crate::support;
use crate::theme::{self, Mode, Palette};

// Thin local names for the shared Core contract. These are aliases, not a
// parallel model: all values are produced by `diskhash_core`.
type ContractState = TaskState;
type ContractProgress = HashProgress;
type ContractEvent = TaskEvent;
type ContractConfig = HashTaskConfig;
type ContractResult = TaskResult;
type ContractReadError = ReadErrorRecord;
type ContractFailureKind = FailureKind;

/// Height of the hash-algorithm card: title row, checkbox row, block size,
/// report checkbox and the path row. Measured, so the card ends right under the
/// path row instead of leaving an empty band.
const SETTINGS_HEIGHT: f32 = 251.0;

/// Result of one disk's partition probe: `(device number, layout or error)`.
type PartitionProbeResult = (u32, Result<Vec<PartitionInfo>, String>);

/// A task that is currently executing on a worker thread.
pub(crate) struct RunningTask {
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) rx: Receiver<WorkerMsg>,
    /// Owned worker lifetime, joined after the terminal message is received.
    pub(crate) worker: Option<std::thread::JoinHandle<()>>,
    pub(crate) state: ContractState,
    pub(crate) progress: Option<ContractProgress>,
    /// Snapshot of the target device, independent of the disk list.
    pub(crate) snapshot: DeviceSnapshot,
    /// Report destination of the running task; the result modal reports the
    /// final write status.
    #[allow(dead_code)]
    pub(crate) report_path: Option<PathBuf>,
    pub(crate) read_errors: Vec<ContractReadError>,
    /// Ranges finally given up on during this run.
    pub(crate) unreadable_ranges: Vec<UnreadableRange>,
    pub(crate) device_number: u32,
}

impl RunningTask {
    fn apply(&mut self, event: ContractEvent) {
        match event {
            ContractEvent::State(state) => self.state = state,
            ContractEvent::DeviceOpened(snapshot) => self.snapshot = snapshot,
            ContractEvent::Progress(progress) => {
                self.state = progress.state;
                self.progress = Some(progress);
            }
            ContractEvent::ReadError(error) => self.read_errors.push(error),
            ContractEvent::UnreadableRange(range) => self.unreadable_ranges.push(range),
        }
    }
}

/// A task queued in the right-hand task list.
///
/// The configuration is frozen when the task is added, so later edits to the
/// algorithm checkboxes or the report path never change an existing card.
#[derive(Clone)]
pub(crate) struct TaskItem {
    pub(crate) id: u64,
    pub(crate) config: ContractConfig,
    pub(crate) snapshot: DeviceSnapshot,
    pub(crate) report_path: Option<PathBuf>,
    /// Terminal state of the last run; `None` while it has never been started.
    pub(crate) outcome: Option<ContractState>,
    /// Result of the last run, kept on the card so a finished task can still
    /// show its digests after the result modal has been closed.
    pub(crate) result: Option<ContractResult>,
    /// Report outcome of the last run.
    pub(crate) report_status: ReportStatus,
}

impl TaskItem {
    /// The HTML report of the last run that actually exists on disk.
    pub(crate) fn existing_report(&self) -> Option<PathBuf> {
        if !matches!(self.report_status, ReportStatus::Written { .. }) {
            return None;
        }
        self.report_status
            .path()
            .map(PathBuf::from)
            .filter(|path| path.is_file())
    }
}

/// An identity rejection (FR-006). Rendered by its own banner; no digests and
/// no generic result panel are shown for it.
#[derive(Clone)]
pub(crate) struct IdentityRejection {
    pub(crate) kind: ContractFailureKind,
    pub(crate) message: String,
    pub(crate) reasons: Vec<String>,
    pub(crate) device_path: String,
}

/// A worker waiting for the user to accept an `Indeterminate` identity.
pub(crate) const INDETERMINATE_CONFIRMATION_TEXT: &str =
    "无法可靠验证当前磁盘与任务创建时的设备身份，是否仍要继续？";

/// Shown when a task joins the pending queue instead of starting right away.
pub(crate) const QUEUED_NOTICE: &str = "已加入待办队列，将在当前任务结束后自动开始。";

#[derive(Clone)]
pub(crate) struct IdentityConfirmation {
    pub(crate) task_id: u64,
    pub(crate) check: IdentityCheckResult,
    pub(crate) device_path: String,
    pub(crate) reply: Sender<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BatchMode {
    Sequential,
    Parallel,
}

impl BatchMode {
    pub(crate) fn label_zh(self) -> &'static str {
        match self {
            BatchMode::Sequential => "顺序执行",
            BatchMode::Parallel => "并行执行",
        }
    }
}

/// State for the scheduler. `waiting` is the pending queue in task-list order;
/// `active` contains the tasks this scheduler launched, so a user-started task
/// cannot be stepped on by the scheduler.
///
/// The same record backs both "全部计算" and the queue a task joins when it is
/// added or started while another task is running.
pub(crate) struct BatchRun {
    pub(crate) mode: BatchMode,
    pub(crate) waiting: VecDeque<u64>,
    pub(crate) active: HashSet<u64>,
}

pub(crate) struct DiskHashApp {
    pub(crate) mode: Mode,
    pub(crate) palette: Palette,
    pub(crate) logo_texture: Option<egui::TextureHandle>,
    pub(crate) backend: BackendMode,

    pub(crate) disks: Vec<DeviceSnapshot>,
    pub(crate) scan_rx: Option<Receiver<Result<Vec<DeviceSnapshot>, String>>>,
    pub(crate) scanning: bool,
    pub(crate) scan_error: Option<String>,
    pub(crate) selected_disk: Option<u32>,
    /// Snapshot captured at the moment the selection changed (FR-001). A later
    /// list refresh never overwrites it, so the confirmation dialog always
    /// shows what the user actually saw when choosing.
    pub(crate) selected_snapshot: Option<DeviceSnapshot>,

    /// Partition layout of every disk (read-only metadata query), filled by a
    /// background probe so the list can show encryption marks for all disks.
    pub(crate) partitions_by_disk: HashMap<u32, Vec<PartitionInfo>>,
    pub(crate) partition_errors: HashMap<u32, String>,
    partition_probe_rx: Option<Receiver<PartitionProbeResult>>,
    partition_probe_pending: usize,
    pub(crate) partitions_probing: bool,
    /// Selected partition number, kept in sync with the snapshot below.
    pub(crate) selected_partition: Option<u32>,
    /// The partition exactly as it looked when the user clicked it. A list
    /// refresh clears the live layout, so the target is always resolved against
    /// this snapshot: an unconfirmed partition must block the task instead of
    /// silently widening it to the whole disk.
    pub(crate) selected_partition_snapshot: Option<PartitionInfo>,

    pub(crate) algorithms: [bool; 7],
    pub(crate) block_size_mib: u64,
    /// How a range that stays unreadable is treated by the *next* task.
    pub(crate) read_error_policy: ReadErrorPolicy,
    /// Smallest range the recovery chain will still attempt to read.
    pub(crate) min_read_unit: u64,
    /// Whether the read-recovery dialog is open.
    pub(crate) advanced_modal_open: bool,
    pub(crate) report_enabled: bool,
    pub(crate) report_path: String,
    /// The report path is shown compressed until the user clicks it.
    pub(crate) report_path_editing: bool,

    pub(crate) elevated: bool,
    pub(crate) running: HashMap<u64, RunningTask>,
    /// Queued tasks, oldest first, shown in the task list column.
    pub(crate) tasks: Vec<TaskItem>,
    next_task_id: u64,
    /// Batch scheduler state, if "全部计算" is active.
    pub(crate) batch: Option<BatchRun>,
    pub(crate) batch_mode: BatchMode,
    /// Cards the user removed while their task was still running. The card is
    /// dropped once the worker reaches a terminal state and has been joined.
    removing: HashSet<u64>,

    pub(crate) last_result: Option<ContractResult>,
    pub(crate) last_report_status: ReportStatus,
    pub(crate) report_options: ReportOptions,
    report_retry_rx: Option<Receiver<ReportStatus>>,
    report_retrying: bool,
    retry_report_task_id: Option<String>,
    pub(crate) identity_rejection: Option<IdentityRejection>,
    /// Indeterminate identity prompts, in arrival order. Parallel batches can
    /// have more than one worker waiting; they are shown one at a time.
    pub(crate) identity_confirmations: VecDeque<IdentityConfirmation>,
    /// The finished result is shown in a modal, never in the main window.
    pub(crate) result_modal_open: bool,
    /// Card whose digests are shown in the task-list hash modal.
    pub(crate) hash_modal_task: Option<u64>,

    pub(crate) show_close_prompt: bool,
    pub(crate) pending_close: bool,
    pub(crate) allow_close: bool,
    pub(crate) notice: Option<(String, bool)>,
    #[cfg(feature = "screenshot")]
    auto_shot: Option<crate::autoshot::AutoShot>,
}

/// What a new task would hash, resolved from the frozen selection against the
/// partition layout currently known for the selected disk.
pub(crate) enum TargetSelection {
    /// No partition is selected: the whole device.
    WholeDisk,
    /// The selected partition, still matching the layout the user clicked.
    Partition(PartitionInfo),
    /// A partition is selected but cannot be confirmed. Adding a task must be
    /// refused: falling back to the whole disk would silently widen the target.
    Unresolved(String),
}

impl DiskHashApp {
    pub(crate) fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mode = Mode::Light;
        theme::install(&cc.egui_ctx, mode);
        let backend = backend::mode_from_env();
        let logo_texture = support::logo_color_image().ok().map(|image| {
            cc.egui_ctx
                .load_texture("diskhash-logo", image, egui::TextureOptions::LINEAR)
        });

        let mut algorithms = [false; Algorithm::ALL.len()];
        algorithms[0] = true; // SHA-256 by default.

        let mut app = DiskHashApp {
            mode,
            palette: theme::palette(mode),
            logo_texture,
            backend,
            disks: Vec::new(),
            scan_rx: None,
            scanning: false,
            scan_error: None,
            selected_disk: None,
            selected_snapshot: None,
            partitions_by_disk: HashMap::new(),
            partition_errors: HashMap::new(),
            partition_probe_rx: None,
            partition_probe_pending: 0,
            partitions_probing: false,
            selected_partition: None,
            selected_partition_snapshot: None,
            algorithms,
            block_size_mib: diskhash_core::task::DEFAULT_BLOCK_SIZE_MIB,
            read_error_policy: ReadErrorPolicy::ZeroFillAndContinue,
            min_read_unit: diskhash_core::task::DEFAULT_MIN_READ_UNIT,
            advanced_modal_open: false,
            report_enabled: true,
            report_path: support::default_report_path().display().to_string(),
            report_path_editing: false,
            elevated: diskhash_core::device::is_elevated(),
            running: HashMap::new(),
            tasks: Vec::new(),
            next_task_id: 1,
            batch: None,
            batch_mode: BatchMode::Sequential,
            removing: HashSet::new(),
            last_result: None,
            last_report_status: ReportStatus::NotRequested,
            report_options: support::report_options(),
            report_retry_rx: None,
            report_retrying: false,
            retry_report_task_id: None,
            identity_rejection: None,
            identity_confirmations: VecDeque::new(),
            result_modal_open: false,
            hash_modal_task: None,
            show_close_prompt: false,
            pending_close: false,
            allow_close: false,
            notice: None,
            #[cfg(feature = "screenshot")]
            auto_shot: crate::autoshot::AutoShot::from_env(),
        };
        app.start_scan();
        app
    }

    pub(crate) fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.mode = self.mode.toggled();
        self.palette = theme::palette(self.mode);
        theme::apply(ctx, self.mode);
        ctx.request_repaint();
    }

    // ───────────────────────────── 磁盘扫描 ─────────────────────────────

    pub(crate) fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.scan_error = None;
        let mode = self.backend;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(backend::enumerate(mode));
        });
        self.scan_rx = Some(rx);
    }

    fn poll_scan(&mut self) {
        let outcome = self.scan_rx.as_ref().map(|rx| rx.try_recv());
        match outcome {
            Some(Ok(Ok(disks))) => {
                self.disks = disks;
                self.scanning = false;
                self.scan_rx = None;
                self.scan_error = None;
                let still_present = self
                    .selected_disk
                    .map(|number| self.disks.iter().any(|disk| disk.device_number == number))
                    .unwrap_or(false);
                if !still_present {
                    // Default selection: the first disk in the list, so the
                    // details panel is never empty while a disk exists.
                    self.clear_selection();
                    if let Some(first) = self.disks.first().map(|disk| disk.device_number) {
                        self.select_disk(first);
                    }
                }
                self.start_partition_probe();
            }
            Some(Ok(Err(message))) => {
                self.scanning = false;
                self.scan_rx = None;
                self.scan_error = Some(format!("磁盘扫描失败：{message}"));
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.scanning = false;
                self.scan_rx = None;
                self.scan_error = Some("磁盘扫描线程意外结束。".to_string());
            }
            _ => {}
        }
    }

    fn clear_selection(&mut self) {
        self.selected_disk = None;
        self.selected_snapshot = None;
        self.selected_partition = None;
        self.selected_partition_snapshot = None;
    }

    /// Select a disk and capture the snapshot the user is looking at.
    pub(crate) fn select_disk(&mut self, number: u32) {
        self.selected_disk = Some(number);
        self.selected_snapshot = self
            .disks
            .iter()
            .find(|disk| disk.device_number == number)
            .cloned();
        self.selected_partition = None;
        self.selected_partition_snapshot = None;
    }

    /// Query the partition layout of every disk on one background thread, so
    /// the list can mark encrypted disks without waiting for a selection.
    fn start_partition_probe(&mut self) {
        self.partitions_by_disk.clear();
        self.partition_errors.clear();
        self.partition_probe_rx = None;
        let numbers: Vec<u32> = self.disks.iter().map(|disk| disk.device_number).collect();
        if numbers.is_empty() {
            self.partitions_probing = false;
            self.partition_probe_pending = 0;
            return;
        }
        self.partition_probe_pending = numbers.len();
        self.partitions_probing = true;
        let mode = self.backend;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for number in numbers {
                let _ = tx.send((number, backend::enumerate_partitions(mode, number)));
            }
        });
        self.partition_probe_rx = Some(rx);
    }

    fn poll_partitions(&mut self) {
        if self.partition_probe_rx.is_none() {
            return;
        }
        let mut messages = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.partition_probe_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for (number, result) in messages {
            match result {
                Ok(partitions) => {
                    self.partitions_by_disk.insert(number, partitions);
                }
                Err(message) => {
                    self.partition_errors.insert(number, message);
                }
            }
            self.partition_probe_pending = self.partition_probe_pending.saturating_sub(1);
        }
        if disconnected || self.partition_probe_pending == 0 {
            self.partition_probe_rx = None;
            self.partitions_probing = false;
        }
    }

    /// Partitions of the selected disk, empty while the probe is still running.
    pub(crate) fn partitions(&self) -> &[PartitionInfo] {
        self.selected_disk
            .and_then(|number| self.partitions_by_disk.get(&number))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Why the partition query failed for the selected disk, if it did.
    pub(crate) fn partition_error(&self) -> Option<&str> {
        let number = self.selected_disk?;
        self.partition_errors.get(&number).map(String::as_str)
    }

    pub(crate) fn partitions_loading(&self) -> bool {
        self.partitions_probing && self.partitions().is_empty() && self.partition_error().is_none()
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn phase_ready(&self) -> bool {
        !self.partitions_probing
    }

    /// `true` when any partition of the disk reports a volume encryption scheme.
    pub(crate) fn disk_encrypted(&self, device_number: u32) -> bool {
        self.partitions_by_disk
            .get(&device_number)
            .map(|partitions| {
                partitions
                    .iter()
                    .any(|partition| partition.encryption.is_some())
            })
            .unwrap_or(false)
    }

    /// Select the partition the user clicked, or clear the selection. The
    /// clicked entry is frozen so a later refresh cannot turn a partition task
    /// into a whole-disk task.
    pub(crate) fn select_partition(&mut self, partition: Option<&PartitionInfo>) {
        self.selected_partition = partition.map(|partition| partition.index);
        self.selected_partition_snapshot = partition.cloned();
    }

    /// Resolve what a new task would actually hash. The preview and the enqueue
    /// path both go through this, so what the bottom bar promises is what the
    /// task card carries.
    pub(crate) fn resolve_target_selection(&self) -> TargetSelection {
        resolve_selection(
            self.selected_disk,
            self.selected_partition_snapshot.as_ref(),
            self.selected_disk
                .and_then(|number| self.partitions_by_disk.get(&number))
                .map(Vec::as_slice),
            self.selected_disk
                .and_then(|number| self.partition_errors.get(&number))
                .map(String::as_str),
            self.partitions_probing,
        )
    }

    /// `true` when the list was refreshed and the live entry no longer matches
    /// the snapshot saved at selection time.
    pub(crate) fn snapshot_is_stale(&self) -> bool {
        let Some(snapshot) = &self.selected_snapshot else {
            return false;
        };
        match self
            .disks
            .iter()
            .find(|disk| disk.device_number == snapshot.device_number)
        {
            Some(live) => {
                live.model != snapshot.model
                    || live.serial != snapshot.serial
                    || live.size_bytes != snapshot.size_bytes
                    || live.bus_type != snapshot.bus_type
            }
            None => false,
        }
    }

    pub(crate) fn selected_algorithms(&self) -> Vec<Algorithm> {
        Algorithm::ALL
            .iter()
            .enumerate()
            .filter(|(index, _)| self.algorithms[*index])
            .map(|(_, algorithm)| *algorithm)
            .collect()
    }

    // ───────────────────────────── 任务控制 ─────────────────────────────

    /// Queue the current selection as a new task card. No confirmation is asked
    /// for: when nothing is running the card waits for its own start button,
    /// and when the scheduler is busy the card joins the pending queue and
    /// starts on its own.
    pub(crate) fn add_task(&mut self) {
        let Some(snapshot) = self.selected_snapshot.clone() else {
            self.notice = Some(("请先在左侧选择一块物理磁盘。".to_string(), true));
            return;
        };
        let partition = match self.resolve_target_selection() {
            TargetSelection::WholeDisk => None,
            TargetSelection::Partition(partition) => {
                if !partition_range_fits(&partition, snapshot.size_bytes) {
                    self.notice = Some((
                        format!(
                            "所选分区范围无效：偏移 {}、长度 {}，超过枚举到的设备容量 {} 字节。",
                            partition.offset_bytes, partition.length_bytes, snapshot.size_bytes
                        ),
                        true,
                    ));
                    return;
                }
                Some(partition)
            }
            TargetSelection::Unresolved(reason) => {
                self.notice = Some((reason, true));
                return;
            }
        };
        let algorithms = self.selected_algorithms();
        if algorithms.is_empty() {
            self.notice = Some(("请至少选择一种哈希算法。".to_string(), true));
            return;
        }
        let mut report_path = if self.report_enabled {
            let text = self.report_path.trim().to_string();
            if text.is_empty() {
                self.notice = Some((
                    "报告路径为空：请填写路径或取消勾选“HTML 报告”。".to_string(),
                    true,
                ));
                return;
            }
            Some(PathBuf::from(text))
        } else {
            None
        };
        let id = self.next_task_id;
        if let Some(current) = report_path.as_ref() {
            let unique = unique_report_path(current, id, &self.tasks);
            if unique != *current {
                self.report_path = unique.display().to_string();
                report_path = Some(unique);
            }
        }
        if let Some(path) = report_path.as_ref() {
            if let Some(reason) = report_path_on_target_disk(path, snapshot.device_number) {
                self.notice = Some((reason, true));
                return;
            }
        }
        let config = ContractConfig {
            device: diskhash_core::device::DeviceId::new(snapshot.device_number),
            algorithms,
            block_size: self.block_size_mib * 1024 * 1024,
            expected_snapshot: Some(snapshot.clone()),
            partition,
            read_error_policy: self.read_error_policy,
            min_read_unit: self.min_read_unit,
        };
        self.notice = None;
        self.next_task_id += 1;
        self.tasks.push(TaskItem {
            id,
            config,
            snapshot,
            report_path,
            outcome: None,
            result: None,
            report_status: ReportStatus::NotRequested,
        });
        if self.queue_busy() {
            self.enqueue_task(id);
            self.notice = Some((QUEUED_NOTICE.to_string(), false));
        }
    }

    /// `true` while a task is running or the pending queue still holds work, so
    /// a new request must be queued instead of started immediately.
    pub(crate) fn queue_busy(&self) -> bool {
        !self.running.is_empty()
            || self
                .batch
                .as_ref()
                .is_some_and(|batch| !batch.waiting.is_empty())
    }

    /// `true` when the card is waiting in the pending queue.
    pub(crate) fn is_queued(&self, id: u64) -> bool {
        self.batch
            .as_ref()
            .is_some_and(|batch| batch.waiting.contains(&id))
    }

    fn enqueue_task(&mut self, id: u64) {
        if self.running.contains_key(&id) || self.is_queued(id) {
            return;
        }
        let mode = self.batch_mode;
        self.batch
            .get_or_insert_with(|| BatchRun {
                mode,
                waiting: VecDeque::new(),
                active: HashSet::new(),
            })
            .waiting
            .push_back(id);
    }

    /// Take a card out of the pending queue; it goes back to "未计算".
    pub(crate) fn dequeue_task(&mut self, id: u64) {
        let Some(batch) = self.batch.as_mut() else {
            return;
        };
        batch.waiting.retain(|queued| *queued != id);
        if batch.waiting.is_empty() && batch.active.is_empty() {
            self.batch = None;
        }
    }

    /// Remove a card from the task list. A running task is cancelled first and
    /// its card disappears once the worker has reached a terminal state, so a
    /// worker thread is never left holding a device handle for a card that is
    /// no longer on screen.
    pub(crate) fn remove_task(&mut self, id: u64) {
        if self.running.contains_key(&id) {
            self.removing.insert(id);
            self.request_cancel(id);
            self.notice = Some(("正在取消任务，取消完成后移除该卡片。".to_string(), false));
            return;
        }
        self.drop_task_card(id);
    }

    fn drop_task_card(&mut self, id: u64) {
        self.tasks.retain(|task| task.id != id);
        self.dequeue_task(id);
        self.removing.remove(&id);
        if self.hash_modal_task == Some(id) {
            self.hash_modal_task = None;
        }
    }

    /// Follow-up action of a finished card: reveal the HTML report in its
    /// folder when one exists, otherwise show the digests in a modal.
    pub(crate) fn open_task_followup(&mut self, id: u64) {
        let Some(task) = self.tasks.iter().find(|task| task.id == id) else {
            return;
        };
        match task.existing_report() {
            Some(path) => {
                if let Err(error) = support::reveal_path(&path) {
                    self.notice = Some((error, true));
                }
            }
            None => self.hash_modal_task = Some(id),
        }
    }

    /// Re-open the result panel for a finished card (used by failed/cancelled
    /// batch members, which do not auto-open a modal while the batch runs).
    pub(crate) fn open_task_result(&mut self, id: u64) {
        let Some((result, status)) =
            self.tasks
                .iter()
                .find(|task| task.id == id)
                .and_then(|task| {
                    task.result
                        .clone()
                        .map(|result| (result, task.report_status.clone()))
                })
        else {
            return;
        };
        self.apply_finished(result, status);
    }

    /// Start one task card. When nothing is running it starts immediately;
    /// while the scheduler is busy it joins the pending queue instead, so list
    /// order is preserved and the card runs on its own once a slot frees up.
    pub(crate) fn start_task(&mut self, id: u64) {
        if self.running.contains_key(&id) || self.is_queued(id) {
            return;
        }
        let Some(task) = self.tasks.iter().find(|task| task.id == id).cloned() else {
            return;
        };
        if self.queue_busy() {
            self.enqueue_task(id);
            self.notice = Some((QUEUED_NOTICE.to_string(), false));
            return;
        }
        let report_path = self.report_path_for_start(&task);
        if let Some(queued) = self.tasks.iter_mut().find(|queued| queued.id == id) {
            reset_task_for_rerun(queued);
            queued.report_path = report_path.clone();
        }
        self.clear_result_state();
        self.launch(task, report_path);
    }

    /// Report destination for a (re)start. A rerun must not reuse the earlier
    /// path: writing the new report would destroy the only record of the
    /// previous run. The first start keeps the path chosen when the card was
    /// created, unless something already occupies it.
    fn report_path_for_start(&self, task: &TaskItem) -> Option<PathBuf> {
        task.report_path
            .as_deref()
            .map(|current| unique_report_path(current, task.id, &self.tasks))
    }

    fn launch(&mut self, task: TaskItem, report_path: Option<PathBuf>) {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = backend::spawn_task(
            self.backend,
            task.config.clone(),
            report_path.clone(),
            self.report_options.clone(),
            cancel.clone(),
            tx,
        );

        self.running.insert(
            task.id,
            RunningTask {
                cancel,
                rx,
                worker: Some(worker),
                state: ContractState::Opening,
                progress: None,
                snapshot: task.snapshot.clone(),
                report_path,
                read_errors: Vec::new(),
                unreadable_ranges: Vec::new(),
                device_number: task.config.device.number,
            },
        );
    }

    fn clear_result_state(&mut self) {
        self.last_result = None;
        self.last_report_status = ReportStatus::NotRequested;
        self.identity_rejection = None;
        self.result_modal_open = false;
        self.notice = None;
    }

    pub(crate) fn request_cancel(&mut self, id: u64) {
        if let Some(task) = self.running.get(&id) {
            task.cancel.store(true, Ordering::SeqCst);
        }
        self.reject_identity_confirmations_for(id);
    }

    pub(crate) fn request_cancel_all(&mut self) {
        // Empty the waiting queue but keep the batch record for its active
        // members. That keeps them classified as batch tasks, so cancelling
        // does not open one result modal per finished worker and the
        // scheduler cannot launch the next queued task.
        let drained = self.batch.as_mut().is_some_and(|batch| {
            batch.waiting.clear();
            batch.active.is_empty()
        });
        if drained {
            self.batch = None;
        }
        for task in self.running.values() {
            task.cancel.store(true, Ordering::SeqCst);
        }
        self.reject_all_identity_confirmations();
    }

    pub(crate) fn pending_identity_confirmation(&self) -> Option<&IdentityConfirmation> {
        self.identity_confirmations.front()
    }

    /// Send the user's answer to the worker waiting in the modal. A rejection
    /// also sets the task's cancel flag, which lets the worker unwind even if
    /// it is between the confirmation handshake and the first read.
    pub(crate) fn answer_identity_confirmation(&mut self, allow: bool) {
        let Some(request) = self.identity_confirmations.pop_front() else {
            return;
        };
        let _ = request.reply.send(allow);
        if allow {
            self.notice = Some((
                "已确认无法可靠验证身份，任务将继续执行；依据已写入结果。".to_string(),
                false,
            ));
        } else {
            if let Some(task) = self.running.get(&request.task_id) {
                task.cancel.store(true, Ordering::SeqCst);
            }
            self.notice = Some(("已取消身份无法确认的任务。".to_string(), false));
        }
    }

    fn reject_identity_confirmations_for(&mut self, id: u64) {
        let mut kept = VecDeque::new();
        while let Some(request) = self.identity_confirmations.pop_front() {
            if request.task_id == id {
                let _ = request.reply.send(false);
            } else {
                kept.push_back(request);
            }
        }
        self.identity_confirmations = kept;
    }

    fn reject_all_identity_confirmations(&mut self) {
        for request in self.identity_confirmations.drain(..) {
            let _ = request.reply.send(false);
        }
    }

    /// Whether the "全部计算" action has at least one task that is not already
    /// completed or running.
    pub(crate) fn batch_can_start(&self) -> bool {
        self.batch.is_none()
            && self.running.is_empty()
            && self.tasks.iter().any(|task| {
                !task.outcome.is_some_and(ContractState::is_completed)
                    && !self.running.contains_key(&task.id)
            })
    }

    /// Start the current task-list snapshot in the selected batch mode.
    ///
    /// Sequential runs one task at a time. Parallel starts one task per device
    /// immediately and keeps the remaining tasks for that same device queued;
    /// this preserves the existing one-open-device-per-task safety rule.
    pub(crate) fn start_all_tasks(&mut self) {
        if self.batch.is_some() || !self.running.is_empty() {
            return;
        }
        let waiting: VecDeque<u64> = self
            .tasks
            .iter()
            .filter(|task| !task.outcome.is_some_and(ContractState::is_completed))
            .map(|task| task.id)
            .collect();
        if waiting.is_empty() {
            self.notice = Some(("没有待计算任务。".to_string(), false));
            return;
        }
        self.clear_result_state();
        let mode = self.batch_mode;
        self.batch = Some(BatchRun {
            mode,
            waiting,
            active: HashSet::new(),
        });
        self.notice = Some((format!("已开始全部计算（{}）。", mode.label_zh()), false));
        self.start_next_batch_tasks();
    }

    /// A queued task can be started as soon as it is not already running. A
    /// completed card may sit in the queue on purpose: it was queued for a
    /// re-run, and `launch_task_by_id` clears its previous outcome first.
    fn task_is_batch_waiting(&self, id: u64) -> bool {
        self.tasks
            .iter()
            .any(|task| task.id == id && !self.running.contains_key(&id))
    }

    fn start_next_batch_tasks(&mut self) {
        let Some(batch) = self.batch.as_ref() else {
            return;
        };
        let mode = batch.mode;
        if mode == BatchMode::Sequential && !batch.active.is_empty() {
            return;
        }

        let waiting = batch.waiting.clone();
        let devices: HashMap<u64, u32> = self
            .tasks
            .iter()
            .map(|task| (task.id, task.config.device.number))
            .collect();
        let eligible: HashSet<u64> = waiting
            .iter()
            .copied()
            .filter(|id| self.task_is_batch_waiting(*id))
            .collect();
        let busy_devices: HashSet<u32> = self
            .running
            .values()
            .map(|running| running.device_number)
            .collect();
        let (starts, remaining) =
            plan_batch_starts(mode, &waiting, &devices, &eligible, &busy_devices);

        if let Some(batch) = self.batch.as_mut() {
            batch.waiting = remaining;
            batch.active.extend(starts.iter().copied());
        }
        for id in starts {
            self.launch_task_by_id(id);
        }
        if self
            .batch
            .as_ref()
            .is_some_and(|batch| batch.waiting.is_empty() && batch.active.is_empty())
        {
            let mode = self.batch.take().map(|batch| batch.mode);
            if let Some(mode) = mode {
                self.notice = Some((format!("全部计算结束（{}）。", mode.label_zh()), false));
            }
        }
    }

    fn launch_task_by_id(&mut self, id: u64) -> bool {
        let Some(task) = self.tasks.iter().find(|task| task.id == id).cloned() else {
            return false;
        };
        let report_path = self.report_path_for_start(&task);
        if let Some(queued) = self.tasks.iter_mut().find(|queued| queued.id == id) {
            reset_task_for_rerun(queued);
            queued.report_path = report_path.clone();
        }
        self.launch(task, report_path);
        true
    }

    pub(crate) fn retry_report(&mut self) {
        if self.report_retrying {
            return;
        }
        let Some(result) = self.last_result.as_ref() else {
            return;
        };
        let Some(path) = self.last_report_status.path().map(PathBuf::from) else {
            return;
        };
        let (tx, rx) = channel();
        backend::spawn_report_retry(result.clone(), path, self.report_options.clone(), tx);
        self.report_retry_rx = Some(rx);
        self.report_retrying = true;
        self.retry_report_task_id = Some(result.task_id.clone());
        self.notice = Some(("正在后台重新导出报告…".to_string(), false));
    }

    fn poll_report_retry(&mut self) {
        let outcome = self.report_retry_rx.as_ref().map(|rx| rx.try_recv());
        match outcome {
            Some(Ok(status)) => {
                let ok = matches!(status, ReportStatus::Written { .. });
                self.report_retrying = false;
                self.report_retry_rx = None;
                if let Some(task_id) = self.retry_report_task_id.take() {
                    if let Some(task) = self
                        .tasks
                        .iter_mut()
                        .find(|task| task.result.as_ref().is_some_and(|r| r.task_id == task_id))
                    {
                        task.report_status = status.clone();
                    }
                    // Only the run still being viewed may change: the user may
                    // have opened another card while the retry was in flight.
                    if self
                        .last_result
                        .as_ref()
                        .is_some_and(|result| result.task_id == task_id)
                    {
                        self.last_report_status = status.clone();
                    }
                }
                self.notice = Some((
                    if ok {
                        "报告已重新导出。".to_string()
                    } else {
                        "报告写入仍然失败。".to_string()
                    },
                    !ok,
                ));
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.report_retrying = false;
                self.report_retry_rx = None;
                self.retry_report_task_id = None;
                self.notice = Some((
                    "报告重试线程意外结束，结果仍保留在内存中。".to_string(),
                    true,
                ));
            }
            _ => {}
        }
    }

    fn poll_tasks(&mut self) {
        let ids: Vec<u64> = self.running.keys().copied().collect();
        let mut messages = Vec::new();
        let mut disconnected = Vec::new();
        for id in ids {
            if let Some(task) = self.running.get(&id) {
                loop {
                    match task.rx.try_recv() {
                        Ok(message) => messages.push((id, message)),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            disconnected.push(id);
                            break;
                        }
                    }
                }
            }
        }

        let mut finished = Vec::new();
        let mut finished_ids = HashSet::new();
        for (id, message) in messages {
            match message {
                WorkerMsg::Event(event) => {
                    if let Some(task) = self.running.get_mut(&id) {
                        task.apply(event);
                    }
                }
                WorkerMsg::IdentityConfirmation { check, reply } => {
                    let still_wanted = self
                        .running
                        .get(&id)
                        .is_some_and(|task| !task.cancel.load(Ordering::SeqCst));
                    if still_wanted {
                        let device_path = self
                            .running
                            .get(&id)
                            .map(|task| task.snapshot.device_path.clone())
                            .unwrap_or_else(|| "未知设备".to_string());
                        self.identity_confirmations.push_back(IdentityConfirmation {
                            task_id: id,
                            check,
                            device_path,
                            reply,
                        });
                    } else {
                        let _ = reply.send(false);
                    }
                }
                WorkerMsg::Finished {
                    result,
                    report_status,
                } => {
                    finished_ids.insert(id);
                    finished.push((id, result, report_status));
                }
            }
        }

        for (id, result, report_status) in finished {
            self.finish_run_success(id, result, report_status);
        }
        let had_disconnected = !disconnected.is_empty();
        for id in disconnected {
            if !finished_ids.contains(&id) {
                self.finish_run_disconnected(id);
            }
        }
        if !finished_ids.is_empty() || had_disconnected {
            self.start_next_batch_tasks();
        }
    }

    fn finish_run_success(
        &mut self,
        id: u64,
        result: Box<ContractResult>,
        report_status: ReportStatus,
    ) {
        self.reject_identity_confirmations_for(id);
        let batch_member = self
            .batch
            .as_ref()
            .is_some_and(|batch| batch.active.contains(&id));
        if let Some(mut running) = self.running.remove(&id) {
            if let Some(worker) = running.worker.take() {
                let _ = worker.join();
            }
        }
        if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
            task.outcome = Some(result.state);
            task.result = Some((*result).clone());
            task.report_status = report_status.clone();
        }
        if let Some(batch) = self.batch.as_mut() {
            batch.active.remove(&id);
        }
        if self.removing.contains(&id) {
            // The user removed this card while it was running: no result modal
            // and no card, the worker has already been joined above.
            self.drop_task_card(id);
            return;
        }
        if batch_member {
            // The run being viewed must not change under the user: a batch
            // member keeps its result on its own card and is opened from there.
            self.notice = Some(("批量任务已完成，结果保留在任务卡中。".to_string(), false));
        } else {
            self.notice = None;
            self.apply_finished(*result, report_status);
        }
    }

    fn finish_run_disconnected(&mut self, id: u64) {
        self.reject_identity_confirmations_for(id);
        if let Some(mut running) = self.running.remove(&id) {
            running.cancel.store(true, Ordering::SeqCst);
            if let Some(worker) = running.worker.take() {
                let _ = worker.join();
            }
        }
        if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
            task.outcome = Some(ContractState::Failed);
            task.result = None;
            task.report_status = ReportStatus::NotRequested;
        }
        if let Some(batch) = self.batch.as_mut() {
            batch.active.remove(&id);
        }
        if self.removing.contains(&id) {
            self.drop_task_card(id);
            return;
        }
        self.notice = Some(("任务线程意外结束，未获得结果。".to_string(), true));
    }

    fn apply_finished(&mut self, result: ContractResult, report_status: ReportStatus) {
        // An identity rejection never reaches the result panel: it gets its own
        // banner with the reasons and a refresh action (FR-006).
        if let Some(failure) = result.failure.as_ref() {
            if failure.kind.is_identity_rejection() {
                self.identity_rejection = Some(IdentityRejection {
                    kind: failure.kind,
                    message: failure.message.clone(),
                    reasons: identity_reasons(&result.identity),
                    device_path: result.device.device_path.clone(),
                });
                self.last_result = None;
                self.last_report_status = ReportStatus::NotRequested;
                self.result_modal_open = true;
                return;
            }
        }
        self.identity_rejection = None;
        self.last_result = Some(result);
        self.last_report_status = report_status;
        self.result_modal_open = true;
    }

    // ───────────────────────────── 界面组装 ─────────────────────────────

    /// Right side: two boxes of equal height.
    /// Top = device details (identity + partitions), bottom = hash algorithms.
    fn central_panel(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg_window)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                let gap = 12.0;
                let usable = (ui.available_height() - gap).max(280.0);
                // The settings card needs a fixed amount of room — its content
                // is a known, short stack — and device details takes everything
                // else. A ratio split either starved the partition cards or
                // left an empty band under the report path.
                let bottom_height = SETTINGS_HEIGHT.min(usable * 0.5);
                let top_height = usable - bottom_height;
                let width = ui.available_width();

                ui.allocate_ui_with_layout(
                    egui::vec2(width, top_height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| panels::details::show(self, ui),
                );
                ui.add_space(gap);
                ui.allocate_ui_with_layout(
                    egui::vec2(width, bottom_height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| panels::settings::show(self, ui),
                );
            });
    }
}

fn unique_report_path(path: &std::path::Path, task_id: u64, tasks: &[TaskItem]) -> PathBuf {
    let conflicts = |candidate: &std::path::Path| {
        candidate.exists()
            || tasks
                .iter()
                .filter(|task| task.id != task_id)
                .filter_map(|task| task.report_path.as_deref())
                .any(|existing| existing == candidate)
    };
    if !conflicts(path) {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new(""));
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("DiskHash-Report");
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("html");
    let mut suffix = 1u32;
    loop {
        let base = if suffix == 1 {
            format!("{stem}-task{task_id}")
        } else {
            format!("{stem}-task{task_id}-{suffix}")
        };
        let candidate = parent.join(format!("{base}.{extension}"));
        if !conflicts(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn reset_task_for_rerun(task: &mut TaskItem) {
    task.outcome = None;
    task.result = None;
    task.report_status = ReportStatus::NotRequested;
}

/// Refuse a report location that sits on the disk being measured: writing the
/// report would change the very bytes the digests describe. A location whose
/// backing disk cannot be resolved is allowed, as in the CLI.
fn report_path_on_target_disk(path: &std::path::Path, device_number: u32) -> Option<String> {
    match diskhash_core::device::disks_backing_path(path) {
        Ok(disks) if disks.contains(&device_number) => Some(format!(
            "报告路径 {} 位于被测磁盘 PhysicalDrive{device_number} 上：写入报告会改变被测内容，请改用其他磁盘。",
            path.display()
        )),
        _ => None,
    }
}

/// Validate a partition range against the snapshot available at task
/// creation. A zero snapshot length means enumeration could not determine the
/// capacity; Core will still validate against the real device length after it
/// opens the validated handle.
fn partition_range_fits(partition: &PartitionInfo, device_length: u64) -> bool {
    if device_length == 0 {
        return true;
    }
    partition.length_bytes > 0
        && partition
            .offset_bytes
            .checked_add(partition.length_bytes)
            .is_some_and(|end| end <= device_length)
}

/// The layout fields that decide which bytes a partition task covers. Kept at
/// least as strict as Core's start-of-task re-check, so the GUI never queues a
/// task that Core would reject. A field the layout does not report counts as a
/// mismatch here: the target cannot be confirmed, so the task must not start.
fn same_partition_layout(expected: &PartitionInfo, actual: &PartitionInfo) -> bool {
    if expected.index != actual.index
        || expected.offset_bytes != actual.offset_bytes
        || expected.length_bytes != actual.length_bytes
    {
        return false;
    }
    let same_style = match (
        expected.partition_table_style.as_deref(),
        actual.partition_table_style.as_deref(),
    ) {
        (Some(expected_style), Some(actual_style)) => {
            expected_style.eq_ignore_ascii_case(actual_style)
        }
        _ => false,
    };
    let same_type_id = match (
        expected.partition_type_id.as_deref(),
        actual.partition_type_id.as_deref(),
    ) {
        (Some(expected_id), Some(actual_id)) => expected_id.eq_ignore_ascii_case(actual_id),
        _ => false,
    };
    same_style && same_type_id
}

/// Resolve the frozen selection against what is currently known about the
/// selected disk. Anything that cannot be confirmed becomes `Unresolved`; only
/// an explicitly empty selection means the whole disk.
fn resolve_selection(
    selected_disk: Option<u32>,
    expected: Option<&PartitionInfo>,
    live: Option<&[PartitionInfo]>,
    error: Option<&str>,
    probing: bool,
) -> TargetSelection {
    let Some(expected) = expected else {
        return TargetSelection::WholeDisk;
    };
    if selected_disk.is_none() {
        return TargetSelection::Unresolved("所选磁盘已不在列表中，请重新选择磁盘。".to_string());
    }
    if let Some(error) = error {
        return TargetSelection::Unresolved(format!("无法确认分区布局，拒绝添加任务：{error}"));
    }
    let Some(live) = live else {
        let reason = if probing {
            "正在读取分区布局，请等待读取完成后再添加任务。"
        } else {
            "未能获取分区布局，请刷新磁盘列表后重新选择分区。"
        };
        return TargetSelection::Unresolved(reason.to_string());
    };
    let Some(actual) = live
        .iter()
        .find(|partition| partition.index == expected.index)
    else {
        return TargetSelection::Unresolved(format!(
            "所选分区 {} 已不存在，请刷新磁盘列表后重新选择。",
            expected.index
        ));
    };
    if !same_partition_layout(expected, actual) {
        return TargetSelection::Unresolved(format!(
            "分区 {} 的布局已变化，请刷新磁盘列表后重新选择。",
            expected.index
        ));
    }
    TargetSelection::Partition(expected.clone())
}

/// Pure scheduling rule for one pass of the batch scheduler.
///
/// Sequential keeps strict list order and starts only the first eligible task;
/// parallel starts at most one task per device and leaves the rest in list
/// order for a later pass.
fn plan_batch_starts(
    mode: BatchMode,
    waiting: &VecDeque<u64>,
    devices: &HashMap<u64, u32>,
    eligible: &HashSet<u64>,
    busy_devices: &HashSet<u32>,
) -> (Vec<u64>, VecDeque<u64>) {
    let mut starts = Vec::new();
    let mut remaining = VecDeque::new();
    match mode {
        BatchMode::Sequential => {
            for (index, id) in waiting.iter().enumerate() {
                if !eligible.contains(id) {
                    continue;
                }
                let Some(device) = devices.get(id) else {
                    continue;
                };
                if starts.is_empty() && !busy_devices.contains(device) {
                    starts.push(*id);
                } else {
                    remaining.push_back(*id);
                }
                remaining.extend(waiting.iter().skip(index + 1).copied());
                break;
            }
        }
        BatchMode::Parallel => {
            let mut reserved = HashSet::new();
            for id in waiting {
                if !eligible.contains(id) {
                    continue;
                }
                let Some(device) = devices.get(id) else {
                    continue;
                };
                if busy_devices.contains(device) || reserved.contains(device) {
                    remaining.push_back(*id);
                } else {
                    reserved.insert(*device);
                    starts.push(*id);
                }
            }
        }
    }
    (starts, remaining)
}

pub(crate) fn toggled_partition(current: Option<u32>, clicked: u32) -> Option<u32> {
    if current == Some(clicked) {
        None
    } else {
        Some(clicked)
    }
}

fn identity_reasons(identity: &Option<IdentityCheckResult>) -> Vec<String> {
    identity
        .as_ref()
        .map(|check| check.reasons.clone())
        .unwrap_or_default()
}

impl eframe::App for DiskHashApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_scan();
        self.poll_partitions();
        self.poll_tasks();
        self.poll_report_retry();
        #[cfg(feature = "screenshot")]
        if let Some(mut auto) = self.auto_shot.take() {
            auto.tick(self, ctx);
            self.auto_shot = Some(auto);
        }

        if self.pending_close && self.running.is_empty() {
            self.pending_close = false;
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        if ctx.input(|input| input.viewport().close_requested())
            && !self.running.is_empty()
            && !self.allow_close
            && !self.pending_close
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.show_close_prompt = true;
        }

        if self.scanning
            || self.partitions_probing
            || !self.running.is_empty()
            || self.report_retrying
            || self.pending_close
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        // Panel order decides who owns which part of the window: the title bar
        // spans the whole width, then the task list column takes the right edge
        // for the full remaining height, and only what is left of it — the main
        // window — gets the bottom bar, the disk list and the central column.
        panels::top_bar::show(self, ctx);
        panels::tasks::show(self, ctx);
        panels::task::bottom_bar(self, ctx);
        panels::disk_list::show(self, ctx);
        self.central_panel(ctx);

        if self.pending_identity_confirmation().is_some() {
            dialogs::identity_confirmation(self, ctx);
        }
        if self.advanced_modal_open {
            dialogs::advanced_settings(self, ctx);
        }
        if self.result_modal_open {
            dialogs::result_modal(self, ctx);
        }
        if self.hash_modal_task.is_some() {
            dialogs::task_hash_modal(self, ctx);
        }
        if self.show_close_prompt {
            dialogs::close_while_running(self, ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diskhash_core::device::DeviceId;
    use diskhash_core::hashing::Algorithm;

    fn task(id: u64, report_path: Option<PathBuf>) -> TaskItem {
        let device = DeviceId::new(9);
        TaskItem {
            id,
            config: HashTaskConfig::new(device.clone(), vec![Algorithm::Sha256], 8 * 1024 * 1024),
            snapshot: DeviceSnapshot::unknown(&device),
            report_path,
            outcome: None,
            result: None,
            report_status: ReportStatus::NotRequested,
        }
    }

    #[test]
    fn partition_click_toggles_selection() {
        assert_eq!(toggled_partition(None, 2), Some(2));
        assert_eq!(toggled_partition(Some(2), 3), Some(3));
        assert_eq!(toggled_partition(Some(3), 3), None);
        assert_eq!(toggled_partition(None, 3), Some(3));
    }

    #[test]
    fn indeterminate_confirmation_uses_the_required_wording() {
        assert_eq!(
            INDETERMINATE_CONFIRMATION_TEXT,
            "无法可靠验证当前磁盘与任务创建时的设备身份，是否仍要继续？"
        );
    }

    #[test]
    fn partition_range_validation_rejects_overflow_and_past_end() {
        let partition = |offset, length| PartitionInfo {
            index: 1,
            offset_bytes: offset,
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
        };
        assert!(partition_range_fits(&partition(0, 100), 100));
        assert!(partition_range_fits(&partition(99, 1), 100));
        assert!(!partition_range_fits(&partition(99, 2), 100));
        assert!(!partition_range_fits(&partition(u64::MAX, 1), u64::MAX));
        assert!(!partition_range_fits(&partition(0, 0), 100));
        // Unknown capacity is deferred to Core validation after open.
        assert!(partition_range_fits(&partition(0, 100), 0));
    }

    fn layout(index: u32, offset: u64, length: u64) -> PartitionInfo {
        PartitionInfo {
            index,
            offset_bytes: offset,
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
        }
    }

    #[test]
    fn an_empty_selection_means_the_whole_disk() {
        assert!(matches!(
            resolve_selection(Some(0), None, Some(&[layout(1, 0, 100)]), None, false),
            TargetSelection::WholeDisk
        ));
    }

    #[test]
    fn a_cleared_layout_never_falls_back_to_the_whole_disk() {
        let chosen = layout(1, 0, 100);
        let resolved = resolve_selection(Some(0), Some(&chosen), None, None, true);
        assert!(
            matches!(resolved, TargetSelection::Unresolved(_)),
            "a pending probe must block the task, not widen it to the whole disk"
        );
    }

    #[test]
    fn a_probe_error_never_falls_back_to_the_whole_disk() {
        let chosen = layout(1, 0, 100);
        let resolved = resolve_selection(Some(0), Some(&chosen), None, Some("拒绝访问"), false);
        assert!(matches!(resolved, TargetSelection::Unresolved(_)));
    }

    #[test]
    fn a_vanished_partition_is_unresolved() {
        let chosen = layout(2, 0, 100);
        let resolved = resolve_selection(
            Some(0),
            Some(&chosen),
            Some(&[layout(1, 0, 100)]),
            None,
            false,
        );
        assert!(matches!(resolved, TargetSelection::Unresolved(_)));
    }

    #[test]
    fn a_moved_partition_is_unresolved() {
        let chosen = layout(1, 0, 100);
        let resolved = resolve_selection(
            Some(0),
            Some(&chosen),
            Some(&[layout(1, 4096, 100)]),
            None,
            false,
        );
        assert!(matches!(resolved, TargetSelection::Unresolved(_)));
    }

    #[test]
    fn a_layout_field_the_probe_did_not_report_is_unresolved() {
        let chosen = layout(1, 0, 100);
        let mut actual = layout(1, 0, 100);
        actual.partition_table_style = None;
        let resolved = resolve_selection(Some(0), Some(&chosen), Some(&[actual]), None, false);
        assert!(matches!(resolved, TargetSelection::Unresolved(_)));
    }

    #[test]
    fn an_unchanged_partition_resolves_to_the_frozen_snapshot() {
        let chosen = layout(1, 0, 100);
        match resolve_selection(
            Some(0),
            Some(&chosen),
            Some(&[layout(1, 0, 100)]),
            None,
            false,
        ) {
            TargetSelection::Partition(partition) => {
                assert_eq!(partition.index, 1);
                assert_eq!(partition.length_bytes, 100);
            }
            TargetSelection::WholeDisk => {
                panic!("an unchanged partition must not resolve to the whole disk")
            }
            TargetSelection::Unresolved(reason) => {
                panic!("an unchanged partition must resolve, got: {reason}")
            }
        }
    }

    #[test]
    fn batch_scheduler_preserves_device_exclusivity() {
        let waiting = VecDeque::from([1u64, 2, 3]);
        let devices = HashMap::from([(1u64, 0u32), (2, 1), (3, 0)]);
        let eligible = HashSet::from([1u64, 2, 3]);
        let busy = HashSet::new();
        let (starts, remaining) =
            plan_batch_starts(BatchMode::Parallel, &waiting, &devices, &eligible, &busy);
        assert_eq!(starts, vec![1, 2]);
        assert_eq!(remaining, VecDeque::from([3]));

        let (starts, remaining) = plan_batch_starts(
            BatchMode::Parallel,
            &remaining,
            &devices,
            &eligible,
            &HashSet::from([0u32]),
        );
        assert!(starts.is_empty());
        assert_eq!(remaining, VecDeque::from([3]));

        let (starts, remaining) =
            plan_batch_starts(BatchMode::Sequential, &waiting, &devices, &eligible, &busy);
        assert_eq!(starts, vec![1]);
        assert_eq!(remaining, VecDeque::from([2, 3]));
    }

    #[test]
    fn rerun_does_not_keep_previous_report_or_outcome() {
        let mut task = task(1, Some(PathBuf::from("previous.html")));
        task.outcome = Some(TaskState::Completed);
        task.report_status = ReportStatus::Failed {
            path: PathBuf::from("previous.html"),
            error: "old failure".to_string(),
        };
        reset_task_for_rerun(&mut task);
        assert_eq!(task.outcome, None);
        assert!(matches!(task.report_status, ReportStatus::NotRequested));
    }

    #[test]
    fn only_a_successful_current_write_is_an_existing_report() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("diskhash-gui-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.html");
        std::fs::write(&path, b"report").unwrap();

        let mut task = task(1, Some(path.clone()));
        task.report_status = ReportStatus::Written { path: path.clone() };
        assert_eq!(task.existing_report(), Some(path.clone()));

        task.report_status = ReportStatus::Failed {
            path: path.clone(),
            error: "write failed".to_string(),
        };
        assert_eq!(task.existing_report(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflicting_report_path_is_made_unique() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("diskhash-gui-path-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("DiskHash-Report.html");
        std::fs::write(&path, b"old").unwrap();

        let unique = unique_report_path(&path, 7, &[]);
        assert_ne!(unique, path);
        assert!(unique.to_string_lossy().contains("task7"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rerun_never_reuses_the_previous_report_path() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("diskhash-gui-rerun-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("DiskHash-Report.html");
        let tasks = vec![task(7, Some(path.clone()))];

        // The card's own path is not a conflict, so the first start keeps it.
        assert_eq!(unique_report_path(&path, 7, &tasks), path);

        // Once the earlier report exists, a rerun must move to a new file
        // instead of destroying it.
        std::fs::write(&path, b"previous report").unwrap();
        let rerun = unique_report_path(&path, 7, &tasks);
        assert_ne!(rerun, path);
        assert!(rerun.to_string_lossy().contains("task7"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_report_location_on_the_measured_disk_is_refused() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("diskhash-gui-samedisk-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.html");

        let disks = diskhash_core::device::disks_backing_path(&path)
            .expect("a local temp dir resolves to its backing disk");
        let number = *disks.first().expect("at least one backing disk");
        assert!(report_path_on_target_disk(&path, number).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
