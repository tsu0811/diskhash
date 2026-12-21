//! Deterministic in-memory block device used by tests and simulations.
//!
//! This module is always compiled so integration tests can reuse it; the
//! production binary never instantiates it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::{BlockDevice, DeviceId, DeviceOpener, DeviceSnapshot, OpenedDevice};
use crate::error::DeviceError;

/// Scriptable device behaviour.
#[derive(Clone, Default)]
pub struct MockBehavior {
    /// Maximum bytes returned per read (simulates short reads).
    pub max_read: Option<usize>,
    /// Return `Ok(0)` for reads at/after this offset (premature EOF).
    pub eof_at: Option<u64>,
    /// Return `ERROR_DEVICE_NOT_CONNECTED` at/after this offset.
    pub disconnect_at: Option<u64>,
    /// Return a read error at/after this offset: `(offset, win32_code, message)`.
    pub fail_at: Option<(u64, u32, String)>,
    /// Fail only while the request is larger than this many bytes and covers
    /// the given absolute offset. Used to exercise split recovery.
    pub fail_above_len_at: Option<(u64, usize, u32, String)>,
    /// Fail the first request that covers this offset, then allow retries.
    pub fail_once_at: Option<(u64, Arc<AtomicBool>, u32, String)>,
    /// Byte ranges that always fail with the given Win32 code:
    /// `(start, length, win32_code)`. A read fails when it overlaps any byte
    /// of a range, so only splitting down to the range's own boundaries can
    /// isolate it — exactly how a physical bad sector behaves.
    pub bad_ranges: Vec<(u64, u64, u32)>,
    /// Simulate a slow synchronous read before returning.
    pub read_delay: Option<std::time::Duration>,
    /// Set cancellation when a read error is returned (retry-wait cancellation).
    pub cancel_on_error: Option<Arc<AtomicBool>>,
    /// Flip this flag once a read starts at/after the given offset (mid-task cancel).
    pub cancel_at: Option<(u64, Arc<AtomicBool>)>,
}

pub struct MockDevice {
    pub data: Vec<u8>,
    pub length: u64,
    pub sector_size: u32,
    pub behavior: MockBehavior,
    pub reads: u64,
}

impl BlockDevice for MockDevice {
    fn length(&self) -> u64 {
        self.length
    }

    fn sector_size(&self) -> u32 {
        self.sector_size.max(1)
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, DeviceError> {
        self.reads += 1;
        if let Some(delay) = self.behavior.read_delay {
            std::thread::sleep(delay);
        }
        if let Some((threshold, flag)) = &self.behavior.cancel_at {
            if offset >= *threshold {
                flag.store(true, Ordering::SeqCst);
            }
        }
        if let Some(limit) = self.behavior.eof_at {
            if offset >= limit {
                return Ok(0);
            }
        }
        if let Some(limit) = self.behavior.disconnect_at {
            if offset >= limit {
                return Err(DeviceError::Disconnected {
                    code: 1167,
                    detail: "测试：设备断开".to_string(),
                });
            }
        }
        if let Some((limit, code, message)) = &self.behavior.fail_at {
            if offset >= *limit {
                if let Some(flag) = &self.behavior.cancel_on_error {
                    flag.store(true, Ordering::SeqCst);
                }
                return Err(DeviceError::ReadFailed {
                    offset,
                    requested: buf.len() as u64,
                    code: *code,
                    detail: message.clone(),
                });
            }
        }
        if let Some((limit, max_len, code, message)) = &self.behavior.fail_above_len_at {
            let end = offset.saturating_add(buf.len() as u64);
            if offset <= *limit && *limit < end && buf.len() > *max_len {
                return Err(DeviceError::ReadFailed {
                    offset,
                    requested: buf.len() as u64,
                    code: *code,
                    detail: message.clone(),
                });
            }
        }
        for (start, length, code) in &self.behavior.bad_ranges {
            let range_end = start.saturating_add(*length);
            let read_end = offset.saturating_add(buf.len() as u64);
            if offset < range_end && *start < read_end {
                return Err(DeviceError::ReadFailed {
                    offset,
                    requested: buf.len() as u64,
                    code: *code,
                    detail: format!("测试：不可读扇区（{start} + {length}）"),
                });
            }
        }
        if let Some((target, fired, code, message)) = &self.behavior.fail_once_at {
            let end = offset.saturating_add(buf.len() as u64);
            if offset <= *target && *target < end && !fired.swap(true, Ordering::SeqCst) {
                return Err(DeviceError::ReadFailed {
                    offset,
                    requested: buf.len() as u64,
                    code: *code,
                    detail: message.clone(),
                });
            }
        }
        if offset >= self.data.len() as u64 {
            return Ok(0);
        }
        let available = (self.data.len() as u64 - offset) as usize;
        let mut take = available.min(buf.len());
        if let Some(cap) = self.behavior.max_read {
            take = take.min(cap);
        }
        let start = offset as usize;
        buf[..take].copy_from_slice(&self.data[start..start + take]);
        Ok(take)
    }
}

/// Opener that hands out a fresh [`MockDevice`] sharing the same data.
pub struct MockOpener {
    pub data: Vec<u8>,
    pub sector_size: u32,
    pub behavior: MockBehavior,
    pub device_number: u32,
    pub length_override: Option<u64>,
}

impl MockOpener {
    pub fn new(data: Vec<u8>, sector_size: u32) -> Self {
        MockOpener {
            data,
            sector_size: sector_size.max(1),
            behavior: MockBehavior::default(),
            device_number: 9,
            length_override: None,
        }
    }

