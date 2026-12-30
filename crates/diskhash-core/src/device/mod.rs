//! Physical disk discovery, identity and the raw block device abstraction.

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, DeviceError};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    disks_backing_path, enumerate_devices, enumerate_partitions, is_elevated, system_disk_number,
    windows_version, VolumeError, WindowsDeviceOpener, WindowsVersion,
};

#[cfg(any(test, feature = "mock"))]
pub mod mock;

/// A physical disk identity. The number maps to `\\.\PhysicalDriveN`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeviceId {
    pub number: u32,
}

impl DeviceId {
    pub fn new(number: u32) -> Self {
        DeviceId { number }
    }

    /// The Win32 device path used for opening and display.
    pub fn physical_path(&self) -> String {
        format!(r"\\.\PhysicalDrive{}", self.number)
    }

    /// Parse a strict device selector.
    ///
    /// Accepted forms: `2`, `PhysicalDrive2`, `\\.\PhysicalDrive2`, `\\?\PhysicalDrive2`.
    /// Anything else (drive letters, file paths, volume GUIDs) is rejected so that
    /// arbitrary user input can never be turned into a device path.
    pub fn parse(selector: &str) -> Result<Self, CoreError> {
        let trimmed = selector.trim();
        let rest = trimmed
            .strip_prefix(r"\\.\")
            .or_else(|| trimmed.strip_prefix(r"\\?\"))
            .unwrap_or(trimmed);

        let prefix = "PhysicalDrive";
        let digits = match rest.get(..prefix.len()) {
            Some(p) if p.eq_ignore_ascii_case(prefix) => &rest[prefix.len()..],
            _ => rest,
        };

        let invalid = || CoreError::InvalidDeviceSelector(selector.to_string());
        if digits.is_empty() || digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        let number: u64 = digits.parse().map_err(|_| invalid())?;
        if number > u32::MAX as u64 {
            return Err(invalid());
        }
        Ok(DeviceId {
            number: number as u32,
        })
    }
}

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.physical_path())
    }
}

/// A snapshot of the device identity obtained while it was open.
///
/// Fields that the driver does not provide are `None`; they are never guessed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSnapshot {
    pub device_number: u32,
    /// `\\.\PhysicalDriveN`
    pub device_path: String,
    /// SetupAPI interface path (`\\?\scsi#disk...`), when known.
    pub interface_path: Option<String>,
    pub model: Option<String>,
    pub vendor: Option<String>,
    pub serial: Option<String>,
    /// Windows PnP device instance ID, when the platform can report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pnp_instance_id: Option<String>,
    pub size_bytes: u64,
    pub logical_sector_size: Option<u32>,
    pub physical_sector_size: Option<u32>,
    pub bus_type: Option<String>,
    /// Raw `STORAGE_DEVICE_DESCRIPTOR.DeviceType` value, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_type: Option<u32>,
    pub removable: Option<bool>,
    pub is_system_disk: Option<bool>,
    /// `complete` or `partial`.
    pub info_status: String,
    /// Extra note, e.g. why only partial information is available.
    pub info_note: Option<String>,
}

impl DeviceSnapshot {
    pub fn unknown(device: &DeviceId) -> Self {
        DeviceSnapshot {
            device_number: device.number,
            device_path: device.physical_path(),
            interface_path: None,
            model: None,
            vendor: None,
            serial: None,
            pnp_instance_id: None,
            size_bytes: 0,
            logical_sector_size: None,
            physical_sector_size: None,
            bus_type: None,
            device_type: None,
            removable: None,
            is_system_disk: None,
            info_status: "partial".to_string(),
            info_note: Some("设备信息不可用".to_string()),
        }
    }

    pub fn display_model(&self) -> &str {
        self.model.as_deref().unwrap_or("未知型号")
    }

    pub fn is_complete_info(&self) -> bool {
        self.info_status == "complete"
    }
}

/// Result of comparing the task-creation snapshot with the device identity
/// re-read through the handle that will perform the read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityVerdict {
    Match,
    Mismatch,
    Indeterminate,
}

impl IdentityVerdict {
    pub fn label_zh(self) -> &'static str {
        match self {
            IdentityVerdict::Match => "身份一致",
            IdentityVerdict::Mismatch => "身份不一致",
            IdentityVerdict::Indeterminate => "身份无法确认",
        }
    }
}

/// Structured identity comparison, including the evidence used for the
/// verdict. Missing fields are recorded as missing, never as a mismatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityCheckResult {
    pub verdict: IdentityVerdict,
    pub reasons: Vec<String>,
    /// Reliable identifiers that were present on both sides and matched.
    #[serde(default)]
    pub reliable_fields: Vec<String>,
}

