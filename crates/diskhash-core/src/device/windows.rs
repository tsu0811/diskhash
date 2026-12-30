//! Windows implementation: physical disk enumeration, read-only raw device access.
//!
//! Design constraints (see doc/TECHNICAL_DESIGN.md):
//! * `GENERIC_READ` only - no write access is ever requested.
//! * No volume dismount, lock, flush or write IOCTL is ever issued.
//! * Device length comes from `IOCTL_DISK_GET_LENGTH_INFO` (fallback: geometry),
//!   never from `GetDiskFreeSpace`.
//! * Reading is synchronous, offset-addressed (`SetFilePointerEx` + `ReadFile`)
//!   on a single worker thread.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use serde::{Deserialize, Serialize};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE,
    DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SP_DEVINFO_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_DEVICE_NOT_CONNECTED,
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_DRIVE, ERROR_PATH_NOT_FOUND, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    ReadFile, SetFilePointerEx, FILE_ATTRIBUTE_NORMAL, FILE_BEGIN, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::SystemInformation::{GetWindowsDirectoryW, OSVERSIONINFOEXW};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::{BlockDevice, DeviceId, DeviceOpener, DeviceSnapshot, OpenedDevice, PartitionInfo};
use crate::error::{CoreError, DeviceError};

// ---------------------------------------------------------------------------
// Win32 constants / structs (stable, documented values).
// ---------------------------------------------------------------------------

const GENERIC_READ: u32 = 0x8000_0000;

const IOCTL_STORAGE_BASE: u32 = 0x2D;
const IOCTL_DISK_BASE: u32 = 0x07;
const IOCTL_VOLUME_BASE: u32 = 0x56;

const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
    (device_type << 16) | (access << 14) | (function << 2) | method
}

const IOCTL_DISK_GET_LENGTH_INFO: u32 = ctl_code(IOCTL_DISK_BASE, 0x0017, 0, 1);
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = ctl_code(IOCTL_DISK_BASE, 0x0028, 0, 0);
const IOCTL_DISK_GET_DRIVE_LAYOUT_EX: u32 = ctl_code(IOCTL_DISK_BASE, 0x0014, 0, 0);
const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = ctl_code(IOCTL_STORAGE_BASE, 0x0420, 0, 0);
const IOCTL_STORAGE_QUERY_PROPERTY: u32 = ctl_code(IOCTL_STORAGE_BASE, 0x0500, 0, 0);
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = ctl_code(IOCTL_VOLUME_BASE, 0x0000, 0, 0);

const STORAGE_DEVICE_PROPERTY: u32 = 0;
const STORAGE_ACCESS_ALIGNMENT_PROPERTY: u32 = 6;
const PROPERTY_STANDARD_QUERY: u32 = 0;

/// GUID_DEVINTERFACE_DISK {53f56307-b6bf-11d0-94f2-00a0c91efb8b}
const GUID_DEVINTERFACE_DISK: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x53f5_6307,
    data2: 0xb6bf,
    data3: 0x11d0,
    data4: [0x94, 0xf2, 0x00, 0xa0, 0xc9, 0x1e, 0xfb, 0x8b],
};

#[repr(C)]
#[allow(dead_code)]
struct StorageDeviceNumber {
    device_type: u32,
    device_number: u32,
    partition_number: u32,
}

#[repr(C)]
struct StoragePropertyQuery {
    property_id: u32,
    query_type: u32,
    additional_parameters: [u8; 1],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
struct DiskGeometry {
    cylinders: i64,
    media_type: u32,
    tracks_per_cylinder: u32,
    sectors_per_track: u32,
    bytes_per_sector: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
struct DiskGeometryEx {
    geometry: DiskGeometry,
    disk_size: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
struct StorageAccessAlignmentDescriptor {
    version: u32,
    size: u32,
    bytes_per_cache_line: u32,
    bytes_offset_for_cache_alignment: u32,
    bytes_per_logical_sector: u32,
    bytes_per_physical_sector: u32,
    bytes_offset_for_sector_alignment: u32,
}

/// Fixed prefix of STORAGE_DEVICE_DESCRIPTOR (the C struct ends with a flexible array).
#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
struct StorageDeviceDescriptorHeader {
    version: u32,
    size: u32,
    device_type: u8,
    device_type_modifier: u8,
    removable_media: u8,
    command_queueing: u8,
    vendor_id_offset: u32,
    product_id_offset: u32,
    product_revision_offset: u32,
    serial_number_offset: u32,
    bus_type: u32,
    raw_properties_length: u32,
}

#[link(name = "ntdll")]
extern "system" {
    fn RtlGetVersion(version_information: *mut OSVERSIONINFOEXW) -> i32;
}

// ---------------------------------------------------------------------------
// Public environment information
// ---------------------------------------------------------------------------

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

/// Real Windows version (RtlGetVersion is not affected by manifest compatibility shims).
pub fn windows_version() -> WindowsVersion {
    unsafe {
        let mut info = OSVERSIONINFOEXW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
            ..Default::default()
        };
        let status = RtlGetVersion(&mut info);
        if status != 0 {
            return WindowsVersion {
                major: 0,
                minor: 0,
                build: 0,
                product: "Windows（未知版本）".to_string(),
            };
        }
        let is_server = matches!(info.wProductType, 2 | 3);
        let product = if is_server {
            "Windows Server".to_string()
        } else if info.dwBuildNumber >= 22000 {
            "Windows 11".to_string()
        } else if info.dwMajorVersion == 10 {
            "Windows 10".to_string()
        } else if info.dwMajorVersion == 6 && info.dwMinorVersion == 3 {
            "Windows 8.1".to_string()
        } else if info.dwMajorVersion == 6 && info.dwMinorVersion == 2 {
            "Windows 8".to_string()
        } else if info.dwMajorVersion == 6 && info.dwMinorVersion == 1 {
            "Windows 7".to_string()
        } else {
            "Windows".to_string()
        };
        WindowsVersion {
            major: info.dwMajorVersion,
            minor: info.dwMinorVersion,
            build: info.dwBuildNumber,
            product,
        }
    }
}

/// Whether the current process token is elevated.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = zeroed();
        let mut returned: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut c_void,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// Device number of the physical disk that hosts the running Windows installation.
pub fn system_disk_number() -> Option<u32> {
    unsafe {
        let mut buffer = [0u16; 260];
        let len = GetWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32);
        if len == 0 || len as usize >= buffer.len() {
            return None;
        }
        let windows_dir = String::from_utf16_lossy(&buffer[..len as usize]);
        let drive = windows_dir.chars().next()?.to_ascii_uppercase();
        if !drive.is_ascii_alphabetic() {
            return None;
        }
        let volume = format!(r"\\.\{}:", drive);
        let handle = open_raw(&volume, 0)
            .or_else(|_| open_raw(&volume, GENERIC_READ))
            .ok()?;
        let number = query_device_number(handle);
        CloseHandle(handle);
        number
    }
}

// ---------------------------------------------------------------------------
// Volume → physical disk resolution
// ---------------------------------------------------------------------------

/// Why the physical disks behind a path could not be determined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeError {
    /// The path is not on a local volume (network share or unmapped device).
    NotLocal,
    /// The volume exists but could not be queried.
    Unavailable(String),
}

