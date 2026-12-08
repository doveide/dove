//! Dictate from the default microphone: prints partials as you speak, and the
//! final text after you press Enter.
//!
//! ```text
//! cargo run -p dove-voice --example listen [models-dir]
//! ```
//!
//! The model goes to `models-dir`, else `$DOVE_VOICE_MODELS`, else
//! `<temp>/dove-voice-models` (where the crate's tests keep it too).

use dove_voice::{Voice, VoiceEvent};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    let models_dir = std::env::args_os()
        .nth(1)
        .or_else(|| std::env::var_os("DOVE_VOICE_MODELS"))
        .map_or_else(|| std::env::temp_dir().join("dove-voice-models"), PathBuf::from);
    let voice = Voice::new(models_dir);
    let stream = match voice.start() {
        Ok(stream) => Arc::new(stream),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        },
    };
    println!("Listening. Speak, then press Enter to finish.");
    {
        let stream = stream.clone();
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_line(&mut String::new());
            stream.stop();
        });
    }

    let mut level = 0.0;
    let mut partial = String::new();
    while let Some(event) = stream.recv() {
        match event {
            VoiceEvent::Level(l) => {
                level = l;
                status(level, &partial);
            },
            VoiceEvent::Partial(text) => {
                partial = text;
                status(level, &partial);
            },
            VoiceEvent::Downloading { done, total } => {
                print!("\r\x1b[2KDownloading the speech model: {:.1} of {:.1} MB", done as f64 / 1e6, total as f64 / 1e6);
                let _ = std::io::stdout().flush();
            },
            VoiceEvent::Final(text) => {
                println!("\r\x1b[2KFinal: {text}");
                return;
            },
            VoiceEvent::Error(message) | VoiceEvent::MicrophoneDenied(message) => {
                eprintln!("\r\x1b[2K{message}");
                std::process::exit(1);
            },
        }
    }
}

/// One live line: a level meter, then the latest partial.
fn status(level: f32, partial: &str) {
    const WIDTH: usize = 20;
    let filled = (level * WIDTH as f32).round() as usize;
    let meter: String = (0..WIDTH).map(|i| if i < filled { '#' } else { '.' }).collect();
    // Keep to one line: the tail of a long partial.
    let tail: String = {
        let chars: Vec<char> = partial.chars().collect();
        chars[chars.len().saturating_sub(90)..].iter().collect()
    };
    print!("\r\x1b[2K[{meter}] {tail}");
    let _ = std::io::stdout().flush();
}
