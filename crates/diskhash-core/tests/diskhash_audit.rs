//! DiskHash 1.2.2 review cases. Copy to crates/diskhash-core/tests/diskhash_audit.rs.
//! scripts\cargo.cmd test --locked --offline -p diskhash-core --features mock --test diskhash_audit
//! All input comes from memory. No physical disks are opened.
#![cfg(feature = "mock")]

use std::sync::atomic::{AtomicBool, Ordering};

use diskhash_core::device::mock::{MockBehavior, MockOpener};
use diskhash_core::device::DeviceId;
use diskhash_core::hashing::Algorithm;
use diskhash_core::report::{build_report, render_html, ReportOptions};
use diskhash_core::task::{
    run_hash_task, HashTaskConfig, ReadErrorAction, ReadErrorClass, ReadErrorPolicy, TaskEvent,
    TaskResult, TaskState, MAX_READ_ERROR_RECORDS,
};

const MIB: u64 = 1 << 20;
const UNIT: u64 = 32 * 1024;

fn run(
    data: Vec<u8>,
    behavior: MockBehavior,
    block: u64,
    on_event: impl FnMut(TaskEvent),
    cancel: &AtomicBool,
) -> TaskResult {
    let opener = MockOpener::new(data, 512).with_behavior(behavior);
    let mut config = HashTaskConfig::new(DeviceId::new(9), vec![Algorithm::Sha256], block)
        .with_policy(ReadErrorPolicy::ZeroFillAndContinue)
        .with_min_read_unit(UNIT);
    config.expected_snapshot = Some(opener.snapshot());
    let mut emit = on_event;
    run_hash_task(&config, &opener, cancel, &mut emit)
}

fn simple(data: Vec<u8>, behavior: MockBehavior, block: u64) -> TaskResult {
    run(data, behavior, block, |_| {}, &AtomicBool::new(false))
}

fn first_sector_fault() -> MockBehavior {
    MockBehavior {
        bad_ranges: vec![(0, 512, 23)],
        ..Default::default()
    }
}

#[test]
fn fill_then_disconnect_has_no_completion_claim() {
    let behavior = MockBehavior {
        disconnect_at: Some(MIB),
        ..first_sector_fault()
    };
    let r = simple(vec![0x5a; 4 * MIB as usize], behavior, MIB);
    assert_eq!(r.state, TaskState::Failed);
    assert_eq!(r.bytes_processed(), MIB);
    assert_eq!(r.bytes_zero_filled, UNIT);
    assert!(r.hashes.is_empty());
    let html = render_html(&build_report(&r, &ReportOptions::default()));
    assert!(!html.contains("id=\"hash-0\""));
    assert!(!html.contains("（100%）"), "processed only 25%");
    assert!(!html.contains("本任务在零填充容错模式下完成"));
}

#[test]
fn cancelled_fill_decision_does_not_inflate_committed_ranges() {
    let cancel = AtomicBool::new(false);
    let r = run(
        vec![0x5a; MIB as usize],
        first_sector_fault(),
        MIB,
        |event| {
            if let TaskEvent::ReadError(error) = event {
                if error.action == ReadErrorAction::ZeroFill {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
        },
        &cancel,
    );
    assert_eq!(r.state, TaskState::Cancelled);
    assert!(r.hashes.is_empty());
    let recorded = r.unreadable_ranges.iter().map(|x| x.length).sum::<u64>();
    assert_eq!(recorded, r.bytes_zero_filled);
}

#[test]
fn policy_spelling_matches_existing_wire_format() {
    let p = ReadErrorPolicy::ZeroFillAndContinue;
    let encoded = serde_json::to_value(p).unwrap();
    assert_eq!(encoded.as_str(), Some("zero_fill_and_continue"));
    assert_eq!(encoded.as_str(), Some(p.as_str()));
}

#[test]
fn detailed_log_really_crosses_the_limit_without_retry_sleeps() {
    let behavior = MockBehavior {
        max_read: Some(512),
        ..Default::default()
    };
    let mut seen = 0_u64;
    let r = run(
        vec![0x5a; 4 * MIB as usize],
        behavior,
        4 * MIB,
        |event| {
            if let TaskEvent::ReadError(e) = event {
                assert_eq!(e.error_class, ReadErrorClass::PartialRead);
                seen += 1;
            }
        },
        &AtomicBool::new(false),
    );
    assert_eq!(r.state, TaskState::Completed);
    assert_eq!(seen, 8191);
    assert_eq!(r.read_errors.len(), MAX_READ_ERROR_RECORDS);
    assert_eq!(r.read_errors_omitted, seen - MAX_READ_ERROR_RECORDS as u64);
    assert_eq!(r.bytes_read, 4 * MIB);
    assert!(r.unreadable_ranges.is_empty());
}

#[test]
fn identical_bytes_can_have_different_read_coverage() {
    let healthy = simple(vec![0; MIB as usize], MockBehavior::default(), MIB);
    let filled = simple(vec![0; MIB as usize], first_sector_fault(), MIB);
    assert_eq!(healthy.state, TaskState::Completed);
    assert_eq!(filled.state, TaskState::CompletedWithZeroFill);
    assert_eq!(healthy.hashes[0].digest_hex, filled.hashes[0].digest_hex);
    assert_eq!(healthy.bytes_zero_filled, 0);
    assert_eq!(filled.bytes_zero_filled, UNIT);
    assert_ne!(healthy.unreadable_ranges, filled.unreadable_ranges);
}

// Proposed next-version behavior. Enable explicitly when evaluating a fixed grid.
#[test]
#[ignore = "requires the proposed fixed-grid recovery mode"]
fn fixed_grid_is_independent_of_io_size_even_in_the_final_block() {
    let start = 8 * MIB + 65536;
    for block_mib in [1, 3, 4, 8, 16, 32] {
        let behavior = MockBehavior {
            bad_ranges: vec![(start, 512, 23)],
            ..Default::default()
        };
        let r = simple(vec![0x5a; 11 * MIB as usize], behavior, block_mib * MIB);
        assert_eq!(r.state, TaskState::CompletedWithZeroFill);
        assert_eq!(r.unreadable_ranges.len(), 1);
        let region = r.unreadable_ranges[0];
        assert_eq!(
            (region.offset, region.length),
            (start, UNIT),
            "block={block_mib} MiB"
        );
        // Independently calculated over the specified bytes and fixed 32 KiB replacement.
        assert_eq!(
            r.hashes[0].digest_hex,
            "30904db1b3a879b1d679584407c81fddb2c148e15dbffbebd38fbbbfb17d919a"
        );
    }
}