impl std::fmt::Display for VolumeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VolumeError::NotLocal => write!(f, "路径不在本地卷上"),
            VolumeError::Unavailable(detail) => write!(f, "{detail}"),
        }
    }
}

/// Physical disk numbers backing the volume that contains `path`.
///
/// The path does not have to exist: the nearest existing ancestor is used, so a
/// report file that has not been created yet still resolves. Drive letters are
/// deliberately not compared, because a directory mount point or a spanned
/// volume can put several physical disks behind one path.
pub fn disks_backing_path(path: &std::path::Path) -> Result<Vec<u32>, VolumeError> {
    let probe = resolve_for_volume(path).ok_or_else(|| {
        VolumeError::Unavailable(format!(
            "路径不存在且没有可用的上级目录：{}",
            path.display()
        ))
    })?;
    let wide = to_wide(&probe.to_string_lossy());
    let mut mount = [0u16; 264];
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(VolumeError::Unavailable(format!(
            "无法解析 {} 所在卷（Win32 错误 {code}：{}）",
            probe.display(),
            win32_message(code)
        )));
    }
    let len = mount
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(mount.len());
    let mount_path = String::from_utf16_lossy(&mount[..len]);
    let normalized = mount_path.strip_prefix(r"\\?\").unwrap_or(&mount_path);
    if normalized.starts_with(r"\\") {
        return Err(VolumeError::NotLocal);
    }
    // A mount point is a directory: its handle cannot answer volume IOCTLs, so
    // resolve it to the volume device path first. This also covers a folder
    // mount point, which has no drive letter of its own.
    let device_path = volume_device_path(normalized).ok_or_else(|| {
        VolumeError::Unavailable(format!("无法把挂载点 {normalized} 解析为卷设备路径"))
    })?;
    let handle = open_volume(&device_path).map_err(|code| {
        VolumeError::Unavailable(format!(
            "无法打开卷 {device_path}（Win32 错误 {code}：{}）",
            win32_message(code)
        ))
    })?;
    let disks = unsafe { query_volume_disks(handle) };
    unsafe { CloseHandle(handle) };
    disks
        .ok_or_else(|| VolumeError::Unavailable(format!("无法查询卷 {device_path} 的底层物理磁盘")))
}

/// Volume device path for a mount point, without the trailing separator.
fn volume_device_path(mount_point: &str) -> Option<String> {
    let wide = to_wide(mount_point);
    let mut name = [0u16; 128];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(wide.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    if ok != 0 {
        let len = name
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(name.len());
        let volume = String::from_utf16_lossy(&name[..len]);
        let trimmed = volume.trim_end_matches('\\');
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    // Fall back to the drive-letter form for a plain root such as `C:\`.
    let letter = mount_point.chars().next()?;
    if letter.is_ascii_alphabetic() && mount_point.len() <= 3 {
        return Some(format!(r"\\.\{letter}:"));
    }
    None
}

fn resolve_for_volume(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut current = Some(absolute.as_path());
    while let Some(candidate) = current {
        if candidate.exists() {
            return Some(candidate.to_path_buf());
        }
        current = candidate.parent();
    }
    None
}

fn open_volume(path: &str) -> Result<HANDLE, u32> {
    let wide = to_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(unsafe { GetLastError() })
    } else {
        Ok(handle)
    }
}

/// `VOLUME_DISK_EXTENTS` is a `u32` count, four bytes of padding for the
/// 8-byte alignment of `DISK_EXTENT`, then 24-byte extents whose first `u32` is
/// the disk number.
unsafe fn query_volume_disks(handle: HANDLE) -> Option<Vec<u32>> {
    const HEADER: usize = 8;
    const EXTENT: usize = 24;
    const MAX_EXTENTS: usize = 32;
    let mut buffer = [0u8; HEADER + EXTENT * MAX_EXTENTS];
    if ioctl_out(handle, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &mut buffer).is_ok() {
        let count = u32::from_ne_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]) as usize;
        let mut disks = Vec::new();
        for index in 0..count.min(MAX_EXTENTS) {
            let base = HEADER + index * EXTENT;
            disks.push(u32::from_ne_bytes([
                buffer[base],
                buffer[base + 1],
                buffer[base + 2],
                buffer[base + 3],
            ]));
        }
        if !disks.is_empty() {
            return Some(disks);
        }
    }
    query_device_number(handle).map(|number| vec![number])
}