impl IdentityCheckResult {
    pub fn is_match(&self) -> bool {
        self.verdict == IdentityVerdict::Match
    }
}

/// Compare only fields that are available on both sides.
///
/// Serial number and PnP instance ID are the reliable identifiers. A match on
/// either one is sufficient for [`IdentityVerdict::Match`], and any present
/// mismatch on either one is [`IdentityVerdict::Mismatch`]. Model, capacity,
/// vendor, bus, sector sizes and removable/device type are diagnostic only:
/// they can never turn a weak-only comparison into a match. `interface_path`
/// is deliberately excluded because it is a re-enumerable location rather
/// than a stable device property.
pub fn compare_identity(expected: &DeviceSnapshot, actual: &DeviceSnapshot) -> IdentityCheckResult {
    let mut reasons = Vec::new();
    let mut mismatch = false;
    let mut reliable_matches = Vec::new();
    let mut reliable_missing = Vec::new();

    if expected.device_number != actual.device_number {
        mismatch = true;
        reasons.push(format!(
            "设备编号不一致：选择时为 PhysicalDrive{}，打开后为 PhysicalDrive{}",
            expected.device_number, actual.device_number
        ));
    }

    if expected.size_bytes != 0 && actual.size_bytes != 0 {
        if expected.size_bytes == actual.size_bytes {
            reasons.push(format!("容量一致：{} 字节", actual.size_bytes));
        } else {
            mismatch = true;
            reasons.push(format!(
                "容量不一致：选择时为 {} 字节，打开后为 {} 字节",
                expected.size_bytes, actual.size_bytes
            ));
        }
    } else {
        reasons.push("容量不可用：无法用容量核对身份".to_string());
    }

    match (
        reliable_value(&expected.serial),
        reliable_value(&actual.serial),
    ) {
        (Some(left), Some(right)) if left.eq_ignore_ascii_case(right) => {
            reliable_matches.push("序列号".to_string());
            reasons.push("序列号一致（可靠标识）".to_string());
        }
        (Some(left), Some(right)) => {
            mismatch = true;
            reasons.push(format!(
                "序列号不一致：选择时为「{left}」，打开后为「{right}」"
            ));
        }
        (Some(_), None) => {
            reliable_missing.push("序列号".to_string());
            reasons.push("序列号不可用：打开后未提供，不能单独确认身份".to_string());
        }
        (None, Some(_)) => {
            reliable_missing.push("序列号".to_string());
            reasons.push("序列号不可用：任务创建时未提供，不能单独确认身份".to_string());
        }
        (None, None) => reasons.push("序列号不可用（不视为不匹配）".to_string()),
    }

    match (
        reliable_value(&expected.pnp_instance_id),
        reliable_value(&actual.pnp_instance_id),
    ) {
        (Some(left), Some(right)) if left.eq_ignore_ascii_case(right) => {
            reliable_matches.push("PnP 实例 ID".to_string());
            reasons.push("PnP 实例 ID 一致（可靠标识）".to_string());
        }
        (Some(left), Some(right)) => {
            mismatch = true;
            reasons.push(format!(
                "PnP 实例 ID 不一致：选择时为「{left}」，打开后为「{right}」"
            ));
        }
        (Some(_), None) => {
            reliable_missing.push("PnP 实例 ID".to_string());
            reasons.push("PnP 实例 ID 不可用：打开后未提供，不能单独确认身份".to_string());
        }
        (None, Some(_)) => {
            reliable_missing.push("PnP 实例 ID".to_string());
            reasons.push("PnP 实例 ID 不可用：任务创建时未提供，不能单独确认身份".to_string());
        }
        (None, None) => reasons.push("PnP 实例 ID 不可用（不视为不匹配）".to_string()),
    }

    compare_optional(
        "型号",
        &expected.model,
        &actual.model,
        &mut reasons,
        &mut mismatch,
    );
    compare_optional(
        "厂商",
        &expected.vendor,
        &actual.vendor,
        &mut reasons,
        &mut mismatch,
    );
    compare_optional(
        "总线类型",
        &expected.bus_type,
        &actual.bus_type,
        &mut reasons,
        &mut mismatch,
    );
    compare_optional(
        "逻辑扇区大小",
        &expected.logical_sector_size,
        &actual.logical_sector_size,
        &mut reasons,
        &mut mismatch,
    );
    compare_optional(
        "物理扇区大小",
        &expected.physical_sector_size,
        &actual.physical_sector_size,
        &mut reasons,
        &mut mismatch,
    );
    compare_optional(
        "设备类型",
        &expected.device_type,
        &actual.device_type,
        &mut reasons,
        &mut mismatch,
    );
    compare_optional(
        "可移动属性",
        &expected.removable,
        &actual.removable,
        &mut reasons,
        &mut mismatch,
    );

    let verdict = if mismatch {
        IdentityVerdict::Mismatch
    } else if !reliable_matches.is_empty() {
        IdentityVerdict::Match
    } else {
        IdentityVerdict::Indeterminate
    };
    if verdict == IdentityVerdict::Match {
        reasons.insert(
            0,
            format!("身份一致：可靠标识匹配（{}）", reliable_matches.join("、")),
        );
    } else if verdict == IdentityVerdict::Indeterminate {
        reasons.insert(
            0,
            if reliable_missing.is_empty() {
                "没有可比较的可靠标识（序列号/PnP 实例 ID）；弱字段不足以确认设备身份".to_string()
            } else {
                format!(
                    "可靠标识缺失或不完整（{}）；弱字段不足以确认设备身份",
                    reliable_missing.join("、")
                )
            },
        );
    }
    IdentityCheckResult {
        verdict,
        reasons,
        reliable_fields: reliable_matches,
    }
}

