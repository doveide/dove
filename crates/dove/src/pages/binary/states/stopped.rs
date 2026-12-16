//! State 7: the analysis stopped at a limit. Each file is read in its own
//! worker process; a worker that passes its memory limit (or its time
//! limit) ends, and the engine fails the call with `worker_exited` and the
//! reason (`out_of_memory`, `deadline`, `cpu_limit`). Dove says which limit
//! it was, keeps what was read, and offers to read the file again with
//! twice the memory: the limit is a setting of the engine (Settings ›
//! Binary analysis › Memory per worker), so the engine starts again with
//! it and every open binary is read again.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{WIDTH, banner, outline_button, paragraph, primary_button};
use crate::theme::Tokens;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Workers a server runs when the setting leaves it to the engine
/// (`zword-mcp --jobs`).
const ENGINE_WORKERS: u64 = 4;
/// The largest limit Settings offers for one worker.
const MOST: u64 = 16 * GIB;

/// The limit a worker hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Memory,
    /// Its wall-clock deadline for one call.
    Time,
    /// Its processor time over its life.
    Processor,
}

/// The limit a failure message names (`worker_exited: out_of_memory. …`),
/// if it names one.
pub fn limit_of(message: &str) -> Option<Limit> {
    let message = message.to_ascii_lowercase();
    if message.contains("out_of_memory") || message.contains("out of memory") {
        Some(Limit::Memory)
    } else if message.contains("worker_exited: deadline") {
        Some(Limit::Time)
    } else if message.contains("worker_exited: cpu_limit") {
        Some(Limit::Processor)
    } else {
        None
    }
}

/// Each worker's memory limit in bytes: the setting (MiB, 0 for the
/// engine's choice), else the engine's own: half of `physical` memory
/// shared by the workers, 1 to 4 GiB each, 2 GiB when unknown (Zword's
/// `isolation::default_memory_limit`).
pub fn worker_limit(setting_mb: u64, workers: Option<u64>, physical: Option<u64>) -> u64 {
    if setting_mb > 0 {
        return setting_mb * MIB;
    }
    match physical {
        Some(physical) => (physical / 2 / workers.unwrap_or(ENGINE_WORKERS).max(1)).clamp(GIB, 4 * GIB),
        None => 2 * GIB,
    }
}

/// The limit to try again with after a worker ran out of memory at
/// `current` bytes, in MiB: the next whole power-of-two GiB above it (the
/// steps Settings offers: 1, 2, 4, 8, 16 GB), while it leaves a quarter of
/// `physical` memory to the rest of the computer. `None`: no bigger limit
/// fits, so there is no Try again.
pub fn retry_limit_mb(current: u64, physical: Option<u64>) -> Option<u64> {
    let next = (current / GIB + 1).next_power_of_two() * GIB;
    let room = physical.map_or(MOST, |physical| physical / 4 * 3);
    (next <= MOST && next <= room).then_some(next / MIB)
}

/// `2 GB`, `1.5 GB`, `512 MB`.
pub fn gigabytes(bytes: u64) -> String {
    if bytes < GIB {
        return format!("{} MB", bytes / MIB);
    }
    let value = bytes as f64 / GIB as f64;
    if (value - value.round()).abs() < 0.05 { format!("{} GB", value.round() as u64) } else { format!("{value:.1} GB") }
}

/// What the banner says of `name` stopping at `limit` (`bytes` of memory).
pub fn reason_line(name: &str, limit: Limit, bytes: u64) -> String {
    match limit {
        Limit::Memory => format!(
            "Reading {name} used more than {}, the limit for one file. Dove itself kept running: each file is read in its own process.",
            gigabytes(bytes)
        ),
        Limit::Time => {
            format!("Reading {name} took longer than one step may. Dove itself kept running: each file is read in its own process.")
        }
        Limit::Processor => format!(
            "Reading {name} used all the processor time one file may. Dove itself kept running: each file is read in its own process."
        ),
    }
}

/// `41,902 functions read before it stopped are kept`.
pub fn kept_line(functions: usize) -> String {
    match functions {
        1 => "1 function read before it stopped is kept".to_owned(),
        n => format!("{} functions read before it stopped are kept", thousands(n as u64)),
    }
}

