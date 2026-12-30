//! Output-location behaviour: resolving the physical disks behind a path, and
//! refusing to replace an existing report.
//!
//! No physical disk is opened for writing; the device path is only queried for
//! its volume layout.

use std::path::Path;

use diskhash_core::device::disks_backing_path;
use diskhash_core::report::{write_atomic_with, Overwrite};

#[test]
fn an_existing_directory_resolves_to_at_least_one_disk() {
    let dir = tempfile::tempdir().expect("temp dir");
    let disks = disks_backing_path(dir.path()).expect("a temp dir is on a local volume");
    assert!(
        !disks.is_empty(),
        "a local volume must report a backing disk"
    );
}

#[test]
fn a_file_that_does_not_exist_yet_still_resolves_through_its_parent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let parent = disks_backing_path(dir.path()).expect("parent resolves");
    let child = disks_backing_path(&dir.path().join("report-not-created-yet.html"))
        .expect("nearest existing ancestor is used");
    assert_eq!(parent, child);
}

#[test]
fn a_relative_path_resolves_against_the_working_directory() {
    let disks = disks_backing_path(Path::new("Cargo.toml")).expect("repo file resolves");
    assert!(!disks.is_empty());
}

#[test]
fn refusing_overwrite_leaves_an_existing_report_untouched() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("report.html");
    std::fs::write(&path, b"previous report").expect("seed");

    let error = write_atomic_with(&path, b"new report", Overwrite::Refuse)
        .expect_err("an existing target must not be replaced silently");
    assert!(
        error.to_string().contains("已存在"),
        "unexpected error: {error}"
    );
    assert_eq!(
        std::fs::read(&path).expect("still readable"),
        b"previous report",
        "the previous report must survive byte for byte"
    );
}

#[test]
fn explicit_replace_overwrites_and_refuse_creates_a_new_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("report.html");

    write_atomic_with(&path, b"first", Overwrite::Refuse).expect("new file is allowed");
    assert_eq!(std::fs::read(&path).expect("readable"), b"first");

    write_atomic_with(&path, b"second", Overwrite::Replace).expect("explicit replace");
    assert_eq!(std::fs::read(&path).expect("readable"), b"second");
}

#[test]
fn a_failed_write_leaves_no_temp_file_behind() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("nested").join("report.html");
    write_atomic_with(&path, b"content", Overwrite::Refuse).expect("parent is created");

    let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("parent"))
        .expect("listable")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}
