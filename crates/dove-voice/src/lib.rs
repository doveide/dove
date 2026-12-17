//! Voice input for dove: the default microphone (cpal), transcribed locally by
//! `transcribe.cpp` (GGUF/ggml), on the GPU on Apple Silicon (Metal), else on
//! the CPU.
//!
//! [`Voice::start`] begins a [`VoiceStream`]: recording starts at once, the
//! selected speech model from [`catalog`] and the Silero VAD v6.2 model are
//! downloaded into the models directory on first use and verified by SHA-256.
//! The recording is cut into chunks at pauses in the speech: each chunk is
//! decoded once when it ends and its text kept, and about every 700 ms the
//! open chunk is decoded again for a [`VoiceEvent::Partial`].
//! [`VoiceStream::stop`] ends the recording and decodes the open chunk once
//! more, in full ([`VoiceEvent::Final`]), so the wait after stopping doesn't
//! grow with the recording. [`VoiceStream::cancel`] throws everything away.
//! Without the VAD (it couldn't be downloaded or failed), the whole recording
//! is decoded on each pass instead. After the first download it works offline.
//!
//! The model stays loaded between recordings and is unloaded after
//! [`IDLE_UNLOAD`] unused; [`Voice::warm_up`] loads it ahead of a recording.

mod capture;
pub mod catalog;
mod level;
mod model;
mod resample;
mod transcribe;
mod vad;

pub use catalog::CatalogModel;

use catalog::SILERO_VAD;
use model::DownloadError;
use smol::channel::{Receiver, Sender};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, Weak};
use std::thread;
use std::time::{Duration, Instant};
use transcribe::{Pass, Transcriber};
use transcribe_cpp::{Backend, CancelToken, Error as TranscribeError, Model, ModelOptions};
use vad::Vad;

/// Speech engine's input rate: everything is resampled to 16 kHz mono.
pub(crate) const SAMPLE_RATE: u32 = 16_000;
/// How often the open chunk is decoded again.
const PARTIAL_INTERVAL: Duration = Duration::from_millis(700);
/// No partial until there's this much audio (0.3 s).
const MIN_PARTIAL_SAMPLES: usize = SAMPLE_RATE as usize * 3 / 10;
/// How long the model stays loaded unused.
pub const IDLE_UNLOAD: Duration = Duration::from_secs(10 * 60);
/// Whether to ask `transcribe.cpp` for a GPU backend (Metal on Apple Silicon;
/// Vulkan on Windows x64 / Linux is tracked in #602).
const GPU: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

static ENGINE_INIT: Once = Once::new();

fn init_engine() {
    ENGINE_INIT.call_once(|| {
        transcribe_cpp::init_logging();
        if let Err(e) = transcribe_cpp::init_backends_default() {
            log::warn!("voice: transcribe.cpp backend init failed: {e}");
        }
    });
}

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
    catalog_model: &'static CatalogModel,
    loaded: Mutex<Loaded>,
    /// A [`Voice::warm_up`] is loading the model.
    warming: AtomicBool,
    /// [`IDLE_UNLOAD`], shorter in tests.
    idle_unload: Duration,
}

/// What stays loaded between recordings.
struct Loaded {
    /// Loaded on first use (or by [`Voice::warm_up`]), unloaded when idle.
    model: Option<Arc<Model>>,
    /// The VAD, while no recording holds it.
    vad: Option<Vad>,
    /// When a recording last let go of the model, or it was loaded.
    last_used: Instant,
    /// [`watch_idle`] is running.
    watched: bool,
}

impl Voice {
    /// Voice input keeping its speech models in `models_dir`, using the
    /// catalog's default model.
    pub fn new(models_dir: PathBuf) -> Self {
        Self::with_model(models_dir, catalog::default_model())
    }

    /// Voice input configured to use a specific [`CatalogModel`].
    pub fn with_model(models_dir: PathBuf, catalog_model: &'static CatalogModel) -> Self {
        Self::with_idle_unload(models_dir, catalog_model, IDLE_UNLOAD)
    }