/// `41902` → `41,902`.
pub fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The state's block. `retry` is the bigger limit in MiB and what trying
/// again does; `kept` the functions read before it stopped.
pub fn render(
    reason: String,
    retry: Option<(u64, Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>)>,
    show_bytes: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    kept: Option<usize>,
    t: &Tokens,
) -> Div {
    let buttons = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .pt(px(2.))
        .when_some(retry, |this, (megabytes, retry)| {
            this.child(
                primary_button("binary-stopped-retry", format!("Try again with {}", gigabytes(megabytes * MIB)), t)
                    .on_click(move |event, window, cx| retry(event, window, cx)),
            )
        })
        .child(outline_button("binary-stopped-bytes", None, "Show bytes", t).on_click(show_bytes));
    div()
        .flex()
        .flex_col()
        .w(px(WIDTH))
        .gap(px(10.))
        .child(banner(t.red, IconName::CircleX, 15., "The analysis stopped", t).child(paragraph(reason, t)).child(buttons))
        .when_some(kept.filter(|kept| *kept > 0), |this, kept| {
            this.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .px(px(4.))
                    .child(Icon::new(IconName::CircleCheck).size(px(10.4)).text_color(t.green))
                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(kept_line(kept))),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_failure_names_the_limit() {
        let oom = "worker_exited: out_of_memory. The worker ran out of memory. Only the calls on this worker failed";
        assert_eq!(limit_of(oom), Some(Limit::Memory));
        assert_eq!(limit_of("worker_exited: deadline. The call ran past its deadline."), Some(Limit::Time));
        assert_eq!(limit_of("worker_exited: cpu_limit."), Some(Limit::Processor));
        assert_eq!(limit_of("worker_exited: stack_overflow."), None);
        assert_eq!(limit_of("not a PE file"), None);
    }

    #[test]
    fn the_engine_chooses_half_the_memory_shared_by_its_workers() {
        assert_eq!(worker_limit(2048, Some(4), Some(64 * GIB)), 2 * GIB, "the setting wins");
        assert_eq!(worker_limit(0, Some(4), Some(16 * GIB)), 2 * GIB);
        assert_eq!(worker_limit(0, None, Some(64 * GIB)), 4 * GIB, "at most 4 GB each");
        assert_eq!(worker_limit(0, Some(16), Some(8 * GIB)), GIB, "at least 1 GB each");
        assert_eq!(worker_limit(0, Some(4), None), 2 * GIB);
    }

    #[test]
    fn trying_again_doubles_the_limit_while_the_computer_has_room() {
        assert_eq!(retry_limit_mb(2 * GIB, Some(32 * GIB)), Some(4096));
        assert_eq!(retry_limit_mb(4 * GIB, Some(32 * GIB)), Some(8192));
        // An odd automatic limit goes to the next step.
        assert_eq!(retry_limit_mb(3 * GIB + 512 * MIB, Some(32 * GIB)), Some(4096));
        assert_eq!(retry_limit_mb(GIB, None), Some(2048));
        // 8 GB would leave too little of 8 GB of memory; 16 is the most.
        assert_eq!(retry_limit_mb(4 * GIB, Some(8 * GIB)), None);
        assert_eq!(retry_limit_mb(16 * GIB, Some(256 * GIB)), None);
    }

    #[test]
    fn the_words_say_how_much() {
        assert_eq!(gigabytes(2 * GIB), "2 GB");
        assert_eq!(gigabytes(3 * GIB / 2), "1.5 GB");
        assert_eq!(gigabytes(512 * MIB), "512 MB");
        assert_eq!(
            reason_line("chrome.dll", Limit::Memory, 2 * GIB),
            "Reading chrome.dll used more than 2 GB, the limit for one file. Dove itself kept running: each file is read in its own process."
        );
        assert_eq!(kept_line(41_902), "41,902 functions read before it stopped are kept");
        assert_eq!(kept_line(1), "1 function read before it stopped is kept");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }
}
