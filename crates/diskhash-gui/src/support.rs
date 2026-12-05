//! Shared application helpers: version/build info, default paths, shell actions.

use std::path::{Path, PathBuf};

use diskhash_core::report::ReportOptions;
use eframe::egui;

pub const APP_NAME: &str = "DiskHash";
const LOGO_ICO: &[u8] = include_bytes!("../../../assets/logo.ico");

pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Build timestamp emitted by build.rs, formatted in UTC.
pub fn build_timestamp() -> String {
    let Some(secs) =
        option_env!("DISKHASH_BUILD_EPOCH").and_then(|value| value.parse::<i64>().ok())
    else {
        return "未知".to_string();
    };
    match chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0) {
        Some(time) => time.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        None => "未知".to_string(),
    }
}

pub fn report_options() -> ReportOptions {
    ReportOptions::new(app_version(), build_timestamp())
}

/// Decode the largest uncompressed 32-bit image inside the packaged ICO. The
/// ICO keeps 32/64/128 px BMP images and a 256 px PNG image; 128 px is used for
/// the window/title icon so the GUI needs no image-decoder dependency.
pub fn logo_icon() -> Result<egui::IconData, String> {
    let (rgba, width, height) = decode_ico(LOGO_ICO)?;
    Ok(egui::IconData {
        rgba,
        width,
        height,
    })
}

pub fn logo_color_image() -> Result<egui::ColorImage, String> {
    let (rgba, width, height) = decode_ico(LOGO_ICO)?;
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        &rgba,
    ))
}

fn decode_ico(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    if bytes.len() < 6 || le_u16(bytes, 0) != Some(0) || le_u16(bytes, 2) != Some(1) {
        return Err("logo.ico 头无效".to_string());
    }
    let count = le_u16(bytes, 4).ok_or_else(|| "logo.ico 条目数缺失".to_string())? as usize;
    let mut best: Option<(u32, u32, usize, usize, i32)> = None;

    for index in 0..count {
        let entry = 6 + index * 16;
        if entry + 16 > bytes.len() {
            break;
        }
        let width = match bytes[entry] {
            0 => 256,
            value => u32::from(value),
        };
        let height = match bytes[entry + 1] {
            0 => 256,
            value => u32::from(value),
        };
        let bits = le_u16(bytes, entry + 6).unwrap_or(0);
        let size = le_u32(bytes, entry + 8).unwrap_or(0) as usize;
        let offset = le_u32(bytes, entry + 12).unwrap_or(0) as usize;
        if width != height || bits != 32 || size == 0 || offset + size > bytes.len() {
            continue;
        }
        let header_size = le_u32(bytes, offset).unwrap_or(0) as usize;
        if header_size < 40 || offset + header_size + 8 > bytes.len() {
            continue;
        }
        let bitmap_width = le_i32(bytes, offset + 4).unwrap_or(0);
        let bitmap_height = le_i32(bytes, offset + 8).unwrap_or(0);
        let compression = le_u32(bytes, offset + 16).unwrap_or(1);
        let dib_height = bitmap_height.unsigned_abs();
        if compression != 0
            || bitmap_width <= 0
            || bitmap_height == 0
            || bitmap_width as u32 != width
            || (dib_height != height && dib_height != height * 2)
        {
            continue;
        }
        let row_bytes = width as usize * 4;
        let pixels = row_bytes.saturating_mul(height as usize);
        if offset + header_size + pixels > bytes.len() {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|(best_width, ..)| width > *best_width)
        {
            best = Some((
                width,
                height,
                offset + header_size,
                row_bytes,
                bitmap_height,
            ));
        }
    }

    let Some((width, height, pixel_offset, row_bytes, bitmap_height)) = best else {
        return Err("logo.ico 中没有可用的 32 位 BMP 图标".to_string());
    };
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height as usize {
        let source_y = if bitmap_height > 0 {
            height as usize - 1 - y
        } else {
            y
        };
        let source = pixel_offset + source_y * row_bytes;
        let destination = y * width as usize * 4;
        for x in 0..width as usize {
            let source = source + x * 4;
            let destination = destination + x * 4;
            rgba[destination] = bytes[source + 2];
            rgba[destination + 1] = bytes[source + 1];
            rgba[destination + 2] = bytes[source];
            rgba[destination + 3] = bytes[source + 3];
        }
    }
    Ok((rgba, width, height))
}

fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn le_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

/// Default report path in the current directory, named after the current time.
pub fn default_report_path() -> PathBuf {
    let name = format!(
        "DiskHash-Report-{}.html",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    current_dir().join(name)
}

pub fn current_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Open a file with the default associated application.
#[cfg(windows)]
pub fn open_path(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |text: &std::ffi::OsStr| -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    };
    let operation = wide(std::ffi::OsStr::new("open"));
    let file = wide(path.as_os_str());
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("无法打开文件（ShellExecuteW 返回值 {code}）"))
    }
}

#[cfg(not(windows))]
pub fn open_path(path: &Path) -> Result<(), String> {
    Err(format!("当前平台不支持打开文件：{}", path.display()))
}

/// Reveal a file in Windows Explorer (selects it).
pub fn reveal_path(path: &Path) -> Result<(), String> {
    let argument = format!("/select,{}", path.display());
    std::process::Command::new("explorer.exe")
        .arg(argument)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法启动资源管理器：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_logo_decodes_to_rgba() {
        let icon = logo_icon().expect("embedded logo icon");
        assert!(icon.width >= 32);
        assert_eq!(icon.height, icon.width);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
        assert!(icon.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0));
    }
}
