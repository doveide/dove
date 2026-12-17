//! Benchmark `transcribe.cpp` catalog models and Silero VAD v6.2 on the test
//! fixture (`jfk.wav`: 3 s, 11 s, 44 s, and 121 s clips), best of three runs.
//!
//! ```text
//! cargo run -p dove-voice --example bench [models-dir] [model-id ...]
//! ```
//!
//! Any already-downloaded catalog models found in `models-dir` (or
//! `$DOVE_VOICE_MODELS`, else `<temp>/dove-voice-models`) are benchmarked on
//! CPU (and on the GPU backend where enabled). Pass one or more catalog IDs
//! (e.g. `parakeet-unified-en-0.6b`, `moonshine-streaming-small`,
//! `whisper-base.en`) to select specific models.

use dove_voice::catalog::{self, CatalogModel};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use transcribe_cpp::{Backend, Model, ModelOptions, RunOptions, SessionOptions, TimestampKind, VadOptions, VadSessionOptions};

const SAMPLE_RATE: usize = 16_000;
const RUNS: usize = 3;

fn main() {
    transcribe_cpp::init_logging();
    let _ = transcribe_cpp::init_backends_default();

    let mut args = std::env::args().skip(1);
    let mut models_dir =
        std::env::var_os("DOVE_VOICE_MODELS").map_or_else(|| std::env::temp_dir().join("dove-voice-models"), PathBuf::from);
    let mut requested: Vec<&'static CatalogModel> = Vec::new();

    if let Some(first) = args.next() {
        if let Some(model) = catalog::by_id(&first) {
            requested.push(model);
        } else {
            models_dir = PathBuf::from(first);
        }
    }
    for id in args {
        match catalog::by_id(&id) {
            Some(model) => requested.push(model),
            None => {
                eprintln!("unknown model id `{id}`");
                std::process::exit(1);
            }
        }
    }

    let targets: Vec<(&'static CatalogModel, PathBuf)> = if requested.is_empty() {
        catalog::catalog()
            .iter()
            .filter_map(|m| {
                let p = models_dir.join(m.file_name());
                p.is_file().then_some((m, p))
            })
            .collect()
    } else {
        requested
            .into_iter()
            .map(|m| {
                let p = require(&models_dir, m.file_name());
                (m, p)
            })
            .collect()
    };

    if targets.is_empty() {
        eprintln!(
            "No downloaded models found in {}. Run `cargo test -p dove-voice -- --ignored` or the `listen` example once first.",
            models_dir.display()
        );
        std::process::exit(1);
    }

    let fixture = fixture();
    let clips: Vec<(&str, Vec<f32>)> = vec![
        ("3 s", fixture[..3 * SAMPLE_RATE].to_vec()),
        ("11 s", fixture.clone()),
        ("44 s", fixture.repeat(4)),
        ("121 s", fixture.repeat(11)),
    ];

    println!("{:<40} {}", "", clips.iter().map(|(name, _)| format!("{name:>10}")).collect::<String>());
    let backends: &[(&str, Backend)] = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        &[("CPU", Backend::Cpu), ("GPU", Backend::Auto)]
    } else {
        &[("CPU", Backend::Cpu)]
    };

    for (entry, path) in &targets {
        for &(label, backend) in backends {
            let started = Instant::now();
            let model = Model::load_with(path, &ModelOptions { backend, ..Default::default() }).expect("the model loads");
            let loaded = started.elapsed();
            let mut session = model.session_with(&SessionOptions { n_threads: threads(), ..Default::default() }).expect("a session");
            let mut first = None;
            let mut row = String::new();
            let language = entry.languages.contains(&"en").then(|| "en".to_string());
            let options = RunOptions { timestamps: TimestampKind::None, language, ..Default::default() };
            for (_, clip) in &clips {
                let mut best: Option<Duration> = None;
                let mut too_long = false;
                for _ in 0..RUNS {
                    let started = Instant::now();
                    match session.run(clip, &options) {
                        Ok(_) => {
                            let took = started.elapsed();
                            first.get_or_insert(took);
                            best = Some(best.map_or(took, |prev| prev.min(took)));
                        }
                        Err(transcribe_cpp::Error::InputTooLong(_)) => {
                            too_long = true;
                            break;
                        }
                        Err(e) => panic!("transcribe runs: {e}"),
                    }
                }
                if too_long {
                    row.push_str(&format!("{:>10}", "n/a"));
                } else {
                    row.push_str(&format!("{:>10}", ms(best.unwrap_or_default())));
                }
            }
            let title = format!("{} ({label})", entry.id);
            println!("{title:<40} {row}   (load {}, first pass {})", ms(loaded), ms(first.unwrap_or_default()));
        }
    }

    let vad_path = models_dir.join("silero-vad-v6.2-F32.gguf");
    if vad_path.is_file() {
        let vad_model = Model::load_with(&vad_path, &ModelOptions { backend: Backend::Cpu, ..Default::default() }).expect("VAD loads");
        for n_threads in [1, threads()] {
            let mut session = vad_model.vad_session_with(&VadSessionOptions { n_threads }).expect("VAD session");
            let row: String = clips
                .iter()
                .map(|(_, clip)| {
                    let best = (0..RUNS)
                        .map(|_| {
                            let started = Instant::now();
                            session.run(clip, &VadOptions::default()).expect("VAD runs");
                            started.elapsed()
                        })
                        .min()
                        .unwrap_or_default();
                    format!("{:>10}", ms(best))
                })
                .collect();
            println!("{:<40} {row}", format!("Silero VAD v6.2 (CPU, {n_threads} threads)"));
        }
    }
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
        eprintln!("{} is missing in {}", file, dir.display());
        std::process::exit(1);
    }
    path
}

/// 11 s of JFK's 1961 inaugural address (public domain, 16 kHz mono).
fn fixture() -> Vec<f32> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/jfk.wav");
    let mut reader = hound::WavReader::open(path).expect("the fixture");
    reader.samples::<i16>().map(|s| f32::from(s.expect("a sample")) / 32_768.0).collect()
}
