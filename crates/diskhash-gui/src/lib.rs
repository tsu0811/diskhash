//! DiskHash GUI frontend (eframe/egui).
//!
//! This crate is presentation and interaction only: disk enumeration, hashing,
//! task state and report writing all go through the public `diskhash-core`
//! API, exactly like the CLI adapter in `diskhash-app`.
//!
//! Module layout:
//! * [`backend`] — real / mock dispatch for enumeration and task workers.
//! * [`mock`] — deterministic scenarios, compiled only with the `mock` feature.
//! * [`theme`] — design tokens, light/dark style, CJK font installation.
//! * [`widgets`] — shared token-driven building blocks.
//! * [`panels`] — top bar, disk list, details, settings, task, running, result.
//! * [`dialogs`] — start confirmation and close protection.
//! * [`app`] — state, channel polling and the eframe `App` implementation.

mod app;
#[cfg(feature = "screenshot")]
mod autoshot;
mod backend;
mod dialogs;
mod gui;
mod panels;
mod support;
mod theme;
mod widgets;

#[cfg(feature = "mock")]
mod mock;

pub use gui::run;
