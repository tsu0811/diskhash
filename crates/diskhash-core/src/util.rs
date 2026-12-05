//! Small shared helpers: formatting, time, IDs, integer math.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat, Utc};

/// Format a byte count with binary units, e.g. `8.00 MiB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", UNITS[unit])
}

/// Human readable duration in Chinese, e.g. `1小时02分03秒`.
pub fn human_duration(d: Duration) -> String {
    let total = d.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}小时{minutes:02}分{seconds:02}秒")
    } else if minutes > 0 {
        format!("{minutes}分{seconds:02}秒")
    } else if total > 0 {
        format!("{seconds} 秒")
    } else {
        format!("{:.1} 秒", d.as_secs_f64())
    }
}

pub fn format_utc(ts: &DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn now_utc() -> DateTime<Utc> {
    Utc::now()
}

/// Fraction in `[0.0, 1.0]`.
pub fn fraction(bytes_read: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (bytes_read as f64 / total as f64).clamp(0.0, 1.0)
    }
}

/// Round `value` up to the next multiple of `align` (`align` must be > 0).
pub fn round_up(value: u64, align: u64) -> u64 {
    debug_assert!(align > 0);
    if align <= 1 {
        return value;
    }
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value.saturating_add(align - rem)
    }
}

fn random_u64() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    hasher.write_usize(&hasher as *const _ as usize);
    hasher.finish()
}

/// Generate a task id such as `DH-20261203-194500-1a2b3c4d`.
pub fn generate_task_id() -> String {
    let now = Utc::now();
    format!(
        "DH-{}-{:08x}",
        now.format("%Y%m%d-%H%M%S"),
        (random_u64() & 0xffff_ffff) as u32
    )
}

/// Best-effort host name for the report environment section.
pub fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_bytes_units() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.00 KiB");
        assert_eq!(human_bytes(8 * 1024 * 1024), "8.00 MiB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
        // > 2 TiB must not overflow and must format correctly.
        assert_eq!(human_bytes(3 * 1024_u64.pow(4)), "3.00 TiB");
    }

    #[test]
    fn fraction_clamps() {
        assert_eq!(fraction(0, 0), 0.0);
        assert_eq!(fraction(0, 100), 0.0);
        assert_eq!(fraction(50, 100), 0.5);
        assert_eq!(fraction(150, 100), 1.0);
        // Large capacities above 2 TiB.
        let total = 5 * 1024_u64.pow(4);
        assert!((fraction(total / 2, total) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn round_up_alignment() {
        assert_eq!(round_up(0, 512), 0);
        assert_eq!(round_up(1, 512), 512);
        assert_eq!(round_up(512, 512), 512);
        assert_eq!(round_up(513, 512), 1024);
        assert_eq!(round_up(1000, 1), 1000);
        assert_eq!(round_up(4096 * 1000 - 1, 4096), 4096 * 1000);
        assert_eq!(round_up(u64::MAX, 4096), u64::MAX);
    }

    #[test]
    fn task_id_format() {
        let id = generate_task_id();
        assert!(id.starts_with("DH-"));
        assert_eq!(id.len(), "DH-20261203-194500-1a2b3c4d".len());
    }
}
