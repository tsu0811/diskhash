//! DiskHash core library.
//!
//! All device access, hashing, task control and report generation lives here.
//! The GUI and CLI adapters in `diskhash-app` are thin frontends over this crate.

pub mod device;
pub mod error;
pub mod hashing;
pub mod report;
pub mod task;
pub mod util;
