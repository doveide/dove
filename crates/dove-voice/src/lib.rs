//! Voice input for dove: the default microphone (cpal), transcribed locally by
//! whisper.cpp (whisper-rs) on the CPU.
//!
//! [`Voice::start`] begins a [`VoiceStream`]: recording starts at once, the
//! model (ggml `base.en`) is downloaded into the models directory on first
//! use and verified by SHA-256, then the growing recording is re-transcribed
//! about every 700 ms ([`VoiceEvent::Partial`]). [`VoiceStream::stop`] ends
//! the recording and transcribes all of it once more ([`VoiceEvent::Final`]);
//! [`VoiceStream::cancel`] throws everything away. After the first download
//! it works offline.

mod capture;
mod level;
mod model;
mod resample;
mod transcribe;

use model::{BASE_EN, DownloadError};
use smol::channel::{Receiver, Sender};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use transcribe::Transcriber;
use whisper_rs::{WhisperContext, WhisperContextParameters};

/// whisper's input rate: everything is resampled to 16 kHz mono.
pub(crate) const SAMPLE_RATE: u32 = 16_000;
/// How often the growing recording is re-transcribed.
const PARTIAL_INTERVAL: Duration = Duration::from_millis(700);
/// No partial until there's this much audio (0.3 s).
const MIN_PARTIAL_SAMPLES: usize = SAMPLE_RATE as usize * 3 / 10;

#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEvent {
    /// The input level, 0..=1 (-60 dBFS to full scale), about 30 times a second.
    Level(f32),
    /// Everything heard so far: replaces the previous partial.
    Partial(String),
    /// The transcription of the whole recording, after [`VoiceStream::stop`]
    /// (empty if nothing was said). The stream ends after it.
    Final(String),
    /// The speech model is downloading (first use only), in bytes.
    Downloading { done: u64, total: u64 },
    /// Voice input failed (no microphone, access denied, the download
    /// failed…), as a sentence for the user. The stream ends after it.
    Error(String),
}

/// Voice input. Clones share the loaded model, so keep one around.
#[derive(Clone)]
pub struct Voice {
    inner: Arc<Inner>,
}

struct Inner {
    models_dir: PathBuf,
    /// Loaded on first use, then kept for later recordings.
    model: Mutex<Option<Arc<WhisperContext>>>,
}

impl Voice {
    /// Voice input keeping its speech model in `models_dir`.
    pub fn new(models_dir: PathBuf) -> Self {
        Self { inner: Arc::new(Inner { models_dir, model: Mutex::new(None) }) }
    }

    /// Start recording from the default microphone. Failures from then on
    /// (no microphone, access denied, the download) arrive as
    /// [`VoiceEvent::Error`]; this only fails if the voice thread can't start.
    pub fn start(&self) -> anyhow::Result<VoiceStream> {
        let (events_tx, events) = smol::channel::unbounded();
        let control = Arc::new(Control::default());
        let voice = self.clone();
        let session_control = control.clone();
        thread::Builder::new()
            .name("dove-voice".into())
            .spawn(move || run(voice, session_control, events_tx))
            .map_err(|e| anyhow::anyhow!("couldn't start voice input: {e}"))?;
        Ok(VoiceStream { events, control })
    }

    /// The loaded model, downloading and loading it first if needed.
    fn model(&self, control: &Control, events: &Sender<VoiceEvent>) -> Result<Arc<WhisperContext>, DownloadError> {
        let mut slot = self.inner.model.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(model) = slot.as_ref() {
            return Ok(model.clone());
        }
        let path = model::ensure(
            &BASE_EN,
            &self.inner.models_dir,
            &mut |done, total| {
                let _ = events.try_send(VoiceEvent::Downloading { done, total });
            },
            &|| control.state() == ENDED,
        )?;
        whisper_rs::install_logging_hooks();
        let params = WhisperContextParameters { use_gpu: false, ..Default::default() };
        let context = WhisperContext::new_with_params(&path, params).map_err(|e| {
            // Right size but unreadable: download it afresh next time.
            let _ = std::fs::remove_file(&path);
            DownloadError::Failed(format!("The speech model couldn't be loaded ({e}). It will be downloaded again next time."))
        })?;
        let model = Arc::new(context);
        *slot = Some(model.clone());
        Ok(model)
    }
}