// ---------------------------------------------------------------------------
// Device enumeration
// ---------------------------------------------------------------------------

/// Enumerate physical disks (not volumes / drive letters).
pub fn enumerate_devices() -> Result<Vec<DeviceSnapshot>, CoreError> {
    let system = system_disk_number();
    let mut candidates: Vec<Option<DeviceSnapshot>> = Vec::new();

    let mut interface_paths: Vec<(String, Option<String>)> = Vec::new();
    unsafe {
        let device_info_set = SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_DISK,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if device_info_set == -1isize {
            let code = GetLastError();
            return Err(CoreError::EnumerationFailed(format!(
                "SetupDiGetClassDevsW 失败（Win32 错误 {code}）"
            )));
        }

        let mut index: u32 = 0;
        loop {
            let mut interface_data: SP_DEVICE_INTERFACE_DATA = zeroed();
            interface_data.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(
                device_info_set,
                null(),
                &GUID_DEVINTERFACE_DISK,
                index,
                &mut interface_data,
            ) == 0
            {
                break;
            }
            index += 1;

            let mut required: u32 = 0;
            SetupDiGetDeviceInterfaceDetailW(
                device_info_set,
                &interface_data,
                null_mut(),
                0,
                &mut required,
                null_mut(),
            );
            if required == 0 {
                continue;
            }
            let mut buffer = vec![0u8; required as usize];
            let detail = buffer
                .as_mut_ptr()
                .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut device_info: SP_DEVINFO_DATA = zeroed();
            device_info.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(
                device_info_set,
                &interface_data,
                detail,
                required,
                null_mut(),
                &mut device_info,
            ) == 0
            {
                continue;
            }
            let path = wide_ptr_to_string((*detail).DevicePath.as_ptr());
            if !path.is_empty() {
                let pnp_instance_id = device_instance_id(device_info_set, &device_info);
                interface_paths.push((path, pnp_instance_id));
            }
        }
        SetupDiDestroyDeviceInfoList(device_info_set);
    }

    for (path, pnp_instance_id) in &interface_paths {
        candidates.push(probe_path(
            Some(path),
            path,
            None,
            system,
            pnp_instance_id.as_deref(),
        ));
    }

    if candidates.iter().all(Option::is_none) {
        // Fallback: controlled probing of PhysicalDrive numbers (never blindly trusted;
        // identity is re-queried through IOCTL before use).
        for number in 0..64u32 {
            let path = format!(r"\\.\PhysicalDrive{number}");
            candidates.push(probe_path(None, &path, Some(number), system, None));
        }
    }

    // Deduplicate by device number, keeping the richest snapshot.
    let mut by_number: BTreeMap<u32, DeviceSnapshot> = BTreeMap::new();
    for snapshot in candidates.into_iter().flatten() {
        match by_number.get(&snapshot.device_number) {
            Some(existing) if quality(existing) >= quality(&snapshot) => {}
            _ => {
                by_number.insert(snapshot.device_number, snapshot);
            }
        }
    }
    Ok(by_number.into_values().collect())
}

fn quality(snapshot: &DeviceSnapshot) -> (u8, u8, u8, u8) {
    (
        snapshot.is_complete_info() as u8,
        (snapshot.size_bytes > 0) as u8,
        snapshot.model.is_some() as u8,
        snapshot.serial.is_some() as u8,
    )
}

fn probe_path(
    interface_path: Option<&str>,
    open_path: &str,
    fallback_number: Option<u32>,
    system: Option<u32>,
    pnp_instance_id: Option<&str>,
) -> Option<DeviceSnapshot> {
    let (handle, partial_access) = open_for_query(open_path)?;
    let snapshot = unsafe {
        snapshot_from_handle(
            handle,
            interface_path,
            fallback_number,
            system,
            pnp_instance_id,
            partial_access,
        )
    };
    unsafe { CloseHandle(handle) };
    snapshot
}

/// Open a device for metadata queries. Falls back to zero-access mode when the
/// process lacks read permission, so the list still shows what the OS exposes.
fn open_for_query(path: &str) -> Option<(HANDLE, bool)> {
    match open_raw(path, GENERIC_READ) {
        Ok(handle) => Some((handle, false)),
        Err(code) if code == ERROR_ACCESS_DENIED => {
            open_raw(path, 0).ok().map(|handle| (handle, true))
        }
        Err(_) => None,
    }
}

unsafe fn snapshot_from_handle(
    handle: HANDLE,
    interface_path: Option<&str>,
    fallback_number: Option<u32>,
    system: Option<u32>,
    pnp_instance_id: Option<&str>,
    partial_access: bool,
) -> Option<DeviceSnapshot> {
    let number = query_device_number(handle).or(fallback_number)?;
    let mut notes: Vec<String> = Vec::new();
    if partial_access {
        notes.push("当前进程没有设备读取权限，部分信息不可用；请以管理员身份运行。".to_string());
    }

    let geometry = query_geometry(handle);
    let descriptor = query_descriptor(handle);
    let alignment = query_alignment(handle);

    let length = match query_length(handle) {
        Ok(length) => length,
        Err(error) => {
            notes.push(format!("容量查询：{error}"));
            geometry.map(|(_, size)| size).unwrap_or(0)
        }
    };

    let logical_sector_size = alignment
        .map(|(logical, _)| logical)
        .or_else(|| geometry.map(|(sector, _)| sector))
        .filter(|v| *v > 0);
    let physical_sector_size = alignment.map(|(_, physical)| physical).filter(|v| *v > 0);

    let model = descriptor.as_ref().and_then(|d| d.product.clone());
    let vendor = descriptor.as_ref().and_then(|d| d.vendor.clone());
    let serial = descriptor.as_ref().and_then(|d| d.serial.clone());
    let bus_type = descriptor.as_ref().map(|d| bus_type_name(d.bus_type));
    let device_type = descriptor.as_ref().map(|d| d.device_type as u32);
    let removable = descriptor.as_ref().map(|d| d.removable_media);

    if length == 0 && notes.is_empty() {
        notes.push("设备报告的长度为 0 或不可用".to_string());
    }
    let complete =
        length > 0 && logical_sector_size.is_some() && descriptor.is_some() && !partial_access;

    let info_note = if notes.is_empty() {
        None
    } else {
        Some(notes.join("；"))
    };

    Some(DeviceSnapshot {
        device_number: number,
        device_path: format!(r"\\.\PhysicalDrive{number}"),
        interface_path: interface_path.map(str::to_string),
        model,
        vendor,
        serial,
        pnp_instance_id: pnp_instance_id.map(str::to_string),
        size_bytes: length,
        logical_sector_size,
        physical_sector_size,
        bus_type,
        device_type,
        removable,
        is_system_disk: system.map(|disk| disk == number),
        info_status: if complete {
            "complete".to_string()
        } else {
            "partial".to_string()
        },
        info_note,
    })
}