    /// The catalog model this [`Voice`] instance uses.
    pub fn model_info(&self) -> &'static CatalogModel {
        self.inner.catalog_model
    }

    fn with_idle_unload(models_dir: PathBuf, catalog_model: &'static CatalogModel, idle_unload: Duration) -> Self {
        let loaded = Loaded { model: None, vad: None, last_used: Instant::now(), watched: false };
        Self {
            inner: Arc::new(Inner { models_dir, catalog_model, loaded: Mutex::new(loaded), warming: AtomicBool::new(false), idle_unload }),
        }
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

    /// Load the speech model in the background, so the next [`start`] doesn't
    /// wait for it: a load takes a moment, and the first one after an update
    /// compiles the GPU's shaders, which can take seconds. Call it when voice
    /// input is about to be used. Does nothing if the model is loaded or
    /// loading, or was never downloaded: it never downloads.
    ///
    /// [`start`]: Voice::start
    pub fn warm_up(&self) {
        if self.loaded().model.is_some() || model::present(&self.inner.catalog_model.spec, &self.inner.models_dir).is_none() {
            return;
        }
        if self.inner.warming.swap(true, Ordering::SeqCst) {
            return;
        }
        let voice = self.clone();
        let spawned = thread::Builder::new().name("dove-voice-warm-up".into()).spawn(move || {
            let (events, _) = smol::channel::unbounded();
            let control = Control::default();
            match voice.model(&control, &events) {
                Ok(model) => {
                    // The first pass sets up the GPU's kernels: get it done on
                    // a second of silence.
                    let warmed = Transcriber::new(&model).and_then(|mut transcriber| {
                        let silence = [0.0; SAMPLE_RATE as usize];
                        transcriber.transcribe(&silence, &Pass::default(), &control.end_cancel)
                    });
                    if let Err(e) = warmed {
                        log::warn!("voice: warming up the speech model failed: {e}");
                    }
                }
                Err(DownloadError::Failed(message)) => log::warn!("voice: warming up the speech model failed: {message}"),
                Err(DownloadError::Cancelled) => {}
            }
            voice.inner.warming.store(false, Ordering::SeqCst);
        });
        if let Err(e) = spawned {
            self.inner.warming.store(false, Ordering::SeqCst);
            log::warn!("voice: couldn't start warming up the speech model: {e}");
        }
    }

    fn loaded(&self) -> MutexGuard<'_, Loaded> {
        self.inner.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The loaded model, downloading and loading it first if needed.
    fn model(&self, control: &Control, events: &Sender<VoiceEvent>) -> Result<Arc<Model>, DownloadError> {
        let mut loaded = self.loaded();
        if let Some(model) = loaded.model.as_ref() {
            return Ok(model.clone());
        }
        let path = model::ensure(
            &self.inner.catalog_model.spec,
            &self.inner.models_dir,
            &mut |done, total| {
                let _ = events.try_send(VoiceEvent::Downloading { done, total });
            },
            &|| control.state() == ENDED,
        )?;
        init_engine();
        let options = ModelOptions { backend: if GPU { Backend::Auto } else { Backend::Cpu }, ..Default::default() };
        let started = Instant::now();
        let context = Model::load_with(&path, &options).map_err(|e| {
            if matches!(e, transcribe_cpp::Error::ModelLoad(_)) {
                // Right size but unreadable: download it afresh next time.
                let _ = std::fs::remove_file(&path);
                DownloadError::Failed(format!("The speech model couldn't be loaded ({e}). It will be downloaded again next time."))
            } else {
                DownloadError::Failed(format!("The speech model couldn't be loaded ({e})."))
            }
        })?;
        log::info!(
            "voice: loaded {} ({} on {}) in {:?}",
            self.inner.catalog_model.id,
            context.arch(),
            context.backend(),
            started.elapsed()
        );
        let model = Arc::new(context);
        loaded.model = Some(model.clone());
        loaded.last_used = Instant::now();
        if !loaded.watched {
            let inner = Arc::downgrade(&self.inner);
            match thread::Builder::new().name("dove-voice-idle".into()).spawn(move || watch_idle(inner)) {
                Ok(_) => loaded.watched = true,
                Err(e) => log::warn!("voice: couldn't start the idle unloader: {e}"),
            }
        }
        Ok(model)
    }

    /// The VAD, downloading its model (~1.2 MB) on first use; `None` if it
    /// can't be had, and recordings are then decoded whole.
    fn vad(&self, control: &Control) -> Option<Vad> {
        if let Some(vad) = self.loaded().vad.take() {
            return Some(vad);
        }
        let path = match model::ensure(&SILERO_VAD, &self.inner.models_dir, &mut |_, _| {}, &|| control.state() == ENDED) {
            Ok(path) => path,
            Err(DownloadError::Cancelled) => return None,
            Err(DownloadError::Failed(message)) => {
                log::warn!("voice: no VAD, decoding whole recordings: {message}");
                return None;
            }
        };
        init_engine();
        Vad::new(&path)
            .inspect_err(|e| {
                log::warn!("voice: the VAD couldn't be loaded, decoding whole recordings: {e}");
                // Right size but unreadable: download it afresh next time.
                let _ = std::fs::remove_file(&path);
            })
            .ok()
    }

    /// A recording is done with the model: keep its VAD for the next one, and
    /// start the idle clock.
    fn release(&self, vad: Option<Vad>) {
        let mut loaded = self.loaded();
        if vad.is_some() {
            loaded.vad = vad;
        }
        loaded.last_used = Instant::now();
    }
}

