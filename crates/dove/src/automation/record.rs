//! `record`: every frame the main window presents, written as PNGs, for
//! the website's clips (tools/reel). Only while a `record` request runs is
//! anything taken: it sets gpui's frame tap (`set_frame_tap`, a dove patch
//! in vendor/gpui-pre-windows), which reads each frame back from the back
//! buffer as it is presented; without one a present reads one atomic.
//!
//! A frame equal to the one before isn't written again; the others are
//! PNG-encoded on worker threads. `frames.json` lists every frame with the
//! time it was presented, so the encoder can lay them on an exact 1/fps
//! grid, holding each frame until the next.
//!
//! With `others`, dove's other windows are kept too, each in `w<hwnd>/`
//! as RGBA PNGs (they float over other apps, mostly transparent) with
//! where the window was on screen when each frame came, so a clip can lay
//! them over what they float on. The tap hands a frame over at the
//! window's next present, so every window is asked to draw now and then.
//! A window closed (or hidden) gets a sample with no place (`rect: null`)
//! then: a clip drops it there, not where its frames merely stopped.

use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use serde_json::{Value, json};

/// Set while a recording runs.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Asks the running recording to end.
static STOP: AtomicBool = AtomicBool::new(false);

/// Frames presented and not yet taken by the recorder: past this, a
/// present waits (the UI thread slows down rather than a frame is lost).
const QUEUED_FRAMES: usize = 8;

/// End the running recording; whether one was running.
pub fn stop() -> Value {
    STOP.store(true, Ordering::Relaxed);
    json!({ "recording": RUNNING.load(Ordering::Relaxed) })
}

/// A presented frame: when, its size, top-down BGRA.
struct Frame {
    at: Instant,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

/// How often every window is asked to draw while other windows are kept.
const REFRESH_EVERY: Duration = Duration::from_millis(50);
/// How often, while other windows are kept, the recorder looks whether
/// one closed: within a frame at 60 Hz.
const GONE_CHECK_EVERY: Duration = Duration::from_millis(16);

/// Record the frames the window `hwnd` presents into `dir` for up to
/// `seconds`; `fps` is the rate the clips are made at (`frames.json`
/// says it). `draw` makes the window draw a frame: at the start, so the
/// recording starts with what it shows, and at the end, which hands over
/// the last frame presented (the tap reads each one a present later).
/// `refresh_all`, when given, makes every window draw: the other windows
/// are kept too, and it runs every [`REFRESH_EVERY`].
pub fn record(
    hwnd: isize,
    dir: &Path,
    fps: f64,
    seconds: f64,
    draw: impl Fn() + Send + Sync + 'static,
    refresh_all: Option<impl Fn() + Send + Sync + 'static>,
) -> Result<Value, String> {
    if cfg!(not(windows)) {
        return Err("recording is only supported on Windows".into());
    }
    if !(fps > 0. && fps <= 120.) || !(seconds > 0. && seconds <= 600.) {
        return Err("`fps` is 1–120 and `seconds` 0–600".into());
    }
    if RUNNING.swap(true, Ordering::Relaxed) {
        return Err("a recording is already running".into());
    }
    STOP.store(false, Ordering::Relaxed);
    let refresh_all = refresh_all.map(|refresh| Arc::new(refresh) as Arc<dyn Fn() + Send + Sync>);
    let result = run(hwnd, dir, fps, seconds, Arc::new(draw), refresh_all);
    RUNNING.store(false, Ordering::Relaxed);
    result
}

fn frame_name(index: usize) -> String {
    format!("frame-{index:05}.png")
}

#[cfg(windows)]
fn set_tap(tap: Option<gpui_windows::FrameTap>) {
    gpui_windows::set_frame_tap(tap);
}

#[cfg(not(windows))]
fn set_tap(_tap: Option<Box<dyn FnMut(isize, Instant, u32, u32, Vec<u8>) + Send>>) {}

/// A frame for the PNG writers: the file, and whether to keep its alpha.
struct ToWrite {
    path: PathBuf,
    frame: Arc<Frame>,
    alpha: bool,
}

/// What the recording keeps of the main window's frames.
struct Taken {
    start: Instant,
    samples: Vec<Value>,
    previous: Option<(Arc<Frame>, usize)>,
    size: Option<(u32, u32)>,
    written: usize,
    resized: usize,
    longest_gap: Duration,
    last_at: Instant,
}

impl Taken {
    /// Note `frame`, and send it to be written unless it is the one before.
    fn take(&mut self, frame: Frame, dir: &Path, to_pool: &mpsc::SyncSender<ToWrite>) -> Result<(), String> {
        if *self.size.get_or_insert((frame.width, frame.height)) != (frame.width, frame.height) {
            self.resized += 1;
            return Ok(());
        }
        self.longest_gap = self.longest_gap.max(frame.at.saturating_duration_since(self.last_at));
        self.last_at = frame.at;
        let at = frame.at.saturating_duration_since(self.start);
        let index = match &self.previous {
            Some((last, index)) if last.pixels == frame.pixels => *index,
            _ => {
                let frame = Arc::new(frame);
                let index = self.written;
                self.written += 1;
                let job = ToWrite { path: dir.join(frame_name(index)), frame: frame.clone(), alpha: false };
                to_pool.send(job).map_err(|_| "the PNG writers stopped".to_owned())?;
                self.previous = Some((frame, index));
                index
            },
        };
        self.samples.push(json!({ "t": at.as_secs_f64() * 1000., "file": frame_name(index) }));
        Ok(())
    }
}

/// What the recording keeps of another window's frames: each with where
/// what the window draws (its client area) was on screen when it came.
struct Other {
    hwnd: isize,
    title: String,
    folder: String,
    samples: Vec<Value>,
    previous: Option<(Arc<Frame>, usize)>,
    written: usize,
    /// The window closed or hid after its last frame (its no-place sample
    /// is in).
    gone: bool,
}

impl Other {
    fn new(hwnd: isize, dir: &Path) -> Result<Self, String> {
        let folder = format!("w{hwnd}");
        let path = dir.join(&folder);
        std::fs::create_dir_all(&path).map_err(|error| format!("can't create {}: {error}", path.display()))?;
        Ok(Self { hwnd, title: window_title(hwnd), folder, samples: Vec::new(), previous: None, written: 0, gone: false })
    }