/// One recording. Events arrive in order and end with one `Final` or `Error`
/// (or nothing more, once cancelled). Dropping it without [`stop`] cancels.
///
/// [`stop`]: VoiceStream::stop
pub struct VoiceStream {
    events: Receiver<VoiceEvent>,
    control: Arc<Control>,
}

impl VoiceStream {
    /// The next event, blocking; `None` once the stream has ended.
    pub fn recv(&self) -> Option<VoiceEvent> {
        self.events.recv_blocking().ok()
    }

    /// The events as an async channel (closed once the stream has ended).
    pub fn events(&self) -> Receiver<VoiceEvent> {
        self.events.clone()
    }

    /// Stop recording: the whole recording is transcribed once more and
    /// arrives as [`VoiceEvent::Final`].
    pub fn stop(&self) {
        self.control.request(STOPPING);
    }

    /// Stop recording and drop everything: no further events, no text.
    pub fn cancel(&self) {
        self.control.request(ENDED);
        self.events.close();
        while self.events.try_recv().is_ok() {}
    }
}

impl Drop for VoiceStream {
    fn drop(&mut self) {
        if self.control.state() == RUNNING {
            self.cancel();
        }
    }
}

const RUNNING: u8 = 0;
const STOPPING: u8 = 1;
/// Cancelled, or failed (with `Control::failure`).
const ENDED: u8 = 2;

/// The session's state, shared by the stream handle, the session thread, the
/// audio callback and whisper's abort callback.
#[derive(Default)]
pub(crate) struct Control {
    state: AtomicU8,
    /// Why the capture failed, for the session thread to report.
    failure: Mutex<Option<String>>,
    wake: Condvar,
}

impl Control {
    fn state(&self) -> u8 {
        self.state.load(Ordering::SeqCst)
    }

    /// Move forward to `state` (never back), waking the session thread.
    fn request(&self, state: u8) {
        self.state.fetch_max(state, Ordering::SeqCst);
        let _guard = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.notify_all();
    }

    /// End the session with an error.
    pub(crate) fn fail(&self, message: String) {
        let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        if self.state() != ENDED {
            failure.get_or_insert(message);
        }
        self.state.store(ENDED, Ordering::SeqCst);
        self.wake.notify_all();
    }

