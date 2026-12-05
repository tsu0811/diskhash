//! Mock development entry point.
//!
//! Run with:
//! ```text
//! scripts\cargo.cmd run -p diskhash-gui --example gui_dev --features mock
//! ```
//! Scenario: set `DISKHASH_MOCK_SCENE` to one of the names listed in
//! `diskhash-gui`'s mock module (default `success`).

fn main() {
    std::env::set_var("DISKHASH_GUI_MOCK", "1");
    if let Err(error) = diskhash_gui::run() {
        eprintln!("DiskHash GUI 启动失败：{error}");
        std::process::exit(1);
    }
}
