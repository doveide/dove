//! Dictation (`design/dove-composer-voice-dusk.png`): the mic button or
//! Ctrl+Space held starts a [`dove_voice`] stream; its input level draws a
//! live waveform, the partial transcript shows muted after what's typed,
//! and the final text joins the composer. The model is downloaded on
//! first use, with progress in the live row.

use std::{collections::VecDeque, path::PathBuf, time::Duration, time::Instant};

use dove_voice::{Voice, VoiceStream};
use gpui_kit::{App, Global, SharedString, Task};

/// Bars in the waveform.
pub(super) const BARS: usize = 30;
/// Level events (about 30 a second) folded into one bar, so the waveform
/// moves at a readable ~10 bars a second and spans three seconds.
const SAMPLES_PER_BAR: u8 = 3;
/// A bar at or above this level is speech (drawn in the accent); quieter
/// bars are drawn dim.
pub(super) const SPEAKING: f32 = 0.08;
/// The shortest and tallest bar, in pixels (the frame's 6–26 in a 28px row).
const BAR_MIN: f32 = 4.;
const BAR_MAX: f32 = 26.;

/// The app's one [`Voice`], which keeps the loaded model between uses.
struct VoiceService(Voice);

impl Global for VoiceService {}

/// Where the speech model lives: it is large and re-downloadable, so the
/// local (not roaming) data folder.
fn models_dir() -> PathBuf {
    dove_home::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("dove")
        .join("voice")
}

pub(super) fn service(cx: &mut App) -> Voice {
    if !cx.has_global::<VoiceService>() {
        cx.set_global(VoiceService(Voice::new(models_dir())));
    }
    cx.global::<VoiceService>().0.clone()
}

/// The waveform: the latest [`BARS`] bars, each the loudest level of its
/// [`SAMPLES_PER_BAR`] samples, oldest first.
#[derive(Default)]
pub(super) struct Wave {
    bars: VecDeque<f32>,
    loudest: f32,
    samples: u8,
}

impl Wave {
    /// Fold in a level (0..=1); true when that completed a bar.
    pub(super) fn push(&mut self, level: f32) -> bool {
        self.loudest = self.loudest.max(level.clamp(0., 1.));
        self.samples += 1;
        if self.samples < SAMPLES_PER_BAR {
            return false;
        }
        if self.bars.len() == BARS {
            self.bars.pop_front();
        }
        self.bars.push_back(self.loudest);
        self.loudest = 0.;
        self.samples = 0;
        true
    }

    pub(super) fn bars(&self) -> impl Iterator<Item = f32> + '_ {
        self.bars.iter().copied()
    }
}

/// A bar's height for `level`: square-rooted so quiet speech still shows.
pub(super) fn bar_height(level: f32) -> f32 {
    BAR_MIN + (BAR_MAX - BAR_MIN) * level.clamp(0., 1.).sqrt()
}

/// `0:07`, `1:42`, `12:05`.
pub(super) fn clock(elapsed: Duration) -> SharedString {
    let seconds = elapsed.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60).into()
}

/// What's typed with `said` after it, a space between unless the typed
/// text already ends in whitespace (or is empty).
pub(super) fn join(typed: &str, said: &str) -> String {
    let said = said.trim();
    if said.is_empty() {
        return typed.to_string();
    }
    if typed.is_empty() || typed.ends_with(char::is_whitespace) {
        format!("{typed}{said}")
    } else {
        format!("{typed} {said}")
    }
}

/// `34%` of the model downloaded, from the stream's `Downloading` event.
pub(super) fn download_label(done: u64, total: u64) -> SharedString {
    let percent = if total == 0 { 0 } else { (done.min(total) * 100 / total) as u32 };
    format!("Downloading the speech model · {percent}%").into()
}

/// A dictation in progress.
pub(super) struct Dictation {
    pub stream: VoiceStream,
    pub started: Instant,
    pub wave: Wave,
    /// The transcript so far (replaced by each partial).
    pub partial: String,
    /// The model download's progress on first use.
    pub download: Option<(u64, u64)>,
    /// Started by holding Ctrl+Space: releasing it finishes.
    pub push_to_talk: bool,
    /// Send pressed while listening: send the text once transcribed.
    pub send_when_done: bool,
    /// Stopped listening; transcribing what was heard.
    pub finishing: bool,
    pub _events: Task<()>,
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn folds_levels_into_a_rolling_wave() {
        let mut wave = Wave::default();
        assert!(!wave.push(0.1));
        assert!(!wave.push(0.9));
        assert!(wave.push(0.2), "every third sample completes a bar");
        assert_eq!(wave.bars().collect::<Vec<_>>(), [0.9]);
        for ix in 0..(BARS * 3) {
            wave.push(if ix % 3 == 0 { 0.5 } else { 2. });
        }
        assert_eq!(wave.bars().count(), BARS);
        assert!(wave.bars().all(|bar| bar == 1.), "levels clamp to 1 and old bars roll off");
    }

    #[test]
    fn sizes_bars_and_formats_the_clock() {
        assert_eq!(bar_height(0.), BAR_MIN);
        assert_eq!(bar_height(1.), BAR_MAX);
        assert!(bar_height(0.25) > (BAR_MIN + BAR_MAX) / 2. - 0.01);
        assert_eq!(clock(Duration::from_millis(7_400)), "0:07");
        assert_eq!(clock(Duration::from_secs(102)), "1:42");
        assert_eq!(download_label(34, 100), "Downloading the speech model · 34%");
        assert_eq!(download_label(0, 0), "Downloading the speech model · 0%");
    }

    #[test]
    fn joins_dictation_to_typed_text() {
        assert_eq!(join("", " hello "), "hello");
        assert_eq!(join("also make", "the reviewer check"), "also make the reviewer check");
        assert_eq!(join("line\n", "next"), "line\nnext");
        assert_eq!(join("keep", "  "), "keep");
    }
}
