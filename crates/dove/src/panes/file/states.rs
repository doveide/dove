//! What a file pane shows instead of the code ("Code tab · empty, loading
//! and error states"): a large file opening with its progress (very large
//! ones then open read-only, without colours, so they stay fast), a file
//! that isn't text (with Open with system app and Show as hex), and a file
//! that can't be read (with Try again).

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{FilePanel, LineEnding, disk::outline_button};
use crate::theme::{Tokens, tokens};

/// Files larger than this are read off the UI thread, with progress.
pub(super) const LOAD_IN_BACKGROUND: u64 = 8 * 1024 * 1024;
/// Files larger than this open read-only, without colours.
pub(super) const PLAIN_ABOVE: u64 = 50 * 1024 * 1024;
/// Files larger than this are not opened.
pub(super) const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// How much of a binary file "Show as hex" shows.
const HEX_LIMIT: usize = 16 * 1024 * 1024;
/// What `read_text` says of a file that isn't UTF-8 text.
pub(crate) const NOT_TEXT: &str = "This file is binary or not UTF-8 encoded";

/// A large file being read.
pub(super) struct Loading {
    read: Arc<AtomicU64>,
    total: u64,
    /// Set when the pane stops waiting, so the read stops too.
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// The file's size, when it is local and larger than `LOAD_IN_BACKGROUND`.
pub(super) fn large_size(path: &Path) -> Option<u64> {
    if crate::remote::fs::is_ssh_path(path) {
        return None;
    }
    let size = std::fs::metadata(path).ok()?.len();
    (size > LOAD_IN_BACKGROUND && size <= MAX_FILE_BYTES).then_some(size)
}

/// The file's size, for "2.4 MB of binary data".
pub(super) fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|metadata| metadata.len())
}

/// Stream `path` directly into a [`gpui_kit::component::input::Rope`] off the
/// UI thread, counting bytes into `read` and normalizing `\r\n` to `\n` per
/// chunk so huge files (e.g. 60–500+ MB / 35M lines) never allocate a
/// contiguous `String` or double-buffer in RAM.
fn read_counting(
    path: &Path,
    read: &AtomicU64,
    cancelled: &AtomicBool,
) -> Result<(gpui_kit::component::input::Rope, LineEnding), SharedString> {
    let mut file = std::fs::File::open(path).map_err(|err| SharedString::from(err.to_string()))?;
    let mut builder = gpui_kit::component::input::RopeBuilder::new();
    let mut chunk = vec![0u8; 1024 * 1024];
    let mut carry = Vec::<u8>::with_capacity(8);
    let mut trailing_cr = false;
    let mut saw_crlf = false;
    let mut normalized = String::new();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let n = file.read(&mut chunk).map_err(|err| SharedString::from(err.to_string()))?;
        if n == 0 {
            if !carry.is_empty() {
                return Err(SharedString::from(NOT_TEXT));
            }
            if trailing_cr {
                builder.append("\r");
            }
            break;
        }
        read.fetch_add(n as u64, Ordering::Relaxed);
        let data: &[u8] = if carry.is_empty() {
            &chunk[..n]
        } else {
            carry.extend_from_slice(&chunk[..n]);
            &carry
        };
        let valid_len = match std::str::from_utf8(data) {
            Ok(_) => data.len(),
            Err(err) => match err.error_len() {
                None => err.valid_up_to(),
                Some(_) => return Err(SharedString::from(NOT_TEXT)),
            },
        };
        let text = std::str::from_utf8(&data[..valid_len]).map_err(|_| SharedString::from(NOT_TEXT))?;
        let mut slice = text;
        if trailing_cr {
            if let Some(rest) = slice.strip_prefix('\n') {
                saw_crlf = true;
                builder.append("\n");
                slice = rest;
            } else {
                builder.append("\r");
            }
            trailing_cr = false;
        }
        if let Some(without_cr) = slice.strip_suffix('\r') {
            trailing_cr = true;
            slice = without_cr;
        }
        if slice.contains("\r\n") {
            saw_crlf = true;
            normalized.clear();
            normalized.reserve(slice.len());
            let mut rest = slice;
            while let Some(at) = rest.find("\r\n") {
                normalized.push_str(&rest[..at]);
                normalized.push('\n');
                rest = &rest[at + 2..];
            }
            normalized.push_str(rest);
            builder.append(&normalized);
        } else if !slice.is_empty() {
            builder.append(slice);
        }
        let leftover = data.len() - valid_len;
        if carry.is_empty() {
            if leftover > 0 {
                carry.extend_from_slice(&chunk[valid_len..n]);
            }
        } else if leftover > 0 {
            carry.drain(..valid_len);
        } else {
            carry.clear();
        }
    }
    Ok((builder.finish(), if saw_crlf { LineEnding::Crlf } else { LineEnding::Lf }))
}