// ---------------------------------------------------------------------------
// Read-only device opener and reader
// ---------------------------------------------------------------------------

pub struct WindowsDeviceOpener;

impl DeviceOpener for WindowsDeviceOpener {
    fn open(&self, id: &DeviceId) -> Result<OpenedDevice, DeviceError> {
        let path = id.physical_path();
        let handle = open_raw(&path, GENERIC_READ).map_err(|code| map_open_error(&path, code))?;

        let length = match unsafe { query_length(handle) } {
            Ok(length) => length,
            Err(error) => {
                unsafe { CloseHandle(handle) };
                return Err(error);
            }
        };
        if length == 0 {
            unsafe { CloseHandle(handle) };
            return Err(DeviceError::ZeroLength);
        }
        if length > i64::MAX as u64 {
            unsafe { CloseHandle(handle) };
            return Err(DeviceError::Unsupported(format!(
                "设备长度 {length} 超出支持范围"
            )));
        }

        let geometry = unsafe { query_geometry(handle) };
        let alignment = unsafe { query_alignment(handle) };
        let descriptor = unsafe { query_descriptor(handle) };
        let number = unsafe { query_device_number(handle) }.unwrap_or(id.number);
        // The raw `\\\\.\\PhysicalDriveN` handle does not expose its SetupAPI
        // instance path. Look it up by the number returned from the open
        // handle; if enumeration fails, the identity remains partial and the
        // task will require explicit confirmation when no reliable field is
        // available.
        let identity = enumerate_devices()
            .ok()
            .and_then(|disks| disks.into_iter().find(|disk| disk.device_number == number));
        let interface_path = identity
            .as_ref()
            .and_then(|disk| disk.interface_path.clone());
        let pnp_instance_id = identity
            .as_ref()
            .and_then(|disk| disk.pnp_instance_id.clone());

        let logical_sector_size = alignment
            .map(|(logical, _)| logical)
            .or_else(|| geometry.map(|(sector, _)| sector))
            .filter(|v| *v > 0);
        // I/O alignment: use the logical sector size; fall back to 512 (never 4096 by assumption).
        let io_sector_size = logical_sector_size.unwrap_or(512);
        let system = system_disk_number();

        let snapshot = DeviceSnapshot {
            device_number: number,
            device_path: format!(r"\\.\PhysicalDrive{number}"),
            interface_path,
            model: descriptor.as_ref().and_then(|d| d.product.clone()),
            vendor: descriptor.as_ref().and_then(|d| d.vendor.clone()),
            serial: descriptor.as_ref().and_then(|d| d.serial.clone()),
            pnp_instance_id,
            size_bytes: length,
            logical_sector_size,
            physical_sector_size: alignment.map(|(_, physical)| physical).filter(|v| *v > 0),
            bus_type: descriptor.as_ref().map(|d| bus_type_name(d.bus_type)),
            device_type: descriptor.as_ref().map(|d| d.device_type as u32),
            removable: descriptor.as_ref().map(|d| d.removable_media),
            is_system_disk: system.map(|disk| disk == number),
            info_status: if logical_sector_size.is_some() && descriptor.is_some() {
                "complete".to_string()
            } else {
                "partial".to_string()
            },
            info_note: if logical_sector_size.is_some() && descriptor.is_some() {
                None
            } else {
                Some("部分设备标识不可用".to_string())
            },
        };

        let device = WindowsDevice {
            handle,
            length,
            sector_size: io_sector_size,
        };
        Ok(OpenedDevice {
            device: Box::new(device),
            snapshot,
        })
    }
}

struct WindowsDevice {
    handle: HANDLE,
    length: u64,
    sector_size: u32,
}

// The handle is only ever used from the single worker thread that owns the device.
unsafe impl Send for WindowsDevice {}

impl Drop for WindowsDevice {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

impl BlockDevice for WindowsDevice {
    fn length(&self) -> u64 {
        self.length
    }