/// Unload the model once no recording has used it for `idle_unload`. Ends
/// with the unload, or once the last [`Voice`] is gone.
fn watch_idle(inner: Weak<Inner>) {
    loop {
        let Some(strong) = inner.upgrade() else { return };
        let wait = {
            let mut loaded = strong.loaded.lock().unwrap_or_else(|e| e.into_inner());
            // A recording holds a reference while it runs.
            let in_use = loaded.model.as_ref().is_some_and(|model| Arc::strong_count(model) > 1);
            let idle = loaded.last_used.elapsed();
            if loaded.model.is_none() || (!in_use && idle >= strong.idle_unload) {
                if loaded.model.take().is_some() {
                    log::info!("voice: unloaded the speech model after {idle:?} unused");
                }
                loaded.vad = None;
                loaded.watched = false;
                return;
            }
            if in_use { strong.idle_unload } else { strong.idle_unload - idle }
        };
        drop(strong);
        thread::sleep(wait);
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

    /// Stop recording: what's left of it is transcribed and the whole text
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
/// audio callback and `transcribe.cpp`'s cancellation tokens.
#[derive(Default)]
pub(crate) struct Control {
    state: AtomicU8,
    /// Triggered as soon as recording stops or is cancelled (cuts partials short).
    stop_cancel: CancelToken,
    /// Triggered only when cancelled or failed (cuts commits and final pass short).
    end_cancel: CancelToken,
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
        if state >= STOPPING {
            self.stop_cancel.cancel();
        }
        if state >= ENDED {
            self.end_cancel.cancel();
        }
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
        self.stop_cancel.cancel();
        self.end_cancel.cancel();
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

/// The session thread: record, load the models, stream partials, then the final.
fn run(voice: Voice, control: Arc<Control>, events: Sender<VoiceEvent>) {
    let audio = Arc::new(Mutex::new(Vec::new()));
    let capture = match capture::start(audio.clone(), events.clone(), control.clone()) {
        Ok(capture) => capture,
        Err(message) => {
            let _ = events.try_send(VoiceEvent::Error(message));
            return;
        }
    };
    // The microphone records while the models download and load.
    let model = match voice.model(&control, &events) {
        Ok(model) => model,
        Err(DownloadError::Cancelled) => return end_failed(&control, &events),
        Err(DownloadError::Failed(message)) => {
            let _ = events.try_send(VoiceEvent::Error(message));
            return;
        }
    };
    let mut vad = voice.vad(&control);
    let mut transcriber = match Transcriber::new(&model) {
        Ok(transcriber) => transcriber,
        Err(e) => {
            voice.release(vad);
            let _ = events.try_send(VoiceEvent::Error(format!("Speech recognition couldn't start: {e}.")));
            return;
        }
    };
    let text = transcribe_stream(&mut transcriber, vad.as_mut(), &audio, &control, &events, move || drop(capture));
    voice.release(vad);
    match text {
        Some(text) => {
            let _ = events.try_send(VoiceEvent::Final(text));
        }
        None => end_failed(&control, &events),
    }
}

/// Partials every [`PARTIAL_INTERVAL`] while recording, then the final text of
/// the whole recording once stopped (after `stop_recording`); `None` if the
/// session ended (cancelled or failed) or transcription failed (already reported).
///
/// With a `vad` the recording is decoded in [`Chunks`]; without one, or if
/// that fails, the whole recording on each pass.
fn transcribe_stream(
    transcriber: &mut Transcriber,
    vad: Option<&mut Vad>,
    audio: &Mutex<Vec<f32>>,
    control: &Control,
    events: &Sender<VoiceEvent>,
    stop_recording: impl FnOnce(),
) -> Option<String> {
    let mut chunks = vad.map(Chunks::new);
    let mut transcribed = 0;
    let mut last = String::new();
    while control.state() == RUNNING {
        let started = Instant::now();
        let from = chunks.as_ref().map_or(0, |chunks| chunks.start);
        let open = snapshot(audio, from);
        let heard = from + open.len();
        if heard >= MIN_PARTIAL_SAMPLES && heard > transcribed {
            let partial = match chunks.as_mut() {
                Some(chunks) => chunks.partial(transcriber, &open, control),
                None => transcribe_whole(transcriber, &open, &control.stop_cancel),
            };
            match partial {
                Ok(Some(text)) => {
                    transcribed = heard;
                    if text != last {
                        let _ = events.try_send(VoiceEvent::Partial(text.clone()));
                        last = text;
                    }
                }
                // Stopped or ended mid-pass: the loop condition decides.
                Ok(None) => {}
                Err(e) if chunks.is_some() => {
                    log::warn!("voice: decoding in chunks failed, decoding the whole recording instead: {e}");
                    chunks = None;
                }
                Err(e) => {
                    let _ = events.try_send(VoiceEvent::Error(format!("Speech recognition failed: {e}.")));
                    return None;
                }
            }
        }
        control.wait_until(started + PARTIAL_INTERVAL);
    }
    if control.state() == ENDED {
        return None;
    }
    stop_recording();
    let buffer = std::mem::take(&mut *audio.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(chunks) = chunks.as_mut() {
        let open = &buffer[chunks.start.min(buffer.len())..];
        match chunks.finish(transcriber, open, &control.end_cancel) {
            Ok(text) => return text,
            Err(e) => log::warn!("voice: decoding in chunks failed, decoding the whole recording instead: {e}"),
        }
    }
    match transcribe_whole(transcriber, &buffer, &control.end_cancel) {
        Ok(text) => text,
        Err(e) => {
            let _ = events.try_send(VoiceEvent::Error(format!("Speech recognition failed: {e}.")));
            None
        }
    }
}

/// The recording from sample `from` on.
fn snapshot(audio: &Mutex<Vec<f32>>, from: usize) -> Vec<f32> {
    let audio = audio.lock().unwrap_or_else(|e| e.into_inner());
    audio[from.min(audio.len())..].to_vec()
}

/// One pass over all of `audio`, for when there's no VAD: the loudness gate
/// stands in for it.
fn transcribe_whole(transcriber: &mut Transcriber, audio: &[f32], cancel: &CancelToken) -> Result<Option<String>, TranscribeError> {
    if transcribe::silent(audio) {
        return Ok(Some(String::new()));
    }
    transcriber.transcribe(audio, &Pass::default(), cancel)
}

/// A recording cut into chunks at pauses ([`vad::cut`]): each chunk is decoded
/// once, when it ends, and its text kept, so a pass only covers the open
/// chunk and its cost doesn't grow with the recording.
struct Chunks<'v> {
    vad: &'v mut Vad,
    /// Where the open chunk starts in the recording.
    start: usize,
    /// The text of the chunks before it (those with any).
    kept: Vec<String>,
}

impl<'v> Chunks<'v> {
    fn new(vad: &'v mut Vad) -> Self {
        Self { vad, start: 0, kept: Vec::new() }
    }

    /// Everything heard so far: the kept chunks and the open chunk's `open`.
    fn text(&self, open: &str) -> String {
        let open = Some(open).filter(|open| !open.is_empty());
        self.kept.iter().map(String::as_str).chain(open).collect::<Vec<_>>().join(" ")
    }

    /// The open chunk's text so far: chunks that ended since the last pass are
    /// decoded and kept, then what's left is decoded.
    /// `open` is the recording from [`start`](Self::start) on.
    fn partial(&mut self, transcriber: &mut Transcriber, open: &[f32], control: &Control) -> Result<Option<String>, TranscribeError> {
        // Ended chunks are needed for the final too: only a cancel stops them.
        let Some((taken, speech)) = self.commit(transcriber, open, 0, &control.end_cancel)? else { return Ok(None) };
        let text = self.decode(transcriber, &open[taken..], &speech, &control.stop_cancel)?;
        Ok(text.map(|text| self.text(&text)))
    }

    /// The whole text once the recording is over: what's left of it decoded
    /// in full, in one pass unless it's longer than a chunk.
    fn finish(&mut self, transcriber: &mut Transcriber, open: &[f32], cancel: &CancelToken) -> Result<Option<String>, TranscribeError> {
        let Some((taken, speech)) = self.commit(transcriber, open, vad::MAX_CHUNK, cancel)? else { return Ok(None) };
        let text = self.decode(transcriber, &open[taken..], &speech, cancel)?;
        Ok(text.map(|text| self.text(&text)))
    }

    /// Decode and keep each chunk of `open` that [`vad::cut`] ends, while more
    /// than `keep_open` samples are left. Returns how many samples the kept
    /// chunks took and the speech in the rest, or `None` if aborted.
    #[allow(clippy::type_complexity)]
    fn commit(
        &mut self,
        transcriber: &mut Transcriber,
        open: &[f32],
        keep_open: usize,
        cancel: &CancelToken,
    ) -> Result<Option<(usize, Vec<Range<usize>>)>, TranscribeError> {
        let mut taken = 0;
        loop {
            let rest = &open[taken..];
            let speech = self.vad.speech(rest)?;
            let end = match vad::cut(&speech, rest.len()) {
                Some(end) if rest.len() > keep_open => end,
                _ => return Ok(Some((taken, speech))),
            };
            let Some(text) = self.decode(transcriber, &rest[..end], &speech, cancel)? else { return Ok(None) };
            if !text.is_empty() {
                self.kept.push(text);
            }
            taken += end;
            self.start += end;
        }
    }

    /// `audio` decoded, trimmed to its `speech` (and skipped if it has none),
    /// after the last kept chunk's text as the prompt.
    fn decode(
        &self,
        transcriber: &mut Transcriber,
        audio: &[f32],
        speech: &[Range<usize>],
        cancel: &CancelToken,
    ) -> Result<Option<String>, TranscribeError> {
        let Some(span) = vad::span(speech, audio.len()) else { return Ok(Some(String::new())) };
        let prompt = self.kept.last().map_or("", String::as_str);
        transcriber.transcribe(&audio[span], &Pass { prompt }, cancel)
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
        assert!(stream.control.stop_cancel.is_cancelled());
        assert!(stream.control.end_cancel.is_cancelled());
        assert_eq!(stream.recv(), None);
        assert!(tx.try_send(VoiceEvent::Final("late".into())).is_err());
    }

    #[test]
    fn stop_wins_over_nothing_but_cancel_wins_over_stop() {
        let (stream, tx) = stream();
        stream.stop();
        assert_eq!(stream.control.state(), STOPPING);
        assert!(stream.control.stop_cancel.is_cancelled());
        assert!(!stream.control.end_cancel.is_cancelled());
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
        assert!(control.end_cancel.is_cancelled());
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

    #[test]
    fn with_model_selects_catalog_entry() {
        let dir = tempfile::tempdir().unwrap();
        let voice = Voice::with_model(dir.path().to_path_buf(), &catalog::PARAKEET_UNIFIED_EN);
        assert_eq!(voice.model_info().id, "parakeet-unified-en-0.6b");
    }

    /// Where the transcription tests keep the downloaded model (shared with
    /// the `listen` example): `DOVE_VOICE_MODELS`, else the temp directory.
    fn models_dir() -> PathBuf {
        std::env::var_os("DOVE_VOICE_MODELS").map_or_else(|| std::env::temp_dir().join("dove-voice-models"), PathBuf::from)
    }

    /// 11 s of JFK's 1961 inaugural address (public domain), 16 kHz mono.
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

    /// The share of `expected`'s words that `text` has, in order (their
    /// longest common subsequence), as a word-level accuracy.
    fn recall(text: &str, expected: &str) -> f32 {
        let (text, expected) = (words(text), words(expected));
        let (a, b): (Vec<&str>, Vec<&str>) = (text.split(' ').collect(), expected.split(' ').collect());
        let mut row = vec![0usize; b.len() + 1];
        for word in &a {
            let mut diagonal = 0;
            for (j, other) in b.iter().enumerate() {
                let above = row[j + 1];
                row[j + 1] = if word == other { diagonal + 1 } else { row[j + 1].max(row[j]) };
                diagonal = above;
            }
        }
        row[b.len()] as f32 / b.len() as f32
    }

    fn load_model(events: &Sender<VoiceEvent>) -> Arc<Model> {
        let voice = Voice::new(models_dir());
        voice.model(&Control::default(), events).expect("the model downloads and loads")
    }

    fn load_vad() -> Vad {
        Voice::new(models_dir()).vad(&Control::default()).expect("the VAD model downloads and loads")
    }

    const JFK: &str = "and so my fellow americans ask not what your country can do for you ask what you can do for your country";

    /// A dictation through [`transcribe_stream`], fed from a clip.
    struct Dictated {
        text: String,
        /// From the stop to the final text.
        stop_to_final: Duration,
        /// Each partial, with how much audio (s) had been fed when it arrived.
        partials: Vec<(f32, String)>,
    }

    /// Speak `clip` into the buffer at `speed` times real time, then stop.
    fn dictate(clip: Vec<f32>, speed: f32, vad: Option<&mut Vad>) -> Dictated {
        let (tx, rx) = smol::channel::unbounded();
        let model = load_model(&tx);
        let mut transcriber = Transcriber::new(&model).unwrap();
        let audio = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(Control::default());
        let started = Instant::now();
        let feeder = {
            let audio = audio.clone();
            let control = control.clone();
            thread::spawn(move || {
                for (ix, chunk) in clip.chunks(SAMPLE_RATE as usize / 10).enumerate() {
                    audio.lock().unwrap().extend_from_slice(chunk);
                    let next = started + Duration::from_secs_f32((ix + 1) as f32 / 10. / speed);
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                control.request(STOPPING);
                Instant::now()
            })
        };
        let collector = thread::spawn(move || {
            let mut partials = Vec::new();
            while let Ok(event) = rx.recv_blocking() {
                if let VoiceEvent::Partial(text) = event {
                    partials.push((started.elapsed().as_secs_f32() * speed, text));
                }
            }
            partials
        });
        let text = transcribe_stream(&mut transcriber, vad, &audio, &control, &tx, || {}).expect("a final text");
        let finished = Instant::now();
        let stopped = feeder.join().unwrap();
        drop(tx);
        Dictated { text, stop_to_final: finished - stopped, partials: collector.join().unwrap() }
    }

    #[test]
    #[ignore = "downloads the speech model on first run; run with --ignored"]
    fn transcribes_the_fixture() {
        let (tx, _rx) = smol::channel::unbounded();
        let model = load_model(&tx);
        let mut transcriber = Transcriber::new(&model).unwrap();
        let started = Instant::now();
        let text = transcriber.transcribe(&fixture(), &Pass::default(), &CancelToken::new()).unwrap().unwrap();
        eprintln!("transcribed 11 s in {:?}: {text}", started.elapsed());
        assert_eq!(words(&text), JFK);
    }

    #[test]
    #[ignore = "downloads Moonshine Streaming Small (~189 MB) on first run; run with --ignored"]
    fn transcribes_the_fixture_with_moonshine() {
        let (tx, _rx) = smol::channel::unbounded();
        let voice = Voice::with_model(models_dir(), &catalog::MOONSHINE_STREAMING_SMALL);
        let model = voice.model(&Control::default(), &tx).expect("Moonshine downloads and loads");
        let mut transcriber = Transcriber::new(&model).unwrap();
        let started = Instant::now();
        let text = transcriber.transcribe(&fixture(), &Pass::default(), &CancelToken::new()).unwrap().unwrap();
        eprintln!("moonshine-streaming-small transcribed 11 s in {:?}: {text}", started.elapsed());
        assert!(recall(&text, JFK) >= 0.9, "unexpected transcript: {text}");
    }

    #[test]
    #[ignore = "downloads Parakeet Unified EN 0.6B (~698 MB) on first run; run with --ignored"]
    fn transcribes_the_fixture_with_parakeet() {
        let (tx, _rx) = smol::channel::unbounded();
        let voice = Voice::with_model(models_dir(), &catalog::PARAKEET_UNIFIED_EN);
        let model = voice.model(&Control::default(), &tx).expect("Parakeet downloads and loads");
        let mut transcriber = Transcriber::new(&model).unwrap();
        let started = Instant::now();
        let text = transcriber.transcribe(&fixture(), &Pass::default(), &CancelToken::new()).unwrap().unwrap();
        eprintln!("parakeet-unified-en-0.6b transcribed 11 s in {:?}: {text}", started.elapsed());
        assert!(recall(&text, JFK) >= 0.95, "unexpected transcript: {text}");
    }

    #[test]
    #[ignore = "downloads the VAD model on first run; run with --ignored"]
    fn finds_the_speech_in_the_fixture() {
        let mut vad = load_vad();
        let speech = vad.speech(&fixture()).unwrap();
        assert!(!speech.is_empty());
        let (first, last) = (speech[0].start, speech[speech.len() - 1].end);
        assert!(first < SAMPLE_RATE as usize && last > 9 * SAMPLE_RATE as usize, "{speech:?}");
        assert_eq!(vad.speech(&vec![0.; 3 * SAMPLE_RATE as usize]).unwrap(), []);
        assert_eq!(vad.speech(&[]).unwrap(), []);
    }

    #[test]
    #[ignore = "downloads the speech model on first run; run with --ignored"]
    fn streams_partials_then_the_final() {
        let mut vad = load_vad();
        let dictated = dictate(fixture(), 2., Some(&mut vad));
        let partials: Vec<&String> = dictated.partials.iter().map(|(_, text)| text).collect();
        eprintln!("partials: {partials:#?}\nfinal after {:?}: {}", dictated.stop_to_final, dictated.text);
        assert!(partials.len() >= 2, "{partials:?}");
        assert!(JFK.starts_with(&words(partials[0])) || words(partials[0]).len() < 20, "{partials:?}");
        assert_eq!(words(&dictated.text), JFK);
    }

    #[test]
    #[ignore = "downloads the speech model on first run; run with --ignored"]
    fn without_a_vad_decodes_the_whole_recording() {
        let dictated = dictate(fixture(), 4., None);
        assert!(!dictated.partials.is_empty());
        assert_eq!(words(&dictated.text), JFK);
    }

    /// The stop-to-final wait and the partials' lag for a 11 s and a 121 s
    /// dictation at real time (takes over two minutes).
    #[test]
    #[ignore = "downloads the models on first run and takes minutes; run with --ignored --nocapture"]
    fn reports_dictation_latency() {
        let mut vad = load_vad();
        for repeats in [1, 11] {
            let clip = fixture().repeat(repeats);
            let seconds = clip.len() as f32 / SAMPLE_RATE as f32;
            let dictated = dictate(clip, 1., Some(&mut vad));
            // How far each partial trails the audio fed, by its words: the
            // fixture's 22 words take 11 s.
            let mut lags: Vec<f32> =
                dictated.partials.iter().map(|(fed, text)| fed.min(seconds) - words(text).split(' ').count() as f32 * 0.5).collect();
            lags.sort_by(f32::total_cmp);
            let expected = vec![JFK; repeats].join(" ");
            let recall = recall(&dictated.text, &expected);
            eprintln!(
                "{seconds:.0} s: stop to final {:?}; {} partials, lag median {:.1} s, max {:.1} s; {:.1}% of the words",
                dictated.stop_to_final,
                lags.len(),
                lags.get(lags.len() / 2).copied().unwrap_or_default(),
                lags.last().copied().unwrap_or_default(),
                recall * 100.
            );
            assert!(recall >= 0.95, "{}", dictated.text);
        }
    }

    #[test]
    #[ignore = "downloads the speech model on first run; run with --ignored"]
    fn cancelling_aborts_a_running_transcription() {
        let (tx, _rx) = smol::channel::unbounded();
        let model = load_model(&tx);
        let mut transcriber = Transcriber::new(&model).unwrap();
        let control = Control::default();
        control.request(ENDED);
        let result = transcriber.transcribe(&fixture(), &Pass::default(), &control.end_cancel).unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn warming_up_never_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let voice = Voice::new(dir.path().to_path_buf());
        voice.warm_up();
        assert!(!voice.inner.warming.load(Ordering::SeqCst));
        assert!(voice.loaded().model.is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    #[ignore = "downloads the speech model on first run; run with --ignored"]
    fn warms_up_a_downloaded_model() {
        let (tx, _rx) = smol::channel::unbounded();
        drop(load_model(&tx));
        let voice = Voice::new(models_dir());
        voice.warm_up();
        let deadline = Instant::now() + Duration::from_secs(60);
        while voice.inner.warming.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(voice.loaded().model.is_some());
    }

    #[test]
    #[ignore = "downloads the speech model on first run; run with --ignored"]
    fn unloads_the_model_once_idle() {
        let (tx, _rx) = smol::channel::unbounded();
        let voice = Voice::with_idle_unload(models_dir(), catalog::default_model(), Duration::from_millis(200));
        let model = voice.model(&Control::default(), &tx).unwrap();
        thread::sleep(Duration::from_millis(500));
        assert!(voice.loaded().model.is_some(), "kept while a recording holds it");
        drop(model);
        voice.release(None);
        thread::sleep(Duration::from_millis(600));
        let loaded = voice.loaded();
        assert!(loaded.model.is_none() && !loaded.watched);
    }
}