/// "63 of 180 MB".
fn progress_label(read: u64, total: u64) -> String {
    const MB: u64 = 1024 * 1024;
    format!("{} of {} MB", read / MB, total.div_ceil(MB))
}

/// "2.4 MB", "812 KB", "96 bytes".
fn size_label(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    match bytes {
        0..KB => format!("{bytes} bytes"),
        KB..MB => format!("{} KB", bytes / KB),
        _ => format!("{:.1} MB", bytes as f64 / MB as f64),
    }
}

/// The classic hex dump: the offset, sixteen bytes in hex (a gap after
/// eight), and the bytes as ASCII with `.` for the rest.
fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() / 16 * 78 + 78);
    for (row, chunk) in bytes.chunks(16).enumerate() {
        out.push_str(&format!("{:08x}  ", row * 16));
        for ix in 0..16 {
            match chunk.get(ix) {
                Some(byte) => out.push_str(&format!("{byte:02x} ")),
                None => out.push_str("   "),
            }
            if ix == 7 {
                out.push(' ');
            }
        }
        out.push(' ');
        out.extend(chunk.iter().map(|&byte| if byte.is_ascii_graphic() || byte == b' ' { byte as char } else { '.' }));
        out.push('\n');
    }
    out
}

impl FilePanel {
    /// Read the large file at `self.path` (`total` bytes) off the UI thread,
    /// redrawing the progress until it is in.
    pub(super) fn start_loading(&mut self, total: u64, window: &mut Window, cx: &mut Context<Self>) {
        let read = Arc::new(AtomicU64::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));
        let path = self.path.clone();
        let reading = cx.background_executor().spawn({
            let (read, cancelled) = (read.clone(), cancelled.clone());
            async move { read_counting(&path, &read, &cancelled) }
        });
        let stop = cancelled.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let cancelled = stop;
            let mut reading = reading;
            let text = loop {
                let tick = cx.background_executor().timer(Duration::from_millis(100));
                let next = smol::future::or(async { Some((&mut reading).await) }, async {
                    tick.await;
                    None
                });
                match next.await {
                    Some(text) => break text,
                    None => {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            cancelled.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                }
            };
            let _ = this.update_in(cx, |this, window, cx| this.loaded(text, total, window, cx));
        });
        self.loading = Some(Loading { read, total, cancelled, _task: task });
    }

    fn loaded(
        &mut self,
        text: Result<(gpui_kit::component::input::Rope, LineEnding), SharedString>,
        total: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = None;
        match text {
            Ok((rope, line_ending)) => {
                self.line_ending = line_ending;
                if total > PLAIN_ABOVE {
                    self.view_only = true;
                    // Read-only large files are never saved, so skip cloning
                    // into `self.saved` and keep soft-wrap off so `TextWrapper`
                    // uses its O(1) zero-allocation unwrapped fast path.
                    self.saved.clear();
                    self.saved.shrink_to_fit();
                    self.editor.update(cx, |editor, cx| {
                        editor.set_highlighter("text", cx);
                        editor.set_soft_wrap(false, window, cx);
                        editor.set_rope(rope, window, cx);
                    });
                } else {
                    self.saved = rope.to_string();
                    self.editor.update(cx, |editor, cx| editor.set_rope(rope, window, cx));
                }
                self.disk.remember(&self.path);
                if !self.view_only {
                    self.schedule_diff(Duration::ZERO, cx);
                }
                self.apply_pending_target(window, cx);
            }
            Err(error) => {
                self.pending_target = None;
                self.binary = (error.as_ref() == NOT_TEXT).then_some(total);
                self.load_error = Some(error);
            }
        }
        cx.emit(gpui_kit::component::dock::PanelEvent::LayoutChanged);
        cx.notify();
    }

    /// Whether the file is still being read.
    pub(super) fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    /// Show as hex: the bytes as a read-only hex dump.
    fn show_as_hex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let dump = cx.background_executor().spawn(async move {
            let mut bytes = Vec::new();
            std::fs::File::open(&path)
                .and_then(|file| file.take(HEX_LIMIT as u64).read_to_end(&mut bytes))
                .map(|_| hex_dump(&bytes))
                .map_err(|err| SharedString::from(err.to_string()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let dump = dump.await;
            let _ = this.update_in(cx, |this, window, cx| match dump {
                Ok(dump) => {
                    this.view_only = true;
                    this.load_error = None;
                    this.binary = None;
                    this.saved = dump.clone();
                    this.editor.update(cx, |editor, cx| {
                        editor.set_highlighter("text", cx);
                        editor.set_value(dump, window, cx);
                    });
                    cx.emit(gpui_kit::component::dock::PanelEvent::LayoutChanged);
                    cx.notify();
                }
                Err(error) => this.load_error = Some(error),
            });
        })
        .detach();
    }

    /// Try again: read the file as if it were opened now.
    fn try_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(total) = large_size(&self.path) {
            self.load_error = None;
            self.start_loading(total, window, cx);
            cx.notify();
            return;
        }
        match super::read_text(&self.path) {
            Ok((text, line_ending)) => {
                self.load_error = None;
                self.binary = None;
                self.line_ending = line_ending;
                self.saved = text.clone();
                self.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
                self.disk.remember(&self.path);
                self.schedule_diff(Duration::ZERO, cx);
            }
            Err(error) => {
                self.binary = (error.as_ref() == NOT_TEXT).then(|| file_size(&self.path).unwrap_or(0));
                self.load_error = Some(error);
            }
        }
        cx.notify();
    }

    /// The pane's body while the file is being read, isn't text or can't
    /// be read; `None` when the code shows.
    pub(super) fn render_state(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        if let Some(loading) = &self.loading {
            return Some(self.render_loading(loading, &t, cx));
        }
        let error = self.load_error.clone()?;
        let path: PathBuf = self.path.clone();
        let body = match self.binary {
            Some(size) => empty_state(
                IconName::FileText,
                format!("{} isn't a text file", self.name),
                format!("{} of binary data. Dove shows text files and images.", size_label(size)),
                &t,
            )
            .child(
                actions()
                    .child(
                        outline_button("file-open-system", "Open with system app", &t).on_click(move |_, _, cx| cx.open_with_system(&path)),
                    )
                    .child(
                        outline_button("file-show-hex", "Show as hex", &t)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.show_as_hex(window, cx))),
                    ),
            ),
            None => empty_state(IconName::FileX, format!("{} can't be opened", self.name), error.to_string(), &t).child(
                actions().child(
                    outline_button("file-try-again", "Try again", &t)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.try_again(window, cx))),
                ),
            ),
        };
        Some(centered(&self.focus_handle).child(body).into_any_element())
    }

    fn render_loading(&self, loading: &Loading, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let read = loading.read.load(Ordering::Relaxed).min(loading.total);
        let share = if loading.total == 0 { 0. } else { read as f32 / loading.total as f32 };
        let path = self.path.clone();
        let plain = loading.total > PLAIN_ABOVE;
        centered(&self.focus_handle)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .w(px(300.))
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(format!("Opening {}", self.name)),
                    )
                    .child(
                        div()
                            .w(px(240.))
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(t.surface_active)
                            .child(div().h_full().w(px(240. * share)).rounded(px(2.)).bg(t.blue)),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(progress_label(read, loading.total)))
                    .when(plain, |this| {
                        this.child(
                            div()
                                .w_full()
                                .text_center()
                                .text_size(px(12.5))
                                .line_height(px(18.))
                                .text_color(t.text_muted)
                                .child("Files over 50 MB open read-only, without colours, so they stay fast."),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .pt(px(4.))
                            .text_size(px(12.))
                            .child(
                                div()
                                    .id("file-open-viewer")
                                    .cursor_pointer()
                                    .text_color(t.blue)
                                    .hover(|style| style.underline())
                                    .child("Open in system viewer")
                                    .on_click(move |_, _, cx| cx.open_with_system(&path)),
                            )
                            .child(
                                div()
                                    .id("file-cancel-open")
                                    .cursor_pointer()
                                    .text_color(t.text_secondary)
                                    .hover(|style| style.text_color(t.text))
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.loading = None;
                                        this.remove(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The tab's icon while the file is being read: a turning 13px loader
    /// circle (76810 "Opening build.log"). The editor tab bar draws it.
    pub(crate) fn loading_icon(&self, t: &Tokens) -> Option<AnyElement> {
        self.loading.as_ref().map(|_| crate::kit::spinner(13., t.text_secondary).into_any_element())
    }
}

/// The body, its content centred a little above the middle.
fn centered(focus: &FocusHandle) -> Stateful<Div> {
    div().id("file-state").track_focus(focus).size_full().flex().flex_col().items_center().justify_center().pb(px(30.))
}

/// An icon in its 40px tile, a title and a line under it.
fn empty_state(icon: IconName, title: String, detail: String, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .gap(px(10.))
        .py(px(28.))
        .px(px(20.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded(px(12.))
                .bg(t.surface_subtle)
                .child(Icon::new(icon).size(px(13.)).text_color(t.text_secondary)),
        )
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
        .child(div().w(px(280.)).text_center().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(detail))
}

/// The buttons row under an empty state.
fn actions() -> Div {
    div().flex().items_center().gap(px(8.)).pt(px(4.))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn progress_counts_whole_megabytes() {
        const MB: u64 = 1024 * 1024;
        assert_eq!(progress_label(63 * MB + 5, 180 * MB), "63 of 180 MB");
        assert_eq!(progress_label(0, 180 * MB + 1), "0 of 181 MB");
    }

    #[test]
    fn sizes_read_like_the_design() {
        assert_eq!(size_label(96), "96 bytes");
        assert_eq!(size_label(812 * 1024), "812 KB");
        assert_eq!(size_label(2_516_582), "2.4 MB");
    }

    #[test]
    fn the_hex_dump_lines_up() {
        let dump = hex_dump(b"PNG\x00\x01 dove\nmore bytes here!");
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines[0], "00000000  50 4e 47 00 01 20 64 6f  76 65 0a 6d 6f 72 65 20  PNG.. dove.more ");
        assert_eq!(lines[1], "00000010  62 79 74 65 73 20 68 65  72 65 21                 bytes here!");
        assert_eq!(lines[0].len(), lines[1].len() + 5);
    }

    #[test]
    fn streaming_read_counting_handles_crlf_and_utf8_across_1mb_boundary() {
        let dir = std::env::temp_dir().join(format!("dove-stream-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("boundary.txt");
        // Place a CRLF sequence right across the 1 MiB chunk boundary (1024*1024 - 1 = '\r', next = '\n')
        // and a 4-byte emoji right across the 2 MiB boundary.
        let mut bytes = vec![b'a'; 1024 * 1024 - 1];
        bytes.extend_from_slice(b"\r\n");
        let pad_to_2mb = 2 * 1024 * 1024 - bytes.len() - 2;
        bytes.extend(std::iter::repeat_n(b'b', pad_to_2mb));
        bytes.extend_from_slice("🚀\r\nend".as_bytes());
        std::fs::write(&path, &bytes).unwrap();

        let read = AtomicU64::new(0);
        let cancelled = AtomicBool::new(false);
        let (rope, ending) = read_counting(&path, &read, &cancelled).expect("valid utf-8");
        assert_eq!(ending, LineEnding::Crlf);
        assert_eq!(read.load(Ordering::Relaxed), bytes.len() as u64);
        let text = rope.to_string();
        assert!(!text.contains("\r\n"), "CRLF normalized to LF");
        assert!(text.ends_with("🚀\nend"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
