//! What a running program uses: its CPU share and memory (read through
//! sysinfo), its threads and open handles (read from the system directly,
//! where it tells), and the sparklines the Run view draws of them.

use std::{collections::VecDeque, sync::Mutex};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Samples kept for a sparkline (one a second).
pub const SAMPLES: usize = 60;

/// One reading of a process.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    /// Of one core, 0..=100 per core in use (as Activity Monitor and `top`
    /// show it: a busy single-threaded program reads 100%, whatever the
    /// machine).
    pub cpu: f32,
    /// Resident memory, in bytes.
    pub memory: u64,
    pub threads: Option<u32>,
    /// Open files (Linux) or handles (Windows).
    pub handles: Option<u32>,
}

/// Reads one process again and again (CPU needs two readings).
pub struct Sampler {
    pid: u32,
    system: Mutex<System>,
}

impl Sampler {
    pub fn new(pid: u32) -> Self {
        Self {
            pid,
            system: Mutex::new(System::new()),
        }
    }

    /// Read the process now; `None` once it is gone. Blocking.
    pub fn read(&self) -> Option<Reading> {
        let mut system = self.system.lock().unwrap_or_else(|err| err.into_inner());
        let pid = Pid::from_u32(self.pid);
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            ProcessRefreshKind::new().with_cpu().with_memory(),
        );
        let process = system.process(pid)?;
        Some(Reading {
            cpu: process.cpu_usage().max(0.),
            memory: process.memory(),
            threads: dove_os::process::threads(self.pid),
            handles: dove_os::process::handles(self.pid),
        })
    }
}

/// What the stat under the sparklines is called on this system.
pub fn handles_label() -> &'static str {
    if cfg!(windows) { "Handles" } else { "Open files" }
}

/// The last [`SAMPLES`] readings.
#[derive(Clone, Debug, Default)]
pub struct History {
    pub readings: VecDeque<Reading>,
}

impl History {
    pub fn push(&mut self, reading: Reading) {
        if self.readings.len() == SAMPLES {
            self.readings.pop_front();
        }
        self.readings.push_back(reading);
    }

    pub fn last(&self) -> Option<&Reading> {
        self.readings.back()
    }

    pub fn clear(&mut self) {
        self.readings.clear();
    }
}

/// The points of a sparkline of `values` in a `width` × `height` box: the
/// newest at the right edge, one step per sample of a full history, the
/// lowest value at the bottom; `floor` is the scale's least top (so 2% CPU
/// stays low instead of filling the box).
pub fn spark_points(values: &[f32], width: f32, height: f32, floor: f32) -> Vec<(f32, f32)> {
    if values.is_empty() {
        return Vec::new();
    }
    let top = values.iter().copied().fold(floor, f32::max);
    let low = values.iter().copied().fold(f32::INFINITY, f32::min).min(top);
    let span = (top - low).max(f32::EPSILON);
    let step = width / (SAMPLES - 1) as f32;
    let start = width - step * (values.len() - 1) as f32;
    values
        .iter()
        .enumerate()
        .map(|(ix, value)| (start + step * ix as f32, height - (value - low) / span * height))
        .collect()
}

/// "412 MB", "1.2 GB".
pub fn memory_label(bytes: u64) -> String {
    const MB: f64 = 1024. * 1024.;
    let mb = bytes as f64 / MB;
    if mb >= 1024. {
        format!("{:.1} GB", mb / 1024.)
    } else {
        format!("{} MB", mb.round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sparkline_ends_at_the_right_edge_and_spans_its_values() {
        let points = spark_points(&[10., 30., 20.], 300., 26., 0.);
        assert_eq!(points.len(), 3);
        let last = points[2];
        assert!((last.0 - 300.).abs() < 0.01, "the newest sample sits at the right edge");
        // The highest value touches the top, the lowest the bottom.
        assert!((points[1].1 - 0.).abs() < 0.01);
        assert!((points[0].1 - 26.).abs() < 0.01);
        // Samples are a full history's step apart, so a young history is short.
        let step = 300. / (SAMPLES - 1) as f32;
        assert!((points[1].0 - (300. - step)).abs() < 0.01);
    }

    #[test]
    fn a_floor_keeps_small_values_low() {
        let points = spark_points(&[1., 2.], 100., 20., 100.);
        // 2% of a 100% scale sits near the bottom, not at the top.
        assert!(points[1].1 > 15.);
        // Flat values draw a flat line, not a division by zero.
        let flat = spark_points(&[5., 5.], 100., 20., 0.);
        assert!(flat.iter().all(|point| point.1.is_finite()));
    }

    #[test]
    fn memory_reads_in_megabytes_then_gigabytes() {
        assert_eq!(memory_label(412 * 1024 * 1024), "412 MB");
        assert_eq!(memory_label(1536 * 1024 * 1024), "1.5 GB");
    }

    #[test]
    fn this_process_can_be_read() {
        let sampler = Sampler::new(std::process::id());
        let reading = sampler.read().expect("the test process runs");
        assert!(reading.memory > 0);
        #[cfg(any(windows, target_os = "linux"))]
        {
            assert!(reading.threads.is_some_and(|threads| threads >= 1));
            assert!(reading.handles.is_some_and(|handles| handles >= 1));
        }
    }
}
