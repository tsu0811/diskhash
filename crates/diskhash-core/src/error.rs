//! Unified error types for DiskHash.

use serde::{Deserialize, Serialize};

/// Coarse failure category. Used for exit codes, report display and JSON output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// Insufficient privileges to open the device.
    PermissionDenied,
    /// The device does not exist / cannot be found.
    DeviceNotFound,
    /// Generic failure while opening the device.
    DeviceOpen,
    /// Device length / geometry query failed.
    CapacityQuery,
    /// Device reports zero (or invalid) length.
    ZeroLength,
    /// A read operation failed (I/O error, CRC error, ...).
    ReadFailed,
    /// The device ended before the full target range was read.
    PrematureEof,
    /// The device was disconnected / removed while reading.
    DeviceDisconnected,
    /// Re-opened identity does not match the snapshot frozen at task creation.
    DeviceIdentityMismatch,
    /// Re-opened identity lacks enough usable evidence to confirm the device.
    DeviceIdentityIndeterminate,
    /// The partition geometry/type no longer matches the frozen task target.
    PartitionLayoutChanged,
    /// The partition layout could not be re-read before starting the task.
    PartitionLayoutUnverified,
    /// Invalid argument supplied by the caller.
    InvalidArgument,
    /// Hash engine failure (should be practically impossible).
    HashEngine,
    /// Report could not be serialized or written.
    ReportFailed,
    /// The task was cancelled by the user.
    Cancelled,
    /// Internal invariant violation.
    Internal,
}

impl FailureKind {
    pub fn label_zh(&self) -> &'static str {
        match self {
            FailureKind::PermissionDenied => "权限不足",
            FailureKind::DeviceNotFound => "设备不存在",
            FailureKind::DeviceOpen => "设备打开失败",
            FailureKind::CapacityQuery => "容量查询失败",
            FailureKind::ZeroLength => "设备长度无效",
            FailureKind::ReadFailed => "读取失败",
            FailureKind::PrematureEof => "提前结束（EOF）",
            FailureKind::DeviceDisconnected => "设备断开",
            FailureKind::DeviceIdentityMismatch => "设备身份不一致",
            FailureKind::DeviceIdentityIndeterminate => "设备身份无法确认",
            FailureKind::PartitionLayoutChanged => "分区布局已变化",
            FailureKind::PartitionLayoutUnverified => "分区布局无法复核",
            FailureKind::InvalidArgument => "参数错误",
            FailureKind::HashEngine => "哈希引擎错误",
            FailureKind::ReportFailed => "报告生成失败",
            FailureKind::Cancelled => "用户取消",
            FailureKind::Internal => "内部错误",
        }
    }

    pub fn is_identity_rejection(self) -> bool {
        matches!(
            self,
            FailureKind::DeviceIdentityMismatch | FailureKind::DeviceIdentityIndeterminate
        )
    }
}

/// Serializable failure information attached to a task result / report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailureInfo {
    pub kind: FailureKind,
    pub message: String,
    /// Optional Win32 error code that caused the failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub win32_code: Option<u32>,
}

impl FailureInfo {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        FailureInfo {
            kind,
            message: message.into(),
            win32_code: None,
        }
    }

    pub fn with_code(mut self, code: u32) -> Self {
        self.win32_code = Some(code);
        self
    }
}

/// Errors raised while opening / reading a raw device.
#[derive(Debug, Clone, thiserror::Error)]
pub enum DeviceError {
    #[error("权限不足：无法访问设备（Win32 错误 {code}）{detail}")]
    PermissionDenied { code: u32, detail: String },

    #[error("设备不存在：{0}")]
    NotFound(String),

    #[error("设备打开失败（Win32 错误 {code}）：{detail}")]
    OpenFailed { code: u32, detail: String },

    #[error("设备容量查询失败（Win32 错误 {code}）：{detail}")]
    CapacityQuery { code: u32, detail: String },

    #[error("设备报告的长度为零或无效")]
    ZeroLength,

    #[error("读取失败（偏移 {offset}，请求 {requested} 字节，Win32 错误 {code}）：{detail}")]
    ReadFailed {
        offset: u64,
        requested: u64,
        code: u32,
        detail: String,
    },

    #[error("提前结束：目标 {expected} 字节，仅成功读取 {actual} 字节")]
    PrematureEof { expected: u64, actual: u64 },

    #[error("设备断开（Win32 错误 {code}）：{detail}")]
    Disconnected { code: u32, detail: String },

    #[error("无效的设备选择器：{0}")]
    InvalidDeviceSelector(String),

    #[error("不支持的操作：{0}")]
    Unsupported(String),

    #[error("任务已取消")]
    Cancelled,
}

impl DeviceError {
    pub fn kind(&self) -> FailureKind {
        match self {
            DeviceError::PermissionDenied { .. } => FailureKind::PermissionDenied,
            DeviceError::NotFound(_) => FailureKind::DeviceNotFound,
            DeviceError::OpenFailed { .. } => FailureKind::DeviceOpen,
            DeviceError::CapacityQuery { .. } => FailureKind::CapacityQuery,
            DeviceError::ZeroLength => FailureKind::ZeroLength,
            DeviceError::ReadFailed { .. } => FailureKind::ReadFailed,
            DeviceError::PrematureEof { .. } => FailureKind::PrematureEof,
            DeviceError::Disconnected { .. } => FailureKind::DeviceDisconnected,
            DeviceError::InvalidDeviceSelector(_) => FailureKind::InvalidArgument,
            DeviceError::Unsupported(_) => FailureKind::Internal,
            DeviceError::Cancelled => FailureKind::Cancelled,
        }
    }

    pub fn win32_code(&self) -> Option<u32> {
        match self {
            DeviceError::PermissionDenied { code, .. }
            | DeviceError::OpenFailed { code, .. }
            | DeviceError::CapacityQuery { code, .. }
            | DeviceError::ReadFailed { code, .. }
            | DeviceError::Disconnected { code, .. } => Some(*code),
            _ => None,
        }
    }

    pub fn to_failure_info(&self) -> FailureInfo {
        FailureInfo {
            kind: self.kind(),
            message: self.to_string(),
            win32_code: self.win32_code(),
        }
    }
}

/// Errors raised before / around the task (argument handling, enumeration).
#[derive(Debug, Clone, thiserror::Error)]
pub enum CoreError {
    #[error("无效的设备选择器：{0}")]
    InvalidDeviceSelector(String),

    #[error("物理磁盘枚举失败：{0}")]
    EnumerationFailed(String),

    #[error("未找到物理磁盘 {0}")]
    DeviceNotFound(u32),

    #[error("设备错误：{0}")]
    Device(#[from] DeviceError),

    #[error("无效参数：{0}")]
    InvalidArgument(String),

    #[error("内部错误：{0}")]
    Internal(String),

    #[error("分区布局查询失败：{0}")]
    PartitionQuery(String),
}

/// Errors raised while producing / writing a report.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ReportError {
    #[error("报告序列化失败：{0}")]
    Serialize(String),

    #[error("报告写入失败：{0}")]
    Io(String),

    #[error("报告目标已存在：{0}")]
    Exists(String),
}

impl ReportError {
    pub fn to_failure_info(&self) -> FailureInfo {
        FailureInfo::new(FailureKind::ReportFailed, self.to_string())
    }
}
