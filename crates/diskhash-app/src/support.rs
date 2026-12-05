//! Shared application helpers for the CLI adapter: version/build info and paths.

use std::fmt;
use std::path::PathBuf;

use diskhash_core::report::ReportOptions;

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

pub fn current_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Write formatted text to the current stdout. On Windows this uses the
/// process standard handle directly because a GUI-subsystem process can attach
/// to a parent console after Rust's stdio handles were initialized.
pub fn write_stdout(args: fmt::Arguments<'_>) {
    #[cfg(windows)]
    {
        write_handle(STD_OUTPUT_HANDLE, args);
    }
    #[cfg(not(windows))]
    {
        print!("{args}");
    }
}

pub fn write_stderr(args: fmt::Arguments<'_>) {
    #[cfg(windows)]
    {
        write_handle(STD_ERROR_HANDLE, args);
    }
    #[cfg(not(windows))]
    {
        eprint!("{args}");
    }
}

pub fn flush_stderr() {
    #[cfg(windows)]
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        if !invalid_handle(handle) {
            let _ = FlushFileBuffers(handle);
        }
    }
}

pub fn stderr_is_terminal() -> bool {
    #[cfg(windows)]
    unsafe {
        let mut mode = 0u32;
        GetConsoleMode(GetStdHandle(STD_ERROR_HANDLE), &mut mode) != 0
    }
    #[cfg(not(windows))]
    {
        use std::io::IsTerminal;
        std::io::stderr().is_terminal()
    }
}

pub fn stdin_is_terminal() -> bool {
    #[cfg(windows)]
    unsafe {
        let mut mode = 0u32;
        GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &mut mode) != 0
    }
    #[cfg(not(windows))]
    {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
    }
}

/// Read one line from the attached console, or from the stdin pipe on
/// non-Windows. Keeping this in the adapter avoids relying on Rust's stdio
/// handles having been initialized before `AttachConsole`.
pub fn read_stdin_line() -> std::io::Result<String> {
    #[cfg(windows)]
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        if invalid_handle(handle) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "stdin is unavailable",
            ));
        }
        let mut buffer = [0u16; 2048];
        let mut read = 0u32;
        if ReadConsoleW(
            handle,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut read,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(String::from_utf16_lossy(&buffer[..read as usize]))
    }
    #[cfg(not(windows))]
    {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line)
    }
}

#[cfg(windows)]
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{FlushFileBuffers, WriteFile};
#[cfg(windows)]
use windows_sys::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, ReadConsoleW, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE,
};

#[cfg(windows)]
fn invalid_handle(handle: HANDLE) -> bool {
    handle.is_null() || handle == INVALID_HANDLE_VALUE
}

#[cfg(windows)]
fn write_handle(which: u32, args: fmt::Arguments<'_>) {
    let text = args.to_string();
    if text.is_empty() {
        return;
    }
    unsafe {
        let handle = GetStdHandle(which);
        if invalid_handle(handle) {
            return;
        }
        let mut written = 0u32;
        let _ = WriteFile(
            handle,
            text.as_ptr().cast(),
            text.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        );
    }
}