fn compare_optional<T: PartialEq + std::fmt::Display>(
    label: &str,
    expected: &Option<T>,
    actual: &Option<T>,
    reasons: &mut Vec<String>,
    mismatch: &mut bool,
) {
    match (expected, actual) {
        (Some(left), Some(right)) if left == right => {
            reasons.push(format!("{label}一致：{right}"));
        }
        (Some(left), Some(right)) => {
            *mismatch = true;
            reasons.push(format!(
                "{label}不一致：选择时为「{left}」，打开后为「{right}」"
            ));
        }
        _ => reasons.push(format!("{label}不可用：无法用该字段核对身份")),
    }
}

fn reliable_value(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// A physical partition range as reported by Windows.
///
/// Field names and meanings are shared verbatim with the GUI. Missing
/// attributes stay `None`; callers must render them as unknown rather than
/// guessing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionInfo {
    /// Partition number reported by the driver (1-based).
    pub index: u32,
    pub offset_bytes: u64,
    pub length_bytes: u64,
    pub drive_letter: Option<char>,
    pub label: Option<String>,
    pub file_system: Option<String>,
    /// Human-readable type, e.g. `GPT 基本数据分区` or `MBR 0x07`.
    pub partition_type: Option<String>,
    /// Raw partition table style reported by Windows (`GPT` or `MBR`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_table_style: Option<String>,
    /// Raw type identifier: GPT type GUID or MBR type byte such as `0x07`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_type_id: Option<String>,
    /// `BitLocker`, `LUKS1`, or `LUKS2` when a known header signature exists.
    pub encryption: Option<String>,
    pub is_system: bool,
    pub is_boot: bool,
}

impl PartitionInfo {
    pub fn display_title(&self) -> String {
        let mut text = match self.drive_letter {
            Some(letter) => format!("{letter}:"),
            None => format!("分区 {}", self.index),
        };
        if let Some(label) = self.label.as_deref().filter(|label| !label.is_empty()) {
            text.push_str("  ");
            text.push_str(label);
        }
        text
    }

    pub fn table_style(&self) -> &str {
        self.partition_table_style.as_deref().unwrap_or_else(|| {
            match self.partition_type.as_deref() {
                Some(kind) if kind.starts_with("GPT") => "GPT",
                Some(kind) if kind.starts_with("MBR") => "MBR",
                _ => "未知",
            }
        })
    }
}

/// A device that can be read sequentially from offset 0.
///
/// Implementations are used by exactly one worker thread. `read_at` returns the
/// number of bytes actually read; a return value of `0` before the target range
/// is exhausted must be treated as premature EOF by the task runner.
pub trait BlockDevice: Send {
    /// Total device length in bytes (queried from the operating system).
    fn length(&self) -> u64;
    /// Logical sector size used for I/O alignment. `1` means no alignment constraint.
    fn sector_size(&self) -> u32;
    /// Read up to `buf.len()` bytes at `offset`.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, DeviceError>;
}

/// Opens a physical device and re-queries its identity.
pub trait DeviceOpener: Send + Sync {
    fn open(&self, id: &DeviceId) -> Result<OpenedDevice, DeviceError>;
}

pub struct OpenedDevice {
    pub device: Box<dyn BlockDevice>,
    pub snapshot: DeviceSnapshot,
}

#[cfg(not(windows))]
mod unsupported {
    use super::*;

    /// Fallback implementation for non-Windows builds (tests / documentation).
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct WindowsVersion {
        pub major: u32,
        pub minor: u32,
        pub build: u32,
        pub product: String,
    }

    impl WindowsVersion {
        pub fn display(&self) -> String {
            format!(
                "{}（{}.{}.{}）",
                self.product, self.major, self.minor, self.build
            )
        }
    }

