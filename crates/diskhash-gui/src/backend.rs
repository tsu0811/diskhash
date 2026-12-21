//! Backend dispatch: the only place that decides whether the GUI talks to the
//! real `diskhash-core` entry points or to the mock scripts.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use diskhash_core::device::{
    enumerate_devices, enumerate_partitions as core_enumerate_partitions, DeviceSnapshot,
    IdentityCheckResult, PartitionInfo, WindowsDeviceOpener,
};
use diskhash_core::report::{generate_and_write, ReportOptions, ReportStatus};
use diskhash_core::task::{run_hash_task_with_confirmation, HashTaskConfig, TaskEvent, TaskResult};

/// Messages sent by a task worker to the UI thread.
pub enum WorkerMsg {
    Event(TaskEvent),
    IdentityConfirmation {
        check: IdentityCheckResult,
        reply: Sender<bool>,
    },
    Finished {
        result: Box<TaskResult>,
        report_status: ReportStatus,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    Real,
    #[cfg(feature = "mock")]
    Mock,
}

impl BackendMode {
    pub fn is_mock(self) -> bool {
        #[cfg(feature = "mock")]
        {
            matches!(self, BackendMode::Mock)
        }
        #[cfg(not(feature = "mock"))]
        {
            false
        }
    }
}

/// Mock requires both the feature and `DISKHASH_GUI_MOCK=1`; default is real.
pub fn mode_from_env() -> BackendMode {
    #[cfg(feature = "mock")]
    {
        let requested = std::env::var("DISKHASH_GUI_MOCK")
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if requested {
            return BackendMode::Mock;
        }
    }
    BackendMode::Real
}

pub fn mock_scene_label(mode: BackendMode) -> Option<&'static str> {
    #[cfg(feature = "mock")]
    {
        if matches!(mode, BackendMode::Mock) {
            return Some(crate::mock::scene_from_env().name());
        }
    }
    let _ = mode;
    None
}

/// Enumerate physical disks (runs on a background thread).
pub fn enumerate(mode: BackendMode) -> Result<Vec<DeviceSnapshot>, String> {
    match mode {
        BackendMode::Real => enumerate_devices().map_err(|error| error.to_string()),
        #[cfg(feature = "mock")]
        BackendMode::Mock => Ok(crate::mock::enumerate_disks()),
    }
}

/// Enumerate the partition layout of one physical disk (background thread).
pub fn enumerate_partitions(
    mode: BackendMode,
    device_number: u32,
) -> Result<Vec<PartitionInfo>, String> {
    match mode {
        BackendMode::Real => {
            core_enumerate_partitions(device_number).map_err(|error| error.to_string())
        }
        #[cfg(feature = "mock")]
        BackendMode::Mock => Ok(crate::mock::partitions_for(device_number)),
    }
}

/// Write the HTML report for a finished task and classify the outcome.
pub fn write_report(
    result: &TaskResult,
    path: Option<&Path>,
    options: &ReportOptions,
) -> ReportStatus {
    let Some(path) = path else {
        return ReportStatus::NotRequested;
    };
    match generate_and_write(result, path, options) {
        Ok(_) => ReportStatus::Written {
            path: path.to_path_buf(),
        },
        Err(error) => ReportStatus::Failed {
            path: path.to_path_buf(),
            error: error.to_string(),
        },
    }
}

/// Start a hash task on a background thread.
pub fn spawn_task(
    mode: BackendMode,
    config: HashTaskConfig,
    report_path: Option<PathBuf>,
    report_options: ReportOptions,
    cancel: Arc<AtomicBool>,
    tx: Sender<WorkerMsg>,
) -> JoinHandle<()> {
    match mode {
        BackendMode::Real => std::thread::spawn(move || {
            let opener = WindowsDeviceOpener;
            let event_tx = tx.clone();
            let (confirm_tx, confirm_rx) = channel::<bool>();
            let cancel_wait = cancel.clone();
            let mut confirm = |check: &IdentityCheckResult| {
                if event_tx
                    .send(WorkerMsg::IdentityConfirmation {
                        check: check.clone(),
                        reply: confirm_tx.clone(),
                    })
                    .is_err()
                {
                    return false;
                }
                loop {
                    if cancel_wait.load(Ordering::SeqCst) {
                        return false;
                    }
                    match confirm_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(answer) => return answer,
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return false,
                    }
                }
            };
            let result = run_hash_task_with_confirmation(
                &config,
                &opener,
                &cancel,
                &mut |event| {
                    let _ = tx.send(WorkerMsg::Event(event));
                },
                &mut confirm,
                &mut |number| core_enumerate_partitions(number),
            );
            let report_status = write_report(&result, report_path.as_deref(), &report_options);
            let _ = tx.send(WorkerMsg::Finished {
                result: Box::new(result),
                report_status,
            });
        }),
        #[cfg(feature = "mock")]
        BackendMode::Mock => {
            crate::mock::spawn_task(config, report_path, report_options, cancel, tx)
        }
    }
}

/// Re-export a result on a background thread so retrying never blocks the UI.
pub fn spawn_report_retry(
    result: TaskResult,
    path: PathBuf,
    options: ReportOptions,
    tx: Sender<ReportStatus>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let status = write_report(&result, Some(&path), &options);
        let _ = tx.send(status);
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use diskhash_core::device::DeviceId;
    use diskhash_core::hashing::{Algorithm, HashResult};
    use diskhash_core::report::ReportOptions;
    use diskhash_core::task::{TargetRange, TaskResult, TaskState};

    use super::*;

    #[test]
    fn report_retry_runs_on_worker_and_reports_back() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("diskhash-report-retry-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.html");

        let now = chrono::Utc::now();
        let result = TaskResult {
            task_id: "DH-20261205-000000-test0001".to_string(),
            state: TaskState::Completed,
            device: DeviceSnapshot::unknown(&DeviceId::new(9)),
            hashes: vec![HashResult {
                algorithm: Algorithm::Sha256,
                digest_hex: "00".repeat(32),
                digest_bits: 256,
                complete: true,
            }],
            bytes_read: 32_000,
            bytes_zero_filled: 0,
            total_bytes: 32_000,
            block_size: 4096,
            read_calls: 8,
            read_errors: Vec::new(),
            read_errors_omitted: 0,
            unreadable_ranges: Vec::new(),
            read_error_policy: diskhash_core::task::ReadErrorPolicy::Strict,
            min_read_unit: diskhash_core::task::DEFAULT_MIN_READ_UNIT,
            failure: None,
            started_at: now,
            finished_at: Some(now),
            identity: None,
            target: TargetRange::whole_device(32_000),
            partition: None,
            read_duration_ms: 1,
        };
        assert!(result.has_complete_hashes());

        let (tx, rx) = channel();
        let _handle = spawn_report_retry(
            result,
            path.clone(),
            ReportOptions::new("1.1.0-test", "test"),
            tx,
        );
        let status = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(matches!(status, ReportStatus::Written { .. }));
        assert!(path.is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
