//! Generate documentation samples of the three report outcomes.
//!
//! The samples are produced by the real task runner against the deterministic
//! in-memory mock device, so they exercise the same state machine, error
//! recording and HTML renderer as a real disk. The mock device is clearly
//! identified in the report (`Mock Disk 3000`) to avoid confusion with a real
//! drive.
//!
//! Usage:
//!   cargo run -p diskhash-core --example generate_report_samples -- <out-dir>
//!
//! The default output directory is `docs/reports`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use diskhash_core::device::mock::{pattern, MockBehavior, MockOpener};
use diskhash_core::device::{DeviceId, PartitionInfo};
use diskhash_core::hashing::Algorithm;
use diskhash_core::report::{generate_and_write, ReportOptions};
use diskhash_core::task::{run_hash_task_with_confirmation, HashTaskConfig, TaskState};

const SECTOR: u32 = 512;
const BLOCK: u64 = 1024 * 1024;

fn main() {
    let out = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("docs/reports"));
    std::fs::create_dir_all(&out).expect("create output directory");

    let data = pattern(3 * 1024 * 1024 + 12_345, 7);
    let options = ReportOptions::new(
        env!("CARGO_PKG_VERSION"),
        "示例构建（模拟设备，非真实磁盘）",
    );
    let config = HashTaskConfig::new(DeviceId::new(9), Algorithm::ALL.to_vec(), BLOCK);

    // Completed: a normal full read.
    let opener = MockOpener::new(data.clone(), SECTOR);
    let mut config = config;
    config.expected_snapshot = Some(opener.snapshot());
    let cancel = AtomicBool::new(false);
    let result = run_mock_task(&config, &opener, &cancel, Vec::new());
    assert_eq!(result.state, TaskState::Completed);
    write(&result, &out.join("sample-completed.html"), &options);

    // Completed with a partition target: exercise target metadata and a
    // length that is not a multiple of the read block size.
    let mut partition_config = config.clone();
    partition_config.partition = Some(PartitionInfo {
        index: 2,
        offset_bytes: 4096,
        length_bytes: 1_000_007,
        drive_letter: Some('D'),
        label: Some("示例数据".to_string()),
        file_system: Some("NTFS".to_string()),
        partition_type: Some("GPT 基本数据分区".to_string()),
        partition_table_style: Some("GPT".to_string()),
        partition_type_id: Some("{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}".to_string()),
        encryption: None,
        is_system: false,
        is_boot: false,
    });
    let opener = MockOpener::new(data.clone(), SECTOR);
    let cancel = AtomicBool::new(false);
    let expected_partition = partition_config.partition.clone().unwrap();
    let result = run_mock_task(
        &partition_config,
        &opener,
        &cancel,
        vec![expected_partition],
    );
    assert_eq!(result.state, TaskState::Completed);
    write(
        &result,
        &out.join("sample-v1.1-partition-completed.html"),
        &options,
    );

    // Failed: the device signals premature EOF halfway through.
    let opener = MockOpener::new(data.clone(), SECTOR).with_behavior(MockBehavior {
        eof_at: Some((data.len() / 2) as u64),
        ..Default::default()
    });
    let cancel = AtomicBool::new(false);
    let result = run_mock_task(&config, &opener, &cancel, Vec::new());
    assert_eq!(result.state, TaskState::Failed);
    write(&result, &out.join("sample-failed.html"), &options);

    // Cancelled: the mock device flips the shared cancel flag after one third.
    let flag = Arc::new(AtomicBool::new(false));
    let opener = MockOpener::new(data, SECTOR).with_behavior(MockBehavior {
        cancel_at: Some((1024 * 1024, flag.clone())),
        ..Default::default()
    });
    let result = run_mock_task(&config, &opener, &flag, Vec::new());
    assert_eq!(result.state, TaskState::Cancelled);
    write(&result, &out.join("sample-cancelled.html"), &options);

    println!("示例报告已写入 {}", out.display());
}

fn run_mock_task(
    config: &HashTaskConfig,
    opener: &MockOpener,
    cancel: &AtomicBool,
    partitions: Vec<PartitionInfo>,
) -> diskhash_core::task::TaskResult {
    run_hash_task_with_confirmation(
        config,
        opener,
        cancel,
        &mut |_| {},
        &mut |_| false,
        &mut |_| Ok(partitions.clone()),
    )
}

fn write(result: &diskhash_core::task::TaskResult, path: &Path, options: &ReportOptions) {
    generate_and_write(result, path, options).expect("write report sample");
    println!("  {}", path.display());
}