    fn sector_size(&self) -> u32 {
        self.sector_size
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, DeviceError> {
        if buf.is_empty() {
            return Ok(0);
        }
        if buf.len() > u32::MAX as usize {
            return Err(DeviceError::Unsupported(
                "单次读取长度超过 4 GiB".to_string(),
            ));
        }
        let distance = i64::try_from(offset)
            .map_err(|_| DeviceError::Unsupported(format!("读取偏移 {offset} 超出支持范围")))?;

        unsafe {
            if SetFilePointerEx(self.handle, distance, null_mut(), FILE_BEGIN) == 0 {
                let code = GetLastError();
                return Err(map_read_error(offset, buf.len() as u64, code));
            }
            let mut bytes_read: u32 = 0;
            if ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_read,
                null_mut(),
            ) == 0
            {
                let code = GetLastError();
                if code == 38 {
                    // ERROR_HANDLE_EOF
                    return Ok(0);
                }
                return Err(map_read_error(offset, buf.len() as u64, code));
            }
            Ok(bytes_read as usize)
        }
    }
}

// ---------------------------------------------------------------------------
// Win32 helpers
// ---------------------------------------------------------------------------

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn device_instance_id(
    device_info_set: HDEVINFO,
    device_info: &SP_DEVINFO_DATA,
) -> Option<String> {
    let mut required = 0u32;
    SetupDiGetDeviceInstanceIdW(device_info_set, device_info, null_mut(), 0, &mut required);
    if required == 0 {
        return None;
    }
    let mut buffer = vec![0u16; required as usize];
    if SetupDiGetDeviceInstanceIdW(
        device_info_set,
        device_info,
        buffer.as_mut_ptr(),
        required,
        &mut required,
    ) == 0
    {
        return None;
    }
    let value = wide_ptr_to_string(buffer.as_ptr());
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 32_768 && *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

/// Open a raw device path. `access` is 0 for query-only handles.
fn open_raw(path: &str, access: u32) -> Result<HANDLE, u32> {
    let wide = to_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(unsafe { GetLastError() })
    } else {
        Ok(handle)
    }
}

fn map_open_error(path: &str, code: u32) -> DeviceError {
    let message = win32_message(code);
    match code {
        ERROR_ACCESS_DENIED => DeviceError::PermissionDenied {
            code,
            detail: format!("{path}：{message}。请以管理员身份运行 DiskHash。"),
        },
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_DRIVE => {
            DeviceError::NotFound(format!("{path}（Win32 错误 {code}）"))
        }
        _ => DeviceError::OpenFailed {
            code,
            detail: format!("{path}：{message}"),
        },
    }
}

fn map_read_error(offset: u64, requested: u64, code: u32) -> DeviceError {
    let message = win32_message(code);
    match code {
        ERROR_DEVICE_NOT_CONNECTED => DeviceError::Disconnected {
            code,
            detail: message,
        },
        ERROR_ACCESS_DENIED => DeviceError::PermissionDenied {
            code,
            detail: message,
        },
        _ => DeviceError::ReadFailed {
            offset,
            requested,
            code,
            detail: message,
        },
    }
}

fn win32_message(code: u32) -> String {
    std::io::Error::from_raw_os_error(code as i32).to_string()
}

unsafe fn ioctl_out(handle: HANDLE, code: u32, out: &mut [u8]) -> Result<u32, u32> {
    let mut returned: u32 = 0;
    let ok = DeviceIoControl(
        handle,
        code,
        null(),
        0,
        out.as_mut_ptr().cast::<c_void>(),
        out.len() as u32,
        &mut returned,
        null_mut(),
    );
    if ok == 0 {
        Err(GetLastError())
    } else {
        Ok(returned)
    }
}

unsafe fn ioctl_query_property(
    handle: HANDLE,
    property_id: u32,
    out: &mut [u8],
) -> Result<u32, u32> {
    let query = StoragePropertyQuery {
        property_id,
        query_type: PROPERTY_STANDARD_QUERY,
        additional_parameters: [0],
    };
    let mut returned: u32 = 0;
    let ok = DeviceIoControl(
        handle,
        IOCTL_STORAGE_QUERY_PROPERTY,
        (&query as *const StoragePropertyQuery).cast::<c_void>(),
        size_of::<StoragePropertyQuery>() as u32,
        out.as_mut_ptr().cast::<c_void>(),
        out.len() as u32,
        &mut returned,
        null_mut(),
    );
    if ok == 0 {
        Err(GetLastError())
    } else {
        Ok(returned)
    }
}

unsafe fn query_device_number(handle: HANDLE) -> Option<u32> {
    query_device_number_and_partition(handle).map(|(number, _)| number)
}

unsafe fn query_length(handle: HANDLE) -> Result<u64, DeviceError> {
    let mut buffer = [0u8; 8];
    match ioctl_out(handle, IOCTL_DISK_GET_LENGTH_INFO, &mut buffer) {
        Ok(_) => {
            let length = i64::from_ne_bytes(buffer);
            if length <= 0 {
                Err(DeviceError::ZeroLength)
            } else {
                Ok(length as u64)
            }
        }
        Err(code) => {
            if let Some((_, size)) = query_geometry(handle) {
                if size > 0 {
                    return Ok(size);
                }
            }
            Err(DeviceError::CapacityQuery {
                code,
                detail: format!("IOCTL_DISK_GET_LENGTH_INFO 失败：{}", win32_message(code)),
            })
        }
    }
}

unsafe fn query_geometry(handle: HANDLE) -> Option<(u32, u64)> {
    let mut buffer = [0u8; 256];
    ioctl_out(handle, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &mut buffer).ok()?;
    let geometry: DiskGeometryEx = std::ptr::read_unaligned(buffer.as_ptr().cast());
    let sector = geometry.geometry.bytes_per_sector;
    let size = geometry.disk_size;
    if sector == 0 {
        None
    } else {
        Some((sector, size.max(0) as u64))
    }
}

unsafe fn query_alignment(handle: HANDLE) -> Option<(u32, u32)> {
    for size in [4096usize, 16 * 1024] {
        let mut buffer = vec![0u8; size];
        match ioctl_query_property(handle, STORAGE_ACCESS_ALIGNMENT_PROPERTY, &mut buffer) {
            Ok(returned) if returned as usize >= size_of::<StorageAccessAlignmentDescriptor>() => {
                let alignment: StorageAccessAlignmentDescriptor =
                    std::ptr::read_unaligned(buffer.as_ptr().cast());
                if alignment.bytes_per_logical_sector > 0 {
                    return Some((
                        alignment.bytes_per_logical_sector,
                        alignment.bytes_per_physical_sector,
                    ));
                }
                return None;
            }
            Ok(_) => return None,
            Err(code) if code == 122 || code == 234 => continue,
            Err(_) => return None,
        }
    }
    None
}

struct DescriptorInfo {
    vendor: Option<String>,
    product: Option<String>,
    serial: Option<String>,
    device_type: u8,
    bus_type: u32,
    removable_media: bool,
}

unsafe fn query_descriptor(handle: HANDLE) -> Option<DescriptorInfo> {
    for size in [4096usize, 16 * 1024] {
        let mut buffer = vec![0u8; size];
        match ioctl_query_property(handle, STORAGE_DEVICE_PROPERTY, &mut buffer) {
            Ok(returned) if returned as usize >= size_of::<StorageDeviceDescriptorHeader>() => {
                let header: StorageDeviceDescriptorHeader =
                    std::ptr::read_unaligned(buffer.as_ptr().cast());
                let limit = (returned as usize).min(buffer.len());
                return Some(DescriptorInfo {
                    vendor: descriptor_string(&buffer[..limit], header.vendor_id_offset),
                    product: descriptor_string(&buffer[..limit], header.product_id_offset),
                    serial: descriptor_string(&buffer[..limit], header.serial_number_offset),
                    device_type: header.device_type,
                    bus_type: header.bus_type,
                    removable_media: header.removable_media != 0,
                });
            }
            Ok(_) => return None,
            Err(code) if code == 122 || code == 234 => continue,
            Err(_) => return None,
        }
    }
    None
}

fn descriptor_string(buffer: &[u8], offset: u32) -> Option<String> {
    if offset == 0 {
        return None;
    }
    let start = offset as usize;
    if start >= buffer.len() {
        return None;
    }
    let bytes = &buffer[start..];
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]);
    let trimmed: String = text
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn bus_type_name(bus_type: u32) -> String {
    match bus_type {
        0 => "Unknown".to_string(),
        1 => "SCSI".to_string(),
        2 => "ATAPI".to_string(),
        3 => "ATA".to_string(),
        4 => "IEEE 1394".to_string(),
        5 => "SSA".to_string(),
        6 => "Fibre Channel".to_string(),
        7 => "USB".to_string(),
        8 => "RAID".to_string(),
        9 => "iSCSI".to_string(),
        10 => "SAS".to_string(),
        11 => "SATA".to_string(),
        12 => "SD".to_string(),
        13 => "MMC".to_string(),
        14 => "Virtual".to_string(),
        15 => "File Backed Virtual".to_string(),
        16 => "Storage Spaces".to_string(),
        17 => "NVMe".to_string(),
        18 => "SCM".to_string(),
        19 => "UFS".to_string(),
        other => format!("Unknown({other})"),
    }
}

