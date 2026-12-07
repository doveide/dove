//! Time whisper.cpp settings on the test fixture: CPU against the GPU (Metal
//! on Apple Silicon), the full 30 s `audio_ctx` against one sized to the
//! audio, flash attention, and the Silero VAD pass, on 3 s, 11 s, 44 s and
//! 121 s clips (the fixture cut or repeated). Best of three runs each.
//!
//! ```text
//! cargo run -p dove-voice --example bench [models-dir]
//! ```
//!
//! The models come from `models-dir`, else `$DOVE_VOICE_MODELS`, else
//! `<temp>/dove-voice-models`, where the crate's tests and the `listen`
//! example download them: run one of those first.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperVadContext, WhisperVadContextParams,
    WhisperVadParams,
};

const SAMPLE_RATE: usize = 16_000;
const RUNS: usize = 3;

fn main() {
    let models_dir = std::env::args_os()
        .nth(1)
        .or_else(|| std::env::var_os("DOVE_VOICE_MODELS"))
        .map_or_else(|| std::env::temp_dir().join("dove-voice-models"), PathBuf::from);
    let whisper = require(&models_dir, "ggml-base.en.bin");
    let vad = require(&models_dir, "ggml-silero-v5.1.2.bin");
    whisper_rs::install_logging_hooks();

    let fixture = fixture();
    let clips: Vec<(&str, Vec<f32>)> = vec![
        ("3 s", fixture[..3 * SAMPLE_RATE].to_vec()),
        ("11 s", fixture.clone()),
        ("44 s", fixture.repeat(4)),
        ("121 s", fixture.repeat(11)),
    ];

    let configs = [
        ("CPU", false, false, false),
        ("CPU + sized ctx", false, false, true),
        ("CPU + flash attn", false, true, false),
        ("CPU + flash attn + sized ctx", false, true, true),
        ("GPU + flash attn", true, true, false),
        ("GPU + flash attn + sized ctx", true, true, true),
    ];
    println!("{:<30} {}", "", clips.iter().map(|(name, _)| format!("{name:>10}")).collect::<String>());
    for (name, gpu, flash_attn, sized) in configs {
        let started = Instant::now();
        let params = WhisperContextParameters { use_gpu: gpu, flash_attn, ..Default::default() };
        let context = WhisperContext::new_with_params(&whisper, params).expect("the model loads");
        let loaded = started.elapsed();
        let mut state = context.create_state().expect("a whisper state");
        let mut first = None;
        let mut row = String::new();
        for (_, clip) in &clips {
            // A sized context covers at most 30 s.
            if sized && clip.len() > 30 * SAMPLE_RATE {
                row.push_str(&format!("{:>10}", "n/a"));
                continue;
            }
            let best = (0..RUNS)
                .map(|_| {
                    let took = transcribe(&mut state, clip, sized);
                    first.get_or_insert(took);
                    took
                })
                .min()
                .unwrap_or_default();
            row.push_str(&format!("{:>10}", ms(best)));
        }
        println!("{name:<30} {row}   (load {}, first pass {})", ms(loaded), ms(first.unwrap_or_default()));
    }

    for threads in [1, threads()] {
        let mut params = WhisperVadContextParams::new();
        params.set_n_threads(threads);
        let mut context = WhisperVadContext::new(&vad.to_string_lossy(), params).expect("the VAD model loads");
        let row: String = clips
            .iter()
            .map(|(_, clip)| {
                let best = (0..RUNS)
                    .map(|_| {
                        let started = Instant::now();
                        context.segments_from_samples(WhisperVadParams::new(), clip).expect("VAD runs");
                        started.elapsed()
                    })
                    .min()
                    .unwrap_or_default();
                format!("{:>10}", ms(best))
            })
            .collect();
        println!("{:<30} {row}", format!("Silero VAD (CPU, {threads} threads)"));
    }
}

/// One greedy pass over `audio`, as dove-voice runs it.
fn transcribe(state: &mut whisper_rs::WhisperState, audio: &[f32], sized: bool) -> Duration {
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_n_threads(threads());
    params.set_language(Some("en"));
    params.set_no_timestamps(true);
    params.set_no_context(true);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    if sized {
        params.set_audio_ctx((audio.len() / 320 + 64).min(1500) as i32);
    }
    let started = Instant::now();
    state.full(params, audio).expect("whisper runs");
    started.elapsed()
}

fn threads() -> i32 {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    (logical / 2).clamp(1, 8) as i32
}

fn ms(duration: Duration) -> String {
    format!("{} ms", duration.as_millis())
}

fn require(dir: &Path, file: &str) -> PathBuf {
    let path = dir.join(file);
    if !path.is_file() {
        eprintln!(
            "{} is missing: run `cargo test -p dove-voice -- --ignored` or the `listen` example once to download it.",
            path.display()
        );
        std::process::exit(1);
    }
    path
}

/// whisper.cpp's `samples/jfk.wav` (11 s, 16 kHz mono).
fn fixture() -> Vec<f32> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/jfk.wav");
    let mut reader = hound::WavReader::open(path).expect("the fixture");
    reader.samples::<i16>().map(|s| f32::from(s.expect("a sample")) / 32_768.0).collect()
}
