//! The speedscope file format
//! (<https://www.speedscope.app/file-format-schema.json>), which py-spy
//! (`--format speedscope`) and dotnet-trace (`--format Speedscope`) write.
//!
//! A file holds profiles, one per thread: sampled ones (stacks, root first,
//! with weights) and evented ones (open and close events of frames over
//! time), turned here into samples between consecutive events.

use std::path::PathBuf;

use serde::Deserialize;

use crate::model::{Builder, Profile, Source, Thread};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    shared: Shared,
    profiles: Vec<RawProfile>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    exporter: Option<String>,
}

#[derive(Deserialize)]
struct Shared {
    frames: Vec<RawFrame>,
}

#[derive(Deserialize)]
struct RawFrame {
    name: String,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    line: Option<u32>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum RawProfile {
    #[serde(rename_all = "camelCase")]
    Sampled {
        #[serde(default)]
        name: Option<String>,
        unit: String,
        #[serde(default)]
        start_value: f64,
        #[serde(default)]
        end_value: f64,
        samples: Vec<Vec<usize>>,
        weights: Vec<f64>,
    },
    #[serde(rename_all = "camelCase")]
    Evented {
        #[serde(default)]
        name: Option<String>,
        unit: String,
        #[serde(default)]
        start_value: f64,
        #[serde(default)]
        end_value: f64,
        events: Vec<Event>,
    },
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    at: f64,
    frame: usize,
}

/// Whether `bytes` look like a speedscope file.
pub fn sniff(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    head.contains("speedscope") || (head.contains("\"profiles\"") && head.contains("\"shared\""))
}

/// Nanoseconds in one `unit`; `None` for units that are not time.
fn unit_ns(unit: &str) -> Option<f64> {
    match unit {
        "nanoseconds" => Some(1.),
        "microseconds" => Some(1e3),
        "milliseconds" => Some(1e6),
        "seconds" => Some(1e9),
        _ => None,
    }
}

pub fn parse(bytes: &[u8], name: &str) -> Result<Profile, String> {
    let file: File = serde_json::from_slice(bytes).map_err(|err| format!("Not a speedscope file: {err}"))?;
    let exporter = file.exporter.as_deref().unwrap_or("");
    let source = if exporter.starts_with("py-spy") {
        Source::PySpy
    } else if exporter.to_ascii_lowercase().contains("dotnet") || exporter.contains("TraceEvent") {
        Source::DotnetTrace
    } else {
        Source::Speedscope
    };
    // py-spy samples 100 times a second by default and writes counts.
    let count_ns = if source == Source::PySpy { 1e7 } else { 1e6 };
    let mut builder = Builder::new(file.name.clone().unwrap_or_else(|| name.to_owned()), source, "cpu");
    if source == Source::PySpy {
        builder.profile.kind = "wall";
    }

    // Functions are a name and file; each speedscope frame is a line in one.
    let frames: Vec<u32> = file
        .shared
        .frames
        .iter()
        .map(|frame| {
            let file = frame.file.as_ref().filter(|file| !file.is_empty()).map(PathBuf::from);
            // dotnet-trace names frames `Module!Namespace.Type.Method(…)`.
            let (module, name) = match frame.name.split_once('!') {
                Some((module, name)) if file.is_none() && !module.contains(' ') => {
                    (Some(builder.module(module, None, None)), name)
                }
                _ => (None, frame.name.as_str()),
            };
            let func = builder.func(name, file, 0, module);
            builder.frame(func, frame.line.unwrap_or(0), None)
        })
        .collect();
    let frame = |index: usize| -> Result<u32, String> {
        frames.get(index).copied().ok_or_else(|| format!("Frame {index} is not in the file"))
    };

    let mut start = f64::MAX;
    let mut end = f64::MIN;
    let mut interval = f64::MAX;
    for profile in &file.profiles {
        match profile {
            RawProfile::Sampled {
                name,
                unit,
                start_value,
                end_value,
                samples,
                weights,
            } => {
                let scale = unit_ns(unit).unwrap_or(count_ns);
                let thread = builder.thread(Thread {
                    name: name.clone().unwrap_or_default(),
                    ..Thread::default()
                });
                let mut now = start_value * scale;
                start = start.min(now);
                for (stack, weight) in samples.iter().zip(weights) {
                    let weight = weight * scale;
                    let ids = stack.iter().map(|&index| frame(index)).collect::<Result<Vec<_>, _>>()?;
                    if let Some(stack) = builder.stack_of(ids) {
                        builder.sample(stack, now, weight, thread);
                        if weight > 0. {
                            interval = interval.min(weight);
                        }
                    }
                    now += weight;
                }
                end = end.max(now).max(end_value * scale);
            }
            RawProfile::Evented {
                name,
                unit,
                start_value,
                end_value,
                events,
            } => {
                let scale = unit_ns(unit).unwrap_or(1e6);
                let thread = builder.thread(Thread {
                    name: name.clone().unwrap_or_default(),
                    ..Thread::default()
                });
                start = start.min(start_value * scale);
                end = end.max(end_value * scale);
                let mut open: Vec<u32> = Vec::new();
                let mut last = events.first().map_or(*start_value, |event| event.at);
                for event in events {
                    if event.at > last && !open.is_empty() {
                        let stack = builder.stack_of(open.iter().copied()).expect("open frames");
                        let weight = (event.at - last) * scale;
                        builder.sample(stack, last * scale, weight, thread);
                        interval = interval.min(weight);
                    }
                    last = last.max(event.at);
                    match event.kind.as_str() {
                        "O" => open.push(frame(event.frame)?),
                        "C" => {
                            let closing = frame(event.frame)?;
                            // Close the innermost frame that matches (files
                            // can close out of order after a lost event).
                            if let Some(at) = open.iter().rposition(|&frame| frame == closing) {
                                open.truncate(at);
                            }
                        }
                        other => return Err(format!("Unknown speedscope event type {other}")),
                    }
                }
            }
        }
    }
    if builder.profile.samples.is_empty() {
        return Err("The profile has no samples".into());
    }
    // Times relative to the start.
    if start.is_finite() {
        for sample in &mut builder.profile.samples {
            sample.time -= start;
        }
        builder.profile.duration = (end - start).max(0.);
    }
    builder.profile.interval = if interval.is_finite() { interval } else { count_ns };
    Ok(builder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_py_spy_samples() {
        let json = br#"{
          "$schema": "https://www.speedscope.app/file-format-schema.json",
          "exporter": "py-spy@0.3.14",
          "name": "py-spy profile",
          "shared": {"frames": [
            {"name": "<module>", "file": "app.py", "line": 30},
            {"name": "work", "file": "app.py", "line": 12},
            {"name": "work", "file": "app.py", "line": 13},
            {"name": "parse", "file": "lib.py", "line": 5}
          ]},
          "profiles": [{"type": "sampled", "name": "MainThread", "unit": "none",
            "startValue": 0, "endValue": 4,
            "samples": [[0, 1], [0, 2], [0, 2, 3], [0, 2, 3]],
            "weights": [1, 1, 1, 1]}]
        }"#;
        assert!(sniff(json));
        let profile = parse(json, "x.json").unwrap();
        assert_eq!(profile.source, Some(Source::PySpy));
        assert_eq!(profile.samples.len(), 4);
        // Two lines of `work` are one function.
        assert_eq!(profile.funcs.iter().filter(|func| func.name == "work").count(), 1);
        assert_eq!(profile.samples[3].time, 3e7);
        assert_eq!(profile.samples[3].weight, 1e7);
        let leaf = profile.stacks[profile.samples[2].stack as usize].frame;
        assert_eq!(profile.func_of(leaf).name, "parse");
    }

    #[test]
    fn turns_events_into_samples() {
        let json = br#"{
          "exporter": "Microsoft.Diagnostics.TraceEvent@3.1",
          "shared": {"frames": [
            {"name": "app!Program.Main"}, {"name": "app!Program.Hot"}, {"name": "System.Private.CoreLib!System.String.Concat"}
          ]},
          "profiles": [{"type": "evented", "name": "Thread (1)", "unit": "milliseconds",
            "startValue": 0, "endValue": 10,
            "events": [
              {"type": "O", "frame": 0, "at": 0},
              {"type": "O", "frame": 1, "at": 2},
              {"type": "O", "frame": 2, "at": 5},
              {"type": "C", "frame": 2, "at": 6},
              {"type": "C", "frame": 1, "at": 9},
              {"type": "C", "frame": 0, "at": 10}
            ]}]
        }"#;
        let profile = parse(json, "trace.speedscope.json").unwrap();
        assert_eq!(profile.source, Some(Source::DotnetTrace));
        let weights: Vec<f64> = profile.samples.iter().map(|sample| sample.weight / 1e6).collect();
        assert_eq!(weights, [2., 3., 1., 3., 1.]);
        assert_eq!(profile.duration, 10e6);
        let hot = profile.funcs.iter().find(|func| func.name == "Program.Hot").unwrap();
        assert_eq!(profile.modules[hot.module.unwrap() as usize].name, "app");
    }
}
