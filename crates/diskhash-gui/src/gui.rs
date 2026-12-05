//! GUI entry point: window options and the eframe bootstrap.

use std::sync::Arc;

use eframe::egui;

use crate::app::DiskHashApp;
use crate::panels::{self, tasks::PANEL_WIDTH};
use crate::support;

pub fn run() -> Result<(), String> {
    // The main content keeps the width it was designed for; the task list is
    // extra width on top of it, not a share of it.
    let width = panels::MAIN_WIDTH + PANEL_WIDTH;
    let mut viewport = egui::ViewportBuilder::default()
        // The caption is drawn by `panels::top_bar`, so the system title
        // bar is off. winit keeps the resize border styles of an
        // undecorated window, so the edges still resize it.
        .with_decorations(false)
        .with_inner_size([width, 703.0])
        .with_min_inner_size([width, 560.0])
        .with_title(support::APP_NAME);
    if let Ok(icon) = support::logo_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        support::APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(DiskHashApp::new(cc)))),
    )
    .map_err(|error| error.to_string())
}