    fn take(&mut self, frame: Frame, start: Instant, dir: &Path, to_pool: &mpsc::SyncSender<ToWrite>) -> Result<(), String> {
        // A frame still queued when the window went: what it showed came
        // before the no-place sample.
        if self.gone && !window_shown(self.hwnd) {
            return Ok(());
        }
        let at = frame.at.saturating_duration_since(start);
        self.gone = false;
        let rect = client_rect(self.hwnd);
        let index = match &self.previous {
            Some((last, index)) if last.width == frame.width && last.pixels == frame.pixels => *index,
            _ => {
                let frame = Arc::new(frame);
                let index = self.written;
                self.written += 1;
                let job = ToWrite { path: dir.join(&self.folder).join(frame_name(index)), frame: frame.clone(), alpha: true };
                to_pool.send(job).map_err(|_| "the PNG writers stopped".to_owned())?;
                self.previous = Some((frame, index));
                index
            },
        };
        self.samples.push(json!({ "t": at.as_secs_f64() * 1000., "file": frame_name(index), "rect": rect }));
        Ok(())
    }

    /// Once the window is closed or hidden: a sample with no place, so a
    /// clip drops it now.
    fn check_gone(&mut self, start: Instant) {
        if self.gone || window_shown(self.hwnd) {
            return;
        }
        let Some((_, index)) = &self.previous else { return };
        self.gone = true;
        let at = Instant::now().saturating_duration_since(start);
        self.samples.push(json!({ "t": at.as_secs_f64() * 1000., "file": frame_name(*index), "rect": Value::Null }));
    }

    fn index(self) -> Value {
        json!({ "hwnd": self.hwnd, "title": self.title, "dir": self.folder, "frames": self.samples })
    }
}

/// The window's title, read without a message to its thread (which may be
/// the UI thread, waiting in a present for this recorder).
#[cfg(windows)]
fn window_title(hwnd: isize) -> String {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::InternalGetWindowText};
    let mut text = [0u16; 256];
    let length = unsafe { InternalGetWindowText(HWND(hwnd as *mut _), &mut text) };
    String::from_utf16_lossy(&text[..length.max(0) as usize])
}

#[cfg(not(windows))]
fn window_title(_hwnd: isize) -> String {
    String::new()
}

/// Where the window's client area (what it draws; the window rectangle
/// adds invisible borders) is on screen, physical px: `[x, y, width, height]`.
#[cfg(windows)]
fn client_rect(hwnd: isize) -> Option<[i32; 4]> {
    use windows::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::GetClientRect,
    };
    let hwnd = HWND(hwnd as *mut _);
    let mut client = RECT::default();
    unsafe { GetClientRect(hwnd, &mut client) }.ok()?;
    let mut origin = POINT::default();
    unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool().then_some(())?;
    Some([origin.x, origin.y, client.right - client.left, client.bottom - client.top])
}

