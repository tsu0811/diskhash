//! Shared application helpers for the CLI adapter: version/build info and paths.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use diskhash_core::report::ReportOptions;

static STDOUT_FAILED: AtomicBool = AtomicBool::new(false);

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
    if let Err(error) = write_stdout_inner(args) {
        if !STDOUT_FAILED.swap(true, Ordering::SeqCst) {
            let _ = write_stderr_inner(format_args!("标准输出写入失败：{error}\n"));
        }
    }
}

pub fn write_stderr(args: fmt::Arguments<'_>) {
    // Diagnostics only: a failing stderr must not change the task outcome.
    let _ = write_stderr_inner(args);
}

/// `true` when a stdout write failed or stopped making progress, so the caller
/// can report a truncated summary instead of an apparently successful run.
pub fn stdout_failed() -> bool {
    STDOUT_FAILED.load(Ordering::SeqCst)
}

/// Write every byte, tolerating short writes. No progress and a sink that
/// claims more than it was given are failures: a truncated machine-readable
/// summary must never look like a complete one.
pub(crate) fn write_all_bytes<F>(mut sink: F, mut buf: &[u8]) -> std::io::Result<()>
where
    F: FnMut(&[u8]) -> std::io::Result<usize>,
{
    while !buf.is_empty() {
        match sink(buf) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "写入无进展",
                ))
            }
            Ok(written) => {
                let step = written.min(buf.len());
                buf = &buf[step..];
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn write_stdout_inner(args: fmt::Arguments<'_>) -> std::io::Result<()> {
    write_handle(STD_OUTPUT_HANDLE, args)
}

#[cfg(windows)]
fn write_stderr_inner(args: fmt::Arguments<'_>) -> std::io::Result<()> {
    write_handle(STD_ERROR_HANDLE, args)
}

#[cfg(not(windows))]
fn write_stdout_inner(args: fmt::Arguments<'_>) -> std::io::Result<()> {
    use std::io::Write as _;
    let text = args.to_string();
    write_all_bytes(|chunk| std::io::stdout().write(chunk), text.as_bytes())
}

#[cfg(not(windows))]
fn write_stderr_inner(args: fmt::Arguments<'_>) -> std::io::Result<()> {
    use std::io::Write as _;
    let text = args.to_string();
    write_all_bytes(|chunk| std::io::stderr().write(chunk), text.as_bytes())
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

/// Path of the file behind a standard handle when it was redirected to a disk
/// file. `None` for a console, a pipe or an unavailable handle.
///
/// A shell creates the redirection target before the program starts, so this
/// can only detect the hazard, not prevent it.
#[cfg(windows)]
fn redirected_path(which: u32) -> Option<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileType, GetFinalPathNameByHandleW, FILE_TYPE_DISK, VOLUME_NAME_DOS,
    };
    unsafe {
        let handle = GetStdHandle(which);
        if invalid_handle(handle) || GetFileType(handle) != FILE_TYPE_DISK {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let len = GetFinalPathNameByHandleW(
            handle,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            VOLUME_NAME_DOS,
        );
        if len == 0 || len as usize >= buffer.len() {
            return None;
        }
        let text = String::from_utf16_lossy(&buffer[..len as usize]);
        Some(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text)))
    }
}

#[cfg(windows)]
pub fn redirected_stdout_path() -> Option<PathBuf> {
    redirected_path(STD_OUTPUT_HANDLE)
}

#[cfg(windows)]
pub fn redirected_stderr_path() -> Option<PathBuf> {
    redirected_path(STD_ERROR_HANDLE)
}

#[cfg(not(windows))]
pub fn redirected_stdout_path() -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
pub fn redirected_stderr_path() -> Option<PathBuf> {
    None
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
fn write_handle(which: u32, args: fmt::Arguments<'_>) -> std::io::Result<()> {
    let text = args.to_string();
    if text.is_empty() {
        return Ok(());
    }
    unsafe {
        let handle = GetStdHandle(which);
        if invalid_handle(handle) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "标准句柄不可用",
            ));
        }
        write_all_bytes(
            |chunk| {
                let mut written = 0u32;
                let requested = chunk.len().min(u32::MAX as usize) as u32;
                let ok = WriteFile(
                    handle,
                    chunk.as_ptr().cast(),
                    requested,
                    &mut written,
                    std::ptr::null_mut(),
                );
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(written as usize)
            },
            text.as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::write_all_bytes;
    use std::io;

    #[test]
    fn full_write_succeeds_in_one_call() {
        let mut seen = Vec::new();
        let result = write_all_bytes(
            |chunk| {
                seen.extend_from_slice(chunk);
                Ok(chunk.len())
            },
            b"abcdef",
        );
        assert!(result.is_ok());
        assert_eq!(seen, b"abcdef");
    }

    #[test]
    fn short_writes_are_retried_until_everything_is_out() {
        let mut seen = Vec::new();
        let mut calls = 0;
        let result = write_all_bytes(
            |chunk| {
                calls += 1;
                let take = chunk.len().min(2);
                seen.extend_from_slice(&chunk[..take]);
                Ok(take)
            },
            b"abcdef",
        );
        assert!(result.is_ok());
        assert_eq!(seen, b"abcdef");
        assert_eq!(calls, 3, "two bytes per call must need three calls");
    }

    #[test]
    fn zero_progress_is_an_error_not_a_silent_truncation() {
        let error = write_all_bytes(|_| Ok(0), b"abc").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }

    #[test]
    fn a_broken_pipe_is_reported() {
        let error = write_all_bytes(
            |_| Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed")),
            b"abc",
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn an_over_reporting_sink_cannot_skip_bytes() {
        let mut seen = Vec::new();
        let result = write_all_bytes(
            |chunk| {
                seen.extend_from_slice(chunk);
                Ok(chunk.len() + 64)
            },
            b"abc",
        );
        assert!(result.is_ok());
        assert_eq!(seen, b"abc");
    }

    #[test]
    fn an_empty_buffer_needs_no_write() {
        let mut calls = 0;
        let result = write_all_bytes(
            |chunk| {
                calls += 1;
                Ok(chunk.len())
            },
            b"",
        );
        assert!(result.is_ok());
        assert_eq!(calls, 0);
    }
}