    pub fn with_behavior(mut self, behavior: MockBehavior) -> Self {
        self.behavior = behavior;
        self
    }

    pub fn with_length_override(mut self, length: u64) -> Self {
        self.length_override = Some(length);
        self
    }

    pub fn snapshot(&self) -> DeviceSnapshot {
        let id = DeviceId::new(self.device_number);
        DeviceSnapshot {
            device_number: id.number,
            device_path: id.physical_path(),
            interface_path: Some(format!(r"\\?\mock#diskhash#{:04}", self.device_number)),
            model: Some("Mock Disk 3000".to_string()),
            vendor: Some("DiskHash Labs".to_string()),
            serial: Some("MOCK0000001".to_string()),
            pnp_instance_id: Some(format!(r"MOCK\DISKHASH\{:04}", self.device_number)),
            size_bytes: self.length_override.unwrap_or(self.data.len() as u64),
            logical_sector_size: Some(self.sector_size),
            physical_sector_size: Some(self.sector_size.max(4096)),
            bus_type: Some("Virtual".to_string()),
            device_type: Some(7),
            removable: Some(false),
            is_system_disk: Some(false),
            info_status: "complete".to_string(),
            info_note: None,
        }
    }
}

impl DeviceOpener for MockOpener {
    fn open(&self, _id: &DeviceId) -> Result<OpenedDevice, DeviceError> {
        Ok(OpenedDevice {
            device: Box::new(MockDevice {
                data: self.data.clone(),
                length: self.length_override.unwrap_or(self.data.len() as u64),
                sector_size: self.sector_size.max(1),
                behavior: self.behavior.clone(),
                reads: 0,
            }),
            snapshot: self.snapshot(),
        })
    }
}

/// Opener that always fails, for open-error tests.
pub struct FailingOpener {
    pub error: DeviceError,
}

impl Default for FailingOpener {
    fn default() -> Self {
        FailingOpener {
            error: DeviceError::OpenFailed {
                code: 5,
                detail: "模拟打开失败".to_string(),
            },
        }
    }
}

impl DeviceOpener for FailingOpener {
    fn open(&self, _id: &DeviceId) -> Result<OpenedDevice, DeviceError> {
        Err(self.error.clone())
    }
}

/// A deterministic pseudo-random byte pattern (stable across runs / machines).
pub fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u8
        })
        .collect()
}

/// Convenience: parse a device selector or panic (tests).
#[allow(dead_code)]
pub fn must_parse(selector: &str) -> DeviceId {
    DeviceId::parse(selector).expect("valid device selector")
}