#[cfg(not(windows))]
fn client_rect(_hwnd: isize) -> Option<[i32; 4]> {
    None
}

/// Whether the window still exists and shows.
#[cfg(windows)]
fn window_shown(hwnd: isize) -> bool {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{IsWindow, IsWindowVisible},
    };
    let hwnd = HWND(hwnd as *mut _);
    unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() }
}

#[cfg(not(windows))]
fn window_shown(_hwnd: isize) -> bool {
    true
}

fn run(
    hwnd: isize,
    dir: &Path,
    fps: f64,
    seconds: f64,
    draw: Arc<dyn Fn() + Send + Sync>,
    refresh_all: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<Value, String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("can't create {}: {error}", dir.display()))?;

    // PNG encoding is the slow part: spread it over the cores, a few
    // frames queued per worker at most.
    let workers = thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 12);
    let (to_pool, pool_in) = mpsc::sync_channel::<ToWrite>(workers * 2);
    let pool_in = Arc::new(Mutex::new(pool_in));
    let failed: Arc<Mutex<Option<String>>> = Arc::default();
    let pool: Vec<_> = (0..workers)
        .map(|_| {
            let (pool_in, failed) = (pool_in.clone(), failed.clone());
            thread::spawn(move || {
                loop {
                    let next = pool_in.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(job) = next else { return };
                    if let Err(error) = write_png(&job.path, &job.frame, job.alpha) {
                        failed.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(error);
                    }
                }
            })
        })
        .collect();

    let others = refresh_all.is_some();
    let (frames_out, frames_in) = mpsc::sync_channel::<(isize, Frame)>(QUEUED_FRAMES);
    let started_unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64);
    let start = Instant::now();
    let end = start + Duration::from_secs_f64(seconds);
    set_tap(Some(Box::new(move |window, at, width, height, pixels| {
        if window == hwnd || others {
            // Fails only once the recorder is gone.
            let _ = frames_out.send((window, Frame { at, width, height, pixels }));
        }
    })));
    // Drawn on another thread: this one takes the frames meanwhile.
    thread::spawn({
        let draw = draw.clone();
        move || draw()
    });
    let refreshing = Arc::new(AtomicBool::new(true));
    let refresher = refresh_all.map(|refresh_all| {
        let refreshing = refreshing.clone();
        thread::spawn(move || {
            while refreshing.load(Ordering::Relaxed) {
                refresh_all();
                thread::sleep(REFRESH_EVERY);
            }
        })
    });

    let mut taken = Taken {
        start,
        samples: Vec::new(),
        previous: None,
        size: None,
        written: 0,
        resized: 0,
        longest_gap: Duration::ZERO,
        last_at: start,
    };
    let mut other: Vec<Other> = Vec::new();
    // A frame (if one came), then whether another window went.
    let mut take = |received: Option<(isize, Frame)>| -> Result<(), String> {
        if let Some((window, frame)) = received {
            if window == hwnd {
                taken.take(frame, dir, &to_pool)?;
            } else {
                let at = match other.iter().position(|other| other.hwnd == window) {
                    Some(at) => at,
                    None => {
                        other.push(Other::new(window, dir)?);
                        other.len() - 1
                    },
                };
                other[at].take(frame, start, dir, &to_pool)?;
            }
        }
        for other in &mut other {
            other.check_gone(start);
        }
        Ok(())
    };
    let poll = if others { GONE_CHECK_EVERY } else { Duration::from_millis(100) };
    let mut outcome: Result<(), String> = Ok(());
    while !STOP.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= end {
            break;
        }
        let received = match frames_in.recv_timeout((end - now).min(poll)) {
            Ok(received) => Some(received),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if let Err(error) = take(received) {
            outcome = Err(error);
            break;
        }
    }
    let stopped = Instant::now();
    refreshing.store(false, Ordering::Relaxed);
    // One more frame hands over the last one presented before the stop.
    thread::spawn(move || draw());
    let flush_until = stopped + Duration::from_millis(500);
    while outcome.is_ok() {
        let now = Instant::now();
        let Some(left) = flush_until.checked_duration_since(now) else { break };
        match frames_in.recv_timeout(left) {
            Ok((window, frame)) if frame.at <= stopped => outcome = take(Some((window, frame))),
            Ok(_) => {},
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(take);
    let elapsed = stopped.duration_since(start);
    let Taken { samples, size, written, resized, longest_gap, .. } = taken;
    // A present waiting on a full queue returns once the receiver is gone;
    // only then can the tap's lock be taken to remove it.
    drop(frames_in);
    set_tap(None);
    if let Some(refresher) = refresher {
        let _ = refresher.join();
    }
    drop(to_pool);
    for worker in pool {
        let _ = worker.join();
    }
    outcome?;
    if let Some(error) = failed.lock().unwrap_or_else(PoisonError::into_inner).take() {
        return Err(error);
    }
    if samples.is_empty() {
        return Err("the window presented no frame while recording".into());
    }
    let (width, height) = size.unwrap_or_default();
    let summary = json!({
        "fps": fps,
        "width": width,
        "height": height,
        "started_unix_ms": started_unix_ms,
        "ms": elapsed.as_secs_f64() * 1000.,
        "samples": samples.len(),
        "written": written,
        "resized": resized,
        "longest_gap_ms": longest_gap.as_secs_f64() * 1000.,
        "others": other.len(),
    });
    let mut index = summary.clone();
    index["frames"] = Value::Array(samples);
    index["others"] = Value::Array(other.into_iter().map(Other::index).collect());
    let path = dir.join("frames.json");
    std::fs::write(&path, index.to_string()).map_err(|error| format!("can't write {}: {error}", path.display()))?;
    Ok(summary)
}

/// Premultiplied BGRA as straight-alpha RGBA.
fn straight_rgba(bgra: &[u8]) -> Vec<u8> {
    let straight = |value: u8, a: u8| match a {
        0 => 0,
        a => ((u32::from(value) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
    };
    bgra.chunks_exact(4)
        .flat_map(|pixel| [straight(pixel[2], pixel[3]), straight(pixel[1], pixel[3]), straight(pixel[0], pixel[3]), pixel[3]])
        .collect()
}

/// `frame` (BGRA, premultiplied: opaque where the window is) as an RGB PNG,
/// or with `alpha` as an RGBA one (straight alpha).
fn write_png(path: &Path, frame: &Frame, alpha: bool) -> Result<(), String> {
    let (pixels, color): (Vec<u8>, _) = if alpha {
        (straight_rgba(&frame.pixels), ExtendedColorType::Rgba8)
    } else {
        (frame.pixels.chunks_exact(4).flat_map(|pixel| [pixel[2], pixel[1], pixel[0]]).collect(), ExtendedColorType::Rgb8)
    };
    let file = File::create(path).map_err(|error| format!("can't create {}: {error}", path.display()))?;
    PngEncoder::new_with_quality(BufWriter::new(file), CompressionType::Fast, FilterType::Adaptive)
        .write_image(&pixels, frame.width, frame.height, color)
        .map_err(|error| format!("can't write {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_windows_keep_straight_alpha() {
        // Opaque, half-covered and empty pixels, premultiplied BGRA.
        let bgra = [10, 20, 30, 255, 50, 25, 100, 128, 7, 7, 7, 0];
        assert_eq!(straight_rgba(&bgra), vec![30, 20, 10, 255, 199, 50, 100, 128, 0, 0, 0, 0]);
    }

    /// A window that is gone (no such HWND) gets one no-place sample after
    /// its last frame, and a frame still queued from before is dropped.
    #[cfg(windows)]
    #[test]
    fn a_closed_window_gets_a_sample_with_no_place() {
        let dir = std::env::temp_dir().join(format!("dove-record-gone-{}", std::process::id()));
        let (to_pool, pool_in) = mpsc::sync_channel::<ToWrite>(4);
        let start = Instant::now();
        let frame = || Frame { at: Instant::now(), width: 1, height: 1, pixels: vec![0, 0, 0, 255] };
        // Never a window handle: handles are multiples of 4 below 2^32.
        let mut other = Other::new(0x7fff_fff1, &dir).unwrap();
        other.check_gone(start);
        assert!(other.samples.is_empty(), "no frame yet, nothing to hide");
        other.take(frame(), start, &dir, &to_pool).unwrap();
        other.check_gone(start);
        other.check_gone(start);
        other.take(frame(), start, &dir, &to_pool).unwrap();
        let rects: Vec<&Value> = other.samples.iter().map(|sample| &sample["rect"]).collect();
        assert_eq!(rects, [&Value::Null, &Value::Null]);
        assert_eq!(other.samples[1]["file"], other.samples[0]["file"]);
        assert!(other.samples[1]["t"].as_f64() >= other.samples[0]["t"].as_f64());
        drop(pool_in);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