    pub fn enumerate_devices() -> Result<Vec<DeviceSnapshot>, CoreError> {
        Err(CoreError::EnumerationFailed(
            "DiskHash 仅支持 Windows".to_string(),
        ))
    }

    pub fn enumerate_partitions(_device_number: u32) -> Result<Vec<PartitionInfo>, CoreError> {
        Err(CoreError::PartitionQuery(
            "当前平台不支持分区枚举".to_string(),
        ))
    }

    pub fn is_elevated() -> bool {
        false
    }

    pub fn system_disk_number() -> Option<u32> {
        None
    }

    pub fn windows_version() -> WindowsVersion {
        WindowsVersion {
            major: 0,
            minor: 0,
            build: 0,
            product: "非 Windows 平台".to_string(),
        }
    }

    pub struct WindowsDeviceOpener;

    impl DeviceOpener for WindowsDeviceOpener {
        fn open(&self, _id: &DeviceId) -> Result<OpenedDevice, DeviceError> {
            Err(DeviceError::Unsupported(
                "DiskHash 仅支持 Windows".to_string(),
            ))
        }
    }
}

#[cfg(not(windows))]
pub use unsupported::{
    enumerate_devices, enumerate_partitions, is_elevated, system_disk_number, windows_version,
    WindowsDeviceOpener, WindowsVersion,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> DeviceSnapshot {
        crate::device::mock::MockOpener::new(vec![0u8; 4096], 512).snapshot()
    }

    #[test]
    fn parse_device_selectors() {
        for text in [
            "2",
            " PhysicalDrive2 ",
            r"\\.\PhysicalDrive2",
            r"\\?\PhysicalDrive2",
            "physicaldrive2",
        ] {
            assert_eq!(DeviceId::parse(text).unwrap().number, 2, "{text}");
        }
        assert_eq!(DeviceId::parse("0").unwrap().number, 0);
        assert_eq!(DeviceId::parse("4294967295").unwrap().number, u32::MAX);

        for bad in [
            "",
            "PhysicalDrive",
            "-1",
            "2a",
            r"C:\\.\PhysicalDrive2",
            r"\\.\C:",
            r"\\.\PhysicalDrive2\foo",
            "4294967296",
            r"\\.\Volume{0000}",
            "\\\\?\\C:\\x",
        ] {
            assert!(DeviceId::parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn physical_path_is_canonical() {
        assert_eq!(DeviceId::new(7).physical_path(), r"\\.\PhysicalDrive7");
        assert_eq!(DeviceId::new(7).to_string(), r"\\.\PhysicalDrive7");
    }

    #[test]
    fn reliable_identifiers_drive_match_and_mismatch() {
        let expected = snapshot();
        let actual = snapshot();
        let result = compare_identity(&expected, &actual);
        assert_eq!(result.verdict, IdentityVerdict::Match);
        assert!(result.reliable_fields.iter().any(|field| field == "序列号"));
        assert!(result
            .reliable_fields
            .iter()
            .any(|field| field == "PnP 实例 ID"));

        let mut serial_changed = actual.clone();
        serial_changed.serial = Some("DIFFERENT-SERIAL".to_string());
        assert_eq!(
            compare_identity(&expected, &serial_changed).verdict,
            IdentityVerdict::Mismatch
        );

        let mut pnp_changed = actual.clone();
        pnp_changed.pnp_instance_id = Some(r"DIFFERENT\PNP\0001".to_string());
        assert_eq!(
            compare_identity(&expected, &pnp_changed).verdict,
            IdentityVerdict::Mismatch
        );
    }

    #[test]
    fn weak_fields_alone_are_indeterminate() {
        let mut expected = snapshot();
        expected.serial = None;
        expected.pnp_instance_id = None;
        let result = compare_identity(&expected, &snapshot());
        assert_eq!(result.verdict, IdentityVerdict::Indeterminate);
        assert!(result.reliable_fields.is_empty());
    }

    #[test]
    fn pnp_identifier_is_compared_case_insensitively() {
        let mut expected = snapshot();
        let mut actual = snapshot();
        expected.pnp_instance_id = Some(r"scsi\disk&ven_test\0001".to_string());
        actual.pnp_instance_id = Some(r"SCSI\DISK&VEN_TEST\0001".to_string());
        let result = compare_identity(&expected, &actual);
        assert_eq!(result.verdict, IdentityVerdict::Match);
    }

    #[test]
    fn weak_field_conflict_still_rejects() {
        let expected = snapshot();
        let mut actual = snapshot();
        actual.model = Some("Different Disk".to_string());
        assert_eq!(
            compare_identity(&expected, &actual).verdict,
            IdentityVerdict::Mismatch
        );
    }
}