    fn take_failure(&self) -> Option<String> {
        self.failure.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Sleep until `deadline` or a state change.
    fn wait_until(&self, deadline: Instant) {
        let mut guard = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        while self.state() == RUNNING {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else { return };
            guard = self.wake.wait_timeout(guard, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// The session thread: record, load the model, stream partials, then the final.
fn run(voice: Voice, control: Arc<Control>, events: Sender<VoiceEvent>) {
    let audio = Arc::new(Mutex::new(Vec::new()));
    let capture = match capture::start(audio.clone(), events.clone(), control.clone()) {
        Ok(capture) => capture,
        Err(message) => {
            let _ = events.try_send(VoiceEvent::Error(message));
            return;
        },
    };
    // The microphone records while the model downloads and loads.
    let model = match voice.model(&control, &events) {
        Ok(model) => model,
        Err(DownloadError::Cancelled) => return end_failed(&control, &events),
        Err(DownloadError::Failed(message)) => {
            let _ = events.try_send(VoiceEvent::Error(message));
            return;
        },
    };
    let mut transcriber = match Transcriber::new(&model) {
        Ok(transcriber) => transcriber,
        Err(e) => {
            let _ = events.try_send(VoiceEvent::Error(format!("Speech recognition couldn't start: {e}.")));
            return;
        },
    };
    let text = transcribe_stream(&mut transcriber, &audio, &control, &events, move || drop(capture));
    match text {
        Some(text) => {
            let _ = events.try_send(VoiceEvent::Final(text));
        },
        None => end_failed(&control, &events),
    }
}

/// Partials every [`PARTIAL_INTERVAL`] while recording, then the final text of
/// the whole recording once stopped (after `stop_recording`); `None` if the
/// session ended (cancelled or failed) or whisper failed (already reported).
fn transcribe_stream(
    transcriber: &mut Transcriber,
    audio: &Mutex<Vec<f32>>,
    control: &Control,
    events: &Sender<VoiceEvent>,
    stop_recording: impl FnOnce(),
) -> Option<String> {
    let snapshot = || audio.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut transcribed = 0;
    let mut last = String::new();
    while control.state() == RUNNING {
        let started = Instant::now();
        let buffer = snapshot();
        if buffer.len() >= MIN_PARTIAL_SAMPLES && buffer.len() > transcribed {
            match transcriber.transcribe(&buffer, &|| control.state() != RUNNING) {
                Ok(Some(text)) => {
                    transcribed = buffer.len();
                    if text != last {
                        let _ = events.try_send(VoiceEvent::Partial(text.clone()));
                        last = text;
                    }
                },
                // Stopped or ended mid-pass: the loop condition decides.
                Ok(None) => {},
                Err(e) => {
                    let _ = events.try_send(VoiceEvent::Error(format!("Speech recognition failed: {e}.")));
                    return None;
                },
            }
        }
        control.wait_until(started + PARTIAL_INTERVAL);
    }
    if control.state() == ENDED {
        return None;
    }
    stop_recording();
    let buffer = std::mem::take(&mut *audio.lock().unwrap_or_else(|e| e.into_inner()));
    match transcriber.transcribe(&buffer, &|| control.state() == ENDED) {
        Ok(text) => text,
        Err(e) => {
            let _ = events.try_send(VoiceEvent::Error(format!("Speech recognition failed: {e}.")));
            None
        },
    }
}

/// The session ended early: report a capture failure if that was the cause
/// (a cancel reports nothing).
fn end_failed(control: &Control, events: &Sender<VoiceEvent>) {
    if let Some(message) = control.take_failure() {
        let _ = events.try_send(VoiceEvent::Error(message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream() -> (VoiceStream, Sender<VoiceEvent>) {
        let (tx, events) = smol::channel::unbounded();
        (VoiceStream { events, control: Arc::new(Control::default()) }, tx)
    }

    #[test]
    fn cancel_drops_queued_events_and_ends_the_stream() {
        let (stream, tx) = stream();
        tx.try_send(VoiceEvent::Partial("hello".into())).unwrap();
        tx.try_send(VoiceEvent::Level(0.5)).unwrap();
        stream.cancel();
        assert_eq!(stream.control.state(), ENDED);
        assert_eq!(stream.recv(), None);
        assert!(tx.try_send(VoiceEvent::Final("late".into())).is_err());
    }

    #[test]
    fn stop_wins_over_nothing_but_cancel_wins_over_stop() {
        let (stream, tx) = stream();
        stream.stop();
        assert_eq!(stream.control.state(), STOPPING);
        // Dropping a stopped stream keeps it running to the final.
        let control = stream.control.clone();
        let events = stream.events();
        drop(stream);
        assert_eq!(control.state(), STOPPING);
        tx.try_send(VoiceEvent::Final("done".into())).unwrap();
        assert_eq!(events.recv_blocking(), Ok(VoiceEvent::Final("done".into())));

        control.request(ENDED);
        control.request(STOPPING);
        assert_eq!(control.state(), ENDED);
    }

    #[test]
    fn dropping_a_running_stream_cancels_it() {
        let (stream, _tx) = stream();
        let control = stream.control.clone();
        drop(stream);
        assert_eq!(control.state(), ENDED);
    }

    #[test]
    fn a_capture_failure_is_reported_once_and_wakes_the_session() {
        let control = Arc::new(Control::default());
        let waiter = {
            let control = control.clone();
            thread::spawn(move || control.wait_until(Instant::now() + Duration::from_secs(30)))
        };
        control.fail("The microphone isn't available.".into());
        waiter.join().unwrap();
        let (tx, rx) = smol::channel::unbounded();
        end_failed(&control, &tx);
        end_failed(&control, &tx);
        assert_eq!(rx.try_recv(), Ok(VoiceEvent::Error("The microphone isn't available.".into())));
        assert!(rx.try_recv().is_err());

        // A cancel then a failure: nothing to report.
        let cancelled = Control::default();
        cancelled.request(ENDED);
        cancelled.fail("unplugged".into());
        assert_eq!(cancelled.take_failure(), None);
    }

    /// Where the transcription tests keep the downloaded model (shared with
    /// the `listen` example): `DOVE_VOICE_MODELS`, else the temp directory.
    fn models_dir() -> PathBuf {
        std::env::var_os("DOVE_VOICE_MODELS").map_or_else(|| std::env::temp_dir().join("dove-voice-models"), PathBuf::from)
    }

    /// whisper.cpp's `samples/jfk.wav`: 11 s of JFK's 1961 inaugural address
    /// (public domain), 16 kHz mono.
    fn fixture() -> Vec<f32> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/jfk.wav");
        let mut reader = hound::WavReader::open(path).unwrap();
        let spec = reader.spec();
        assert_eq!((spec.sample_rate, spec.channels), (SAMPLE_RATE, 1));
        reader.samples::<i16>().map(|s| f32::from(s.unwrap()) / 32_768.0).collect()
    }

    /// Lowercase words only, for comparing transcripts.
    fn words(text: &str) -> String {
        text.chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .collect::<String>()
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn load_model(events: &Sender<VoiceEvent>) -> Arc<WhisperContext> {
        let voice = Voice::new(models_dir());
        voice.model(&Control::default(), events).expect("the model downloads and loads")
    }

    const JFK: &str = "and so my fellow americans ask not what your country can do for you ask what you can do for your country";

    #[test]
    #[ignore = "downloads the 148 MB model on first run; run with --ignored"]
    fn transcribes_the_fixture() {
        let (tx, _rx) = smol::channel::unbounded();
        let model = load_model(&tx);
        let mut transcriber = Transcriber::new(&model).unwrap();
        let started = Instant::now();
        let text = transcriber.transcribe(&fixture(), &|| false).unwrap().unwrap();
        eprintln!("transcribed 11 s in {:?}: {text}", started.elapsed());
        assert_eq!(words(&text), JFK);
    }

    #[test]
    #[ignore = "downloads the 148 MB model on first run; run with --ignored"]
    fn streams_partials_then_the_final() {
        let (tx, rx) = smol::channel::unbounded();
        let model = load_model(&tx);
        let mut transcriber = Transcriber::new(&model).unwrap();
        let audio = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(Control::default());
        // Speak the fixture into the buffer at twice real time, then stop.
        let feeder = {
            let audio = audio.clone();
            let control = control.clone();
            thread::spawn(move || {
                for chunk in fixture().chunks(SAMPLE_RATE as usize / 10) {
                    audio.lock().unwrap().extend_from_slice(chunk);
                    thread::sleep(Duration::from_millis(50));
                }
                control.request(STOPPING);
            })
        };
        let text = transcribe_stream(&mut transcriber, &audio, &control, &tx, || {}).expect("a final text");
        feeder.join().unwrap();
        let partials: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|e| match e {
                VoiceEvent::Partial(text) => Some(text),
                _ => None,
            })
            .collect();
        eprintln!("partials: {partials:#?}\nfinal: {text}");
        assert!(partials.len() >= 2, "{partials:?}");
        assert!(JFK.starts_with(&words(&partials[0])) || words(&partials[0]).len() < 20, "{partials:?}");
        assert_eq!(words(&text), JFK);
    }

    #[test]
    #[ignore = "downloads the 148 MB model on first run; run with --ignored"]
    fn cancelling_aborts_a_running_transcription() {
        let (tx, _rx) = smol::channel::unbounded();
        let model = load_model(&tx);
        let mut transcriber = Transcriber::new(&model).unwrap();
        let control = Control::default();
        control.request(ENDED);
        let result = transcriber.transcribe(&fixture(), &|| control.state() == ENDED).unwrap();
        assert_eq!(result, None);
    }
}
