//! Emit a build timestamp for the report / version output.

use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=DISKHASH_BUILD_EPOCH={secs}");
    #[cfg(windows)]
    embed_icon();
}

#[cfg(windows)]
fn embed_icon() {
    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let icon = manifest_dir.join("../../assets/logo.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    assert!(
        icon.is_file(),
        "missing application icon: {}",
        icon.display()
    );

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let rc_path = out_dir.join("diskhash.rc");
    let res_path = out_dir.join("diskhash.res");
    let mut rc = File::create(&rc_path).expect("create generated resource script");
    writeln!(rc, "1 ICON \"{}\"", icon.display()).expect("write generated resource script");
    drop(rc);

    let output = std::process::Command::new("rc.exe")
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .output()
        .expect(
            "run rc.exe; build through scripts\\cargo.cmd so the MSVC environment is available",
        );
    if !output.status.success() {
        panic!(
            "rc.exe failed ({}): stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    println!("cargo:rustc-link-arg={}", res_path.display());
}
