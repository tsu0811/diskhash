//! Speed / ETA tracking based on a monotonic clock.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Sliding window used for the "current" speed.
pub const SPEED_WINDOW: Duration = Duration::from_secs(2);
/// Minimum window span before an instantaneous speed is considered meaningful.
const MIN_WINDOW: Duration = Duration::from_millis(50);
/// Hard cap on retained samples (protects memory on very fast devices).
const MAX_SAMPLES: usize = 4096;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SpeedSample {
    pub instant_bytes_per_second: f64,
    pub average_bytes_per_second: f64,
    pub eta_seconds: Option<f64>,
    pub elapsed_seconds: f64,
}

pub struct ProgressTracker {
    start: Instant,
    total: u64,
    samples: VecDeque<(Instant, u64)>,
}

impl ProgressTracker {
    pub fn new(start: Instant, total: u64) -> Self {
        ProgressTracker {
            start,
            total,
            samples: VecDeque::new(),
        }
    }

    /// Record a progress observation and compute current/avg speed and ETA.
    pub fn sample(&mut self, now: Instant, bytes_read: u64) -> SpeedSample {
        let elapsed = now.saturating_duration_since(self.start);
        self.samples.push_back((now, bytes_read));
        while let Some(&(time, _)) = self.samples.front() {
            if now.saturating_duration_since(time) > SPEED_WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }

        let elapsed_seconds = elapsed.as_secs_f64();
        let average = if elapsed_seconds > 0.0 {
            bytes_read as f64 / elapsed_seconds
        } else {
            0.0
        };

        let mut instant = 0.0;
        let mut window_mature = false;
        if let Some(&(oldest_time, oldest_bytes)) = self.samples.front() {
            let span = now.saturating_duration_since(oldest_time);
            let delta = bytes_read.saturating_sub(oldest_bytes);
            // A window is mature when it covers a measurable span, or when the
            // task has been running long enough that the absence of progress
            // samples means "stalled" (instant speed decays to zero).
            if span >= MIN_WINDOW || elapsed >= SPEED_WINDOW {
                window_mature = true;
                if delta > 0 {
                    instant = delta as f64 / span.max(MIN_WINDOW).as_secs_f64();
                }
            }
        }
        if !window_mature {
            // Too early for a windowed rate: fall back to the overall average.
            instant = average;
        }

        let remaining = self.total.saturating_sub(bytes_read);
        let eta_seconds = if remaining == 0 {
            Some(0.0)
        } else if instant > 0.0 {
            Some(remaining as f64 / instant)
        } else {
            None
        };

        SpeedSample {
            instant_bytes_per_second: instant,
            average_bytes_per_second: average,
            eta_seconds,
            elapsed_seconds,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_progress_has_no_eta() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start, 1_000_000);
        let sample = tracker.sample(start, 0);
        assert_eq!(sample.instant_bytes_per_second, 0.0);
        assert_eq!(sample.average_bytes_per_second, 0.0);
        assert!(sample.eta_seconds.is_none());
    }

    #[test]
    fn steady_rate_eta() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start, 1_000_000);
        let sample = tracker.sample(start + Duration::from_secs(1), 100_000);
        assert!((sample.average_bytes_per_second - 100_000.0).abs() < 1.0);
        // Within the window there is only the initial zero sample, so the
        // instantaneous rate equals the average.
        assert!((sample.instant_bytes_per_second - 100_000.0).abs() < 1.0);
        let eta = sample.eta_seconds.unwrap();
        assert!((eta - 9.0).abs() < 0.1, "eta={eta}");
    }

    #[test]
    fn average_matches_total_bytes_over_elapsed() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start, 5 * 1024_u64.pow(4)); // 5 TiB
        let mut last = None;
        for i in 1..=20u64 {
            last = Some(tracker.sample(start + Duration::from_millis(i * 250), i * 10_000));
        }
        let sample = last.unwrap();
        let expected = 200_000.0 / 5.0;
        assert!((sample.average_bytes_per_second - expected).abs() < 1.0);
        assert!(sample.instant_bytes_per_second > 0.0);
    }

    #[test]
    fn window_slides() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start, 10_000_000);
        // Burst then pause: current speed should decay towards the windowed rate.
        tracker.sample(start, 0);
        tracker.sample(start + Duration::from_millis(500), 4_000_000);
        let sample = tracker.sample(start + Duration::from_secs(3), 4_000_000);
        assert_eq!(sample.instant_bytes_per_second, 0.0);
        assert!(sample.eta_seconds.is_none());
    }

    #[test]
    fn completed_has_zero_eta() {
        let start = Instant::now();
        let mut tracker = ProgressTracker::new(start, 100);
        let sample = tracker.sample(start + Duration::from_secs(1), 100);
        assert_eq!(sample.eta_seconds, Some(0.0));
    }
}
