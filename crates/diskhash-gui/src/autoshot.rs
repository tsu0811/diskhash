//! Test-only state automation and offscreen framebuffer capture.
//!
//! Compiled only with the `screenshot` feature. It drives one deterministic
//! interaction sequence and writes a PPM screenshot (converted to PNG by the
//! acceptance harness). It never runs in a release build.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

use diskhash_core::task::{ReadErrorPolicy, FINE_MIN_READ_UNIT};

use crate::app::{BatchMode, DiskHashApp};

pub struct AutoShot {
    scenario: String,
    path: PathBuf,
    started: Instant,
    phase: u8,
    phase_started: Instant,
    requested: bool,
    /// Card the `queue_auto` scenario is waiting to see start.
    queued_id: Option<u64>,
}

impl AutoShot {
    pub fn from_env() -> Option<Self> {
        let scenario = std::env::var("DISKHASH_GUI_AUTOSHOT").ok()?;
        let path = std::env::var_os("DISKHASH_GUI_SHOT_PATH").map(PathBuf::from)?;
        let now = Instant::now();
        Some(AutoShot {
            scenario,
            path,
            started: now,
            phase: 0,
            phase_started: now,
            requested: false,
            queued_id: None,
        })
    }

    pub fn tick(&mut self, app: &mut DiskHashApp, ctx: &egui::Context) {
        let screenshot = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = screenshot {
            if let Err(error) = write_ppm(&self.path, &image) {
                eprintln!("AUTOSHOT write failed: {error}");
                std::process::exit(2);
            }
            println!("AUTOSHOT {}", self.path.display());
            std::process::exit(0);
        }
        if self.requested {
            ctx.request_repaint();
            return;
        }

        let elapsed = self.started.elapsed();
        match self.scenario.as_str() {
            "idle" => {
                if elapsed >= Duration::from_millis(1200) {
                    self.request(ctx);
                }
            }
            "task" | "partition" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    if self.scenario == "partition" && !app.partitions().is_empty() {
                        let chosen = app.partitions().first().cloned();
                        app.select_partition(chosen.as_ref());
                    }
                    app.add_task();
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && self.phase_started.elapsed() >= Duration::from_millis(500) {
                    self.request(ctx);
                }
            }
            "partition_efi" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    if app.disks.iter().any(|disk| disk.device_number == 1) {
                        app.select_disk(1);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && !app.partitions().is_empty() {
                    let chosen = app.partitions().first().cloned();
                    app.select_partition(chosen.as_ref());
                    app.add_task();
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 && self.phase_started.elapsed() >= Duration::from_millis(600) {
                    self.request(ctx);
                }
            }
            "badges" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    if app.disks.iter().any(|disk| disk.device_number == 1) {
                        app.select_disk(1);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && self.phase_started.elapsed() >= Duration::from_millis(600) {
                    self.request(ctx);
                }
            }
            "batch_idle" => {
                if self.phase == 0 && !app.scanning {
                    add_task(app, 0);
                    add_task(app, 1);
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && self.phase_started.elapsed() >= Duration::from_millis(600) {
                    self.request(ctx);
                }
            }
            "batch_sequential" | "batch_parallel" => {
                if self.phase == 0 && !app.scanning {
                    add_task(app, 0);
                    add_task(app, 1);
                    add_task(app, 2);
                    app.batch_mode = if self.scenario == "batch_parallel" {
                        BatchMode::Parallel
                    } else {
                        BatchMode::Sequential
                    };
                    app.start_all_tasks();
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                let expected_running = if self.scenario == "batch_parallel" {
                    2
                } else {
                    1
                };
                if self.phase == 1
                    && app.running.len() >= expected_running
                    && app
                        .running
                        .values()
                        .any(|running| running.progress.is_some())
                    && self.phase_started.elapsed() >= Duration::from_millis(800)
                {
                    self.request(ctx);
                }
            }
            "batch_stop" | "batch_stopped" => {
                if self.phase == 0 && !app.scanning {
                    add_task(app, 0);
                    add_task(app, 1);
                    add_task(app, 2);
                    app.batch_mode = BatchMode::Parallel;
                    app.start_all_tasks();
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1
                    && app.running.len() >= 2
                    && app
                        .running
                        .values()
                        .any(|running| running.progress.is_some())
                {
                    app.request_cancel_all();
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 && self.phase_started.elapsed() >= Duration::from_millis(500) {
                    let ready = if self.scenario == "batch_stopped" {
                        app.running.is_empty()
                    } else {
                        app.running.values().any(|running| {
                            running.state == diskhash_core::task::TaskState::Cancelling
                        })
                    };
                    if ready {
                        self.request(ctx);
                    }
                }
            }
            "run" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    app.add_task();
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1
                    && app
                        .running
                        .values()
                        .any(|running| running.progress.as_ref().is_some_and(|p| p.bytes_read > 0))
                    && self.phase_started.elapsed() >= Duration::from_millis(900)
                {
                    self.request(ctx);
                }
            }
            "queue" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    add_task(app, 0);
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1
                    && app
                        .running
                        .values()
                        .any(|running| running.progress.is_some())
                    && self.phase_started.elapsed() >= Duration::from_millis(600)
                {
                    add_task(app, 1);
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 && self.phase_started.elapsed() >= Duration::from_millis(400) {
                    self.request(ctx);
                }
            }
            "queue_auto" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    add_task(app, 0);
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1
                    && app
                        .running
                        .values()
                        .any(|running| running.progress.is_some())
                    && self.phase_started.elapsed() >= Duration::from_millis(600)
                {
                    add_task(app, 1);
                    self.queued_id = app.tasks.last().map(|task| task.id);
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 {
                    let started = self.queued_id.is_some_and(|id| {
                        app.running
                            .get(&id)
                            .is_some_and(|running| running.progress.is_some())
                    });
                    if started && self.phase_started.elapsed() >= Duration::from_millis(500) {
                        self.request(ctx);
                    } else if self.phase_started.elapsed() >= Duration::from_secs(60) {
                        eprintln!("AUTOSHOT queue_auto timed out: the queued task never started");
                        std::process::exit(3);
                    }
                }
            }
            "remove_running" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    add_task(app, 0);
                    add_task(app, 1);
                    if let Some(task) = app.tasks.first() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1
                    && app
                        .running
                        .values()
                        .any(|running| running.progress.is_some())
                    && self.phase_started.elapsed() >= Duration::from_millis(600)
                {
                    // Remove the running card and the queued one; only the
                    // second card must survive.
                    if let Some(task) = app.tasks.first() {
                        let id = task.id;
                        app.remove_task(id);
                    }
                    if let Some(task) = app.tasks.last() {
                        let id = task.id;
                        app.remove_task(id);
                    }
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 {
                    if app.running.is_empty()
                        && app.tasks.is_empty()
                        && self.phase_started.elapsed() >= Duration::from_millis(400)
                    {
                        self.request(ctx);
                    } else if self.phase_started.elapsed() >= Duration::from_secs(30) {
                        eprintln!(
                            "AUTOSHOT remove_running timed out: running={} tasks={}",
                            app.running.len(),
                            app.tasks.len()
                        );
                        std::process::exit(3);
                    }
                }
            }
            "result" | "partition_result" | "identity_mismatch" | "identity_indeterminate" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    if self.scenario == "partition_result" && !app.partitions().is_empty() {
                        let chosen = app.partitions().first().cloned();
                        app.select_partition(chosen.as_ref());
                    }
                    app.add_task();
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && app.result_modal_open {
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 && self.phase_started.elapsed() >= Duration::from_millis(600) {
                    self.request(ctx);
                }
            }
            "advanced" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    app.advanced_modal_open = true;
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && self.phase_started.elapsed() >= Duration::from_millis(600) {
                    self.request(ctx);
                }
            }
            "zero_fill" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    app.read_error_policy = ReadErrorPolicy::ZeroFillAndContinue;
                    app.min_read_unit = FINE_MIN_READ_UNIT;
                    app.add_task();
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && app.result_modal_open {
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 && self.phase_started.elapsed() >= Duration::from_millis(700) {
                    self.request(ctx);
                }
                if self.phase == 1 && self.phase_started.elapsed() >= Duration::from_secs(30) {
                    eprintln!("AUTOSHOT zero_fill timed out: no result modal");
                    std::process::exit(3);
                }
            }
            "zero_fill_card" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    app.read_error_policy = ReadErrorPolicy::ZeroFillAndContinue;
                    app.min_read_unit = FINE_MIN_READ_UNIT;
                    app.add_task();
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1 && app.result_modal_open {
                    app.result_modal_open = false;
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2 && self.phase_started.elapsed() >= Duration::from_millis(500) {
                    self.request(ctx);
                }
                if self.phase == 1 && self.phase_started.elapsed() >= Duration::from_secs(30) {
                    eprintln!("AUTOSHOT zero_fill_card timed out: no result modal");
                    std::process::exit(3);
                }
            }
            "cancel" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    app.add_task();
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                let cancel_id = app
                    .running
                    .iter()
                    .find(|(_, running)| running.progress.is_some())
                    .map(|(id, _)| *id);
                if self.phase == 1 {
                    if let Some(id) = cancel_id {
                        app.request_cancel(id);
                        self.phase = 2;
                    }
                }
                if self.phase == 2
                    && app
                        .running
                        .values()
                        .any(|running| running.state == diskhash_core::task::TaskState::Cancelling)
                {
                    self.request(ctx);
                }
            }
            "close_prompt" => {
                if self.phase == 0 && !app.scanning && app.phase_ready() {
                    app.add_task();
                    if let Some(task) = app.tasks.last() {
                        app.start_task(task.id);
                    }
                    self.phase = 1;
                    self.phase_started = Instant::now();
                }
                if self.phase == 1
                    && app
                        .running
                        .values()
                        .any(|running| running.progress.is_some())
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    self.phase = 2;
                    self.phase_started = Instant::now();
                }
                if self.phase == 2
                    && app.show_close_prompt
                    && self.phase_started.elapsed() >= Duration::from_millis(500)
                {
                    self.request(ctx);
                }
            }
            _ => {
                if elapsed >= Duration::from_millis(1000) {
                    self.request(ctx);
                }
            }
        }
        // In a non-interactive/headless desktop session the timer-based repaint
        // may be coalesced away. This feature is test-only, so request an
        // immediate frame to make the state machine deterministic.
        ctx.request_repaint();
    }

    fn request(&mut self, ctx: &egui::Context) {
        self.requested = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        ctx.request_repaint();
    }
}

fn add_task(app: &mut DiskHashApp, device_number: u32) {
    if app
        .disks
        .iter()
        .any(|disk| disk.device_number == device_number)
    {
        app.select_disk(device_number);
        app.add_task();
    }
}

fn write_ppm(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(path)?;
    write!(file, "P6\n{} {}\n255\n", image.width(), image.height())?;
    let mut rgb = Vec::with_capacity(image.pixels.len() * 3);
    for pixel in &image.pixels {
        rgb.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
    }
    file.write_all(&rgb)
}