// ---------------------------------------------------------------------------
// Partition layout (read-only metadata IOCTLs)
// ---------------------------------------------------------------------------

const PARTITION_STYLE_MBR: u32 = 0;
const PARTITION_STYLE_GPT: u32 = 1;
/// `DRIVE_LAYOUT_INFORMATION_EX`: style + count + 40-byte union.
const LAYOUT_HEADER: usize = 48;
/// `sizeof(PARTITION_INFORMATION_EX)` on x64.
const PARTITION_ENTRY_SIZE: usize = 144;
const LAYOUT_BUFFER_SIZE: usize = 256 * 1024;
const PARTITION_PROBE_BYTES: usize = 4096;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[repr(align(4096))]
struct AlignedProbe([u8; PARTITION_PROBE_BYTES]);

fn read_layout_u16(buffer: &[u8], offset: usize) -> Option<u16> {
    let bytes = buffer.get(offset..offset + 2)?;
    Some(u16::from_ne_bytes([bytes[0], bytes[1]]))
}

fn read_layout_u32(buffer: &[u8], offset: usize) -> Option<u32> {
    let bytes = buffer.get(offset..offset + 4)?;
    Some(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_layout_u64(buffer: &[u8], offset: usize) -> Option<u64> {
    let bytes = buffer.get(offset..offset + 8)?;
    Some(u64::from_ne_bytes(bytes.try_into().ok()?))
}

fn layout_guid(buffer: &[u8], offset: usize) -> Option<String> {
    let d1 = read_layout_u32(buffer, offset)?;
    let d2 = read_layout_u16(buffer, offset + 4)?;
    let d3 = read_layout_u16(buffer, offset + 6)?;
    let tail = buffer.get(offset + 8..offset + 16)?;
    Some(format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        d1, d2, d3, tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7]
    ))
}

