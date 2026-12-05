//! DiskHash: a single executable with GUI and CLI sharing one core.
//!
//! The GUI frontend lives in the `diskhash-gui` crate and the business logic
//! in `diskhash-core`; this binary only dispatches between them and the CLI.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod cli;
mod support;

#[cfg(windows)]
fn attach_console_for_cli() {
    use windows_sys::Win32::Foundation::{
        GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    // A GUI-subsystem process has no console window of its own. When the user
    // invokes the CLI from an existing console, attach to that console so that
    // stdout/stderr and terminal detection keep working. Double-clicking the
    // executable (no arguments) never reaches this path and therefore never
    // creates a console window.
    unsafe {
        let original_out = GetStdHandle(STD_OUTPUT_HANDLE);
        let original_err = GetStdHandle(STD_ERROR_HANDLE);
        let original_in = GetStdHandle(STD_INPUT_HANDLE);
        let attached = AttachConsole(ATTACH_PARENT_PROCESS);
        if attached == 0 {
            return;
        }
        let invalid = |handle: HANDLE| handle.is_null() || handle == INVALID_HANDLE_VALUE;
        let open_console = |name: &[u16]| {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        let conout: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
        let conin: Vec<u16> = "CONIN$\0".encode_utf16().collect();
        if !invalid(original_out) {
            SetStdHandle(STD_OUTPUT_HANDLE, original_out);
        } else if invalid(GetStdHandle(STD_OUTPUT_HANDLE)) {
            let handle = open_console(&conout);
            if !invalid(handle) {
                SetStdHandle(STD_OUTPUT_HANDLE, handle);
            }
        }
        if !invalid(original_err) {
            SetStdHandle(STD_ERROR_HANDLE, original_err);
        } else if invalid(GetStdHandle(STD_ERROR_HANDLE)) {
            let handle = open_console(&conout);
            if !invalid(handle) {
                SetStdHandle(STD_ERROR_HANDLE, handle);
            }
        }
        if !invalid(original_in) {
            SetStdHandle(STD_INPUT_HANDLE, original_in);
        } else if invalid(GetStdHandle(STD_INPUT_HANDLE)) {
            let handle = open_console(&conin);
            if !invalid(handle) {
                SetStdHandle(STD_INPUT_HANDLE, handle);
            }
        }
    }
}

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();

    if args.len() > 1 {
        #[cfg(windows)]
        attach_console_for_cli();
    }

    // No arguments: start the GUI. Any explicit argument (including --help /
    // --version) goes through the CLI parser and never starts the GUI.
    if args.len() <= 1 {
        if let Err(error) = diskhash_gui::run() {
            eprintln!("DiskHash GUI 启动失败：{error}");
            std::process::exit(1);
        }
        return;
    }

    std::process::exit(cli::run(&args));
}