fn layout_utf16(buffer: &[u8], offset: usize, chars: usize) -> Option<String> {
    let end = (offset + chars * 2).min(buffer.len());
    let mut units = Vec::with_capacity(chars);
    let mut cursor = offset;
    while cursor + 1 < end {
        let unit = u16::from_ne_bytes([buffer[cursor], buffer[cursor + 1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
        cursor += 2;
    }
    let text = String::from_utf16_lossy(&units).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn default_gpt_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "efi system partition"
            | "microsoft reserved partition"
            | "basic data partition"
            | "microsoft recovery partition"
            | "recovery partition"
            | "bios boot partition"
            | "linux filesystem"
            | "linux swap"
    )
}

/// Remove the GPT name suffix when Windows returns the standard English type
/// name. The Chinese type label already carries that information; a custom GPT
/// name is still preserved.
fn gpt_type_display(kind: &str, name: Option<String>) -> String {
    match name {
        Some(name) if !default_gpt_name(&name) => format!("{kind}「{name}」"),
        _ => kind.to_string(),
    }
}

fn gpt_type_name(guid: &str) -> String {
    match guid.to_ascii_uppercase().as_str() {
        "{C12A7328-F81F-11D2-BA4B-00A0C93EC93B}" => "GPT EFI 系统分区".to_string(),
        "{E3C9E316-0B5C-4DB8-817D-F92DF00215AE}" => "GPT Microsoft 保留分区".to_string(),
        "{EBD0A0A2-B9E5-4433-87C0-68B6B72699C7}" => "GPT 基本数据分区".to_string(),
        "{DE94BBA4-06D1-4D40-A16A-BFD50179D6AC}" => "GPT 恢复分区".to_string(),
        "{0FC63DAF-8483-4772-8E79-3D69D8477DE4}" => "GPT Linux 文件系统".to_string(),
        "{21686148-6449-6E6F-744E-656564454649}" => "GPT BIOS 引导分区".to_string(),
        other => format!("GPT {other}"),
    }
}

fn mbr_type_name(code: u8) -> String {
    let name = match code {
        0x01 => "FAT12",
        0x04 | 0x06 | 0x0E => "FAT16",
        0x07 => "NTFS/exFAT",
        0x0B | 0x0C => "FAT32",
        0x27 => "Windows 恢复",
        0x83 => "Linux",
        0xEE => "GPT 保护分区",
        0xEF => "EFI 系统分区",
        _ => "未知类型",
    };
    format!("MBR 0x{code:02X} {name}")
}

unsafe fn query_device_number_and_partition(handle: HANDLE) -> Option<(u32, u32)> {
    let mut buffer = [0u8; size_of::<StorageDeviceNumber>()];
    ioctl_out(handle, IOCTL_STORAGE_GET_DEVICE_NUMBER, &mut buffer).ok()?;
    let number: StorageDeviceNumber = std::ptr::read_unaligned(buffer.as_ptr().cast());
    Some((number.device_number, number.partition_number))
}

fn volume_metadata(letter: char) -> (Option<String>, Option<String>) {
    let root = format!("{letter}:\\");
    let wide = to_wide(&root);
    let mut name = [0u16; 261];
    let mut file_system = [0u16; 261];
    let mut serial = 0u32;
    let mut max_component = 0u32;
    let mut flags = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            &mut serial,
            &mut max_component,
            &mut flags,
            file_system.as_mut_ptr(),
            file_system.len() as u32,
        )
    };
    if ok == 0 {
        return (None, None);
    }
    let text = |buffer: &[u16]| {
        let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
        let value = String::from_utf16_lossy(&buffer[..end]).trim().to_string();
        (!value.is_empty()).then_some(value)
    };
    (text(&name), text(&file_system))
}

struct MountedVolume {
    disk: u32,
    partition: u32,
    letter: char,
    label: Option<String>,
    file_system: Option<String>,
}

fn mounted_volumes() -> Vec<MountedVolume> {
    let mut volumes = Vec::new();
    for letter in 'A'..='Z' {
        let path = format!(r"\\.\{letter}:");
        let Ok(handle) = open_raw(&path, 0) else {
            continue;
        };
        let handle = OwnedHandle(handle);
        let Some((disk, partition)) = (unsafe { query_device_number_and_partition(handle.0) })
        else {
            continue;
        };
        if partition == 0 {
            continue;
        }
        let (label, file_system) = volume_metadata(letter);
        volumes.push(MountedVolume {
            disk,
            partition,
            letter,
            label,
            file_system,
        });
    }
    volumes
}

fn system_drive_letter() -> Option<char> {
    unsafe {
        let mut buffer = [0u16; 260];
        let len = GetWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32);
        if len == 0 || len as usize >= buffer.len() {
            return None;
        }
        let windows_dir = String::from_utf16_lossy(&buffer[..len as usize]);
        windows_dir
            .chars()
            .next()
            .map(|letter| letter.to_ascii_uppercase())
            .filter(|letter| letter.is_ascii_alphabetic())
    }
}

fn detect_encryption(header: &[u8]) -> Option<String> {
    for (label, offset, magic) in [
        ("BitLocker", 3usize, b"-FVE-FS-" as &[u8]),
        ("LUKS1", 0, b"LUKS\xba\xbe"),
        ("LUKS2", 0, b"SKUL\xba\xbe"),
    ] {
        let end = offset + magic.len();
        if header.len() >= end && &header[offset..end] == magic {
            return Some(label.to_string());
        }
    }
    None
}

fn probe_encryption(handle: HANDLE, offset: u64) -> Option<String> {
    let mut probe = AlignedProbe([0u8; PARTITION_PROBE_BYTES]);
    unsafe {
        if SetFilePointerEx(handle, offset as i64, null_mut(), FILE_BEGIN) == 0 {
            return None;
        }
        let mut read = 0u32;
        if ReadFile(
            handle,
            probe.0.as_mut_ptr(),
            probe.0.len() as u32,
            &mut read,
            null_mut(),
        ) == 0
            || read == 0
        {
            return None;
        }
        detect_encryption(&probe.0[..(read as usize).min(probe.0.len())])
    }
}

/// Enumerate GPT/MBR partitions of one physical disk through read-only
/// metadata IOCTLs and optional volume metadata. No volume is locked,
/// dismounted, flushed, or written.
pub fn enumerate_partitions(device_number: u32) -> Result<Vec<PartitionInfo>, CoreError> {
    let path = format!(r"\\.\PhysicalDrive{device_number}");
    let handle = open_raw(&path, GENERIC_READ)
        .or_else(|_| open_raw(&path, 0))
        .map_err(|code| {
            CoreError::PartitionQuery(format!(
                "无法打开 {path}（Win32 错误 {code}）：{}",
                win32_message(code)
            ))
        })?;
    let handle = OwnedHandle(handle);

    let mut buffer = vec![0u8; LAYOUT_BUFFER_SIZE];
    let returned = unsafe { ioctl_out(handle.0, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &mut buffer) }
        .map_err(|code| {
            CoreError::PartitionQuery(format!(
                "读取分区布局失败（IOCTL_DISK_GET_DRIVE_LAYOUT_EX，Win32 错误 {code}）：{}",
                win32_message(code)
            ))
        })? as usize;
    let buffer = &buffer[..returned.min(buffer.len())];
    if buffer.len() < LAYOUT_HEADER {
        return Err(CoreError::PartitionQuery("分区布局数据不完整".to_string()));
    }
    let count = read_layout_u32(buffer, 4).unwrap_or(0) as usize;
    if count > LAYOUT_BUFFER_SIZE / PARTITION_ENTRY_SIZE {
        return Err(CoreError::PartitionQuery(
            "分区数量超出安全上限".to_string(),
        ));
    }

    let volumes = mounted_volumes();
    let system_letter = system_drive_letter();
    let read_handle = open_raw(&path, GENERIC_READ).ok().map(OwnedHandle);

    let mut partitions = Vec::new();
    for entry in 0..count {
        let base = LAYOUT_HEADER + entry * PARTITION_ENTRY_SIZE;
        if base + PARTITION_ENTRY_SIZE > buffer.len() {
            return Err(CoreError::PartitionQuery("分区布局记录被截断".to_string()));
        }
        let style = read_layout_u32(buffer, base).unwrap_or(u32::MAX);
        let offset_bytes = read_layout_u64(buffer, base + 8)
            .ok_or_else(|| CoreError::PartitionQuery("分区起始偏移字段不完整".to_string()))?;
        let length_bytes = read_layout_u64(buffer, base + 16)
            .ok_or_else(|| CoreError::PartitionQuery("分区长度字段不完整".to_string()))?;
        let index = read_layout_u32(buffer, base + 24)
            .ok_or_else(|| CoreError::PartitionQuery("分区编号字段不完整".to_string()))?;
        if length_bytes == 0 {
            continue;
        }

        let (partition_table_style, partition_type, partition_type_id, is_boot) = match style {
            PARTITION_STYLE_GPT => {
                let guid = layout_guid(buffer, base + 32).ok_or_else(|| {
                    CoreError::PartitionQuery("GPT 分区类型字段不完整".to_string())
                })?;
                let kind = gpt_type_name(&guid);
                let boot = kind.contains("EFI 系统分区");
                let text = gpt_type_display(&kind, layout_utf16(buffer, base + 72, 36));
                (Some("GPT".to_string()), Some(text), Some(guid), boot)
            }
            PARTITION_STYLE_MBR => {
                let code = *buffer.get(base + 32).ok_or_else(|| {
                    CoreError::PartitionQuery("MBR 分区类型字段不完整".to_string())
                })?;
                let boot = *buffer.get(base + 33).unwrap_or(&0) != 0;
                (
                    Some("MBR".to_string()),
                    Some(mbr_type_name(code)),
                    Some(format!("0x{code:02X}")),
                    boot,
                )
            }
            other => (
                Some(format!("Unknown({other})")),
                Some(format!("未知分区样式 {other}")),
                None,
                false,
            ),
        };

        let volume = volumes
            .iter()
            .find(|volume| volume.disk == device_number && volume.partition == index);
        let drive_letter = volume.map(|volume| volume.letter);
        let is_system = drive_letter.is_some() && drive_letter == system_letter;
        let encryption = read_handle
            .as_ref()
            .and_then(|handle| probe_encryption(handle.0, offset_bytes));

        partitions.push(PartitionInfo {
            index,
            offset_bytes,
            length_bytes,
            drive_letter,
            label: volume.and_then(|volume| volume.label.clone()),
            file_system: volume.and_then(|volume| volume.file_system.clone()),
            partition_type,
            partition_table_style,
            partition_type_id,
            encryption,
            is_system,
            is_boot,
        });
    }

    partitions.sort_by_key(|partition| partition.offset_bytes);
    Ok(partitions)
}

#[cfg(test)]
mod tests {
    use super::StorageDeviceDescriptorHeader;
    use super::{default_gpt_name, gpt_type_display};
    use std::mem::{offset_of, size_of};

    #[test]
    fn storage_device_descriptor_layout_matches_windows_sdk() {
        // STORAGE_DEVICE_DESCRIPTOR: DWORD Version/Size; BYTE DeviceType/
        // DeviceTypeModifier/RemovableMedia/CommandQueueing; then offsets.
        assert_eq!(size_of::<StorageDeviceDescriptorHeader>(), 36);
        assert_eq!(
            offset_of!(StorageDeviceDescriptorHeader, removable_media),
            10
        );
        assert_eq!(
            offset_of!(StorageDeviceDescriptorHeader, command_queueing),
            11
        );
        assert_eq!(
            offset_of!(StorageDeviceDescriptorHeader, vendor_id_offset),
            12
        );
        assert_eq!(
            offset_of!(StorageDeviceDescriptorHeader, product_id_offset),
            16
        );
        assert_eq!(
            offset_of!(StorageDeviceDescriptorHeader, serial_number_offset),
            24
        );
        assert_eq!(offset_of!(StorageDeviceDescriptorHeader, bus_type), 28);
        assert_eq!(
            offset_of!(StorageDeviceDescriptorHeader, raw_properties_length),
            32
        );
    }

    #[test]
    fn standard_gpt_names_are_not_repeated() {
        assert!(default_gpt_name("EFI system partition"));
        assert!(default_gpt_name("Microsoft reserved partition"));
        assert_eq!(
            gpt_type_display("GPT EFI 系统分区", Some("EFI system partition".to_string())),
            "GPT EFI 系统分区"
        );
        assert_eq!(
            gpt_type_display("GPT 基本数据分区", Some("My data".to_string())),
            "GPT 基本数据分区「My data」"
        );
    }
}
