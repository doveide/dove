//! Text files (UTF-8, BOM and line-ending conventions kept), I/O messages,
//! truncation and small formatting helpers.

use std::{
    borrow::Cow,
    io,
    path::{Path, PathBuf},
};

/// A decoded text file: the working text is LF-only without a BOM; the
/// conventions it came with are kept so writing it back changes nothing
/// the edit did not change.
#[derive(Clone, Debug)]
pub struct TextFile {
    /// The file as read.
    pub raw: String,
    /// BOM removed, every line ending turned into `\n`.
    pub text: String,
    pub bom: bool,
    /// The first line ending is CRLF; new lines get CRLF.
    pub crlf: bool,
    /// The file mixes line endings: untouched lines keep their own.
    pub mixed: bool,
}

impl TextFile {
    pub fn decode(raw: String) -> Self {
        let body = raw.strip_prefix('\u{feff}');
        let bom = body.is_some();
        let body = body.unwrap_or(&raw);
        let mut kinds = [false; 3];
        let mut first = None;
        for ending in endings(body) {
            let kind = match ending {
                "\r\n" => 0,
                "\n" => 1,
                _ => 2,
            };
            kinds[kind] = true;
            first.get_or_insert(kind);
        }
        let crlf = first == Some(0);
        let mixed = kinds.iter().filter(|seen| **seen).count() > 1;
        let text = normalize_to_lf(body).into_owned();
        Self { raw, text, bom, crlf, mixed }
    }

    /// `text` (LF) written back with this file's BOM and line endings. In a
    /// file with mixed endings, lines the change kept keep their ending.
    pub fn persist(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len() + text.len() / 32 + 3);
        if self.bom {
            out.push('\u{feff}');
        }
        if self.mixed {
            self.persist_mixed(text, &mut out);
        } else if self.crlf {
            for piece in text.split_inclusive('\n') {
                match piece.strip_suffix('\n') {
                    Some(line) => {
                        out.push_str(line);
                        out.push_str("\r\n");
                    }
                    None => out.push_str(piece),
                }
            }
        } else {
            out.push_str(text);
        }
        out
    }

    fn persist_mixed(&self, text: &str, out: &mut String) {
        let body = self.raw.strip_prefix('\u{feff}').unwrap_or(&self.raw);
        let old_endings: Vec<&str> = endings(body).collect();
        let fresh = if self.crlf { "\r\n" } else { "\n" };
        let mut new_lines = text.split_inclusive('\n');
        let mut old_index = 0usize;
        for run in crate::tools::edit::diff::line_runs(&self.text, text) {
            if run.removed {
                old_index += run.count as usize;
                continue;
            }
            for _ in 0..run.count {
                let Some(piece) = new_lines.next() else { return };
                match piece.strip_suffix('\n') {
                    Some(line) => {
                        out.push_str(line);
                        let ending = if run.added { fresh } else { old_endings.get(old_index).copied().unwrap_or(fresh) };
                        out.push_str(ending);
                    }
                    None => out.push_str(piece),
                }
                if !run.added {
                    old_index += 1;
                }
            }
        }
    }
}

/// The line terminators of `text`, in order: `\r\n`, `\n` or a lone `\r`.
fn endings(text: &str) -> impl Iterator<Item = &str> {
    let bytes = text.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() {
            let i = at;
            at += 1;
            match bytes[i] {
                b'\n' => return Some(&text[i..i + 1]),
                b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                    at += 1;
                    return Some(&text[i..i + 2]);
                }
                b'\r' => return Some(&text[i..i + 1]),
                _ => {}
            }
        }
        None
    })
}

/// The lines of an LF text, without their terminators; the empty piece
/// after a final newline is not a line, so `"a\n"` is one line and `""` none.
pub fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n').collect()
}

/// Every `\r\n` and lone `\r` as `\n`.
pub fn normalize_to_lf(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// An I/O error in plain words, naming the file as the model knows it.
pub fn io_message(error: &io::Error, display: &str) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => format!("{display}: not found."),
        io::ErrorKind::PermissionDenied => format!("{display}: permission denied."),
        io::ErrorKind::IsADirectory => format!("{display} is a directory."),
        _ => format!("{display}: {error}."),
    }
}

/// The verbatim (`\\?\`) spelling of a long Windows path, which lifts the
/// 260-character limit; `None` elsewhere or when it would not help.
fn long_path(path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) || !path.is_absolute() {
        return None;
    }
    let text = path.to_string_lossy();
    if text.len() < 248 || text.starts_with(r"\\?\") {
        return None;
    }
    let native = text.replace('/', "\\");
    Some(PathBuf::from(match native.strip_prefix(r"\\") {
        Some(unc) => format!(r"\\?\UNC\{unc}"),
        None => format!(r"\\?\{native}"),
    }))
}

/// Run `op` on `path`, again on its verbatim spelling when a long path
/// failed as not found.
fn with_long_path<T>(path: &Path, op: impl Fn(&Path) -> io::Result<T>) -> io::Result<T> {
    match op(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => match long_path(path) {
            Some(long) => op(&long),
            None => Err(error),
        },
        other => other,
    }
}

/// A file's bytes (long Windows paths included).
pub fn read_bytes(path: &Path) -> io::Result<Vec<u8>> {
    with_long_path(path, |path| std::fs::read(path))
}

/// A UTF-8 text file for editing. Invalid UTF-8 is refused with the offset
/// of the first bad byte.
pub fn read_text_file(path: &Path, display: &str) -> Result<TextFile, String> {
    let bytes = read_bytes(path).map_err(|error| io_message(&error, display))?;
    match String::from_utf8(bytes) {
        Ok(raw) => Ok(TextFile::decode(raw)),
        Err(error) => Err(format!(
            "{display} is not valid UTF-8 (first bad byte at offset {}); only UTF-8 text files can be edited.",
            error.utf8_error().valid_up_to()
        )),
    }
}

/// Write `content`, creating missing parent directories.
pub fn write_file(path: &Path, content: &str) -> io::Result<()> {
    with_long_path(path, |path| {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, content)
    })
}

/// Replace `path` with `content` atomically where the filesystem allows:
/// write a temporary file beside it, then rename it over the target. A
/// rename refused because another program holds the file (an editor, an
/// indexer, antivirus) is retried briefly, then the file is rewritten in
/// place. Creates missing parent directories.
pub fn replace_file(path: &Path, content: &[u8]) -> io::Result<()> {
    let temp = temp_beside(path)?;
    if let Err(error) = std::fs::write(&temp, content) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    rename_over(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// A fresh temporary path in `path`'s directory (created if missing).
pub fn temp_beside(path: &Path) -> io::Result<PathBuf> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path.file_name().map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());
    let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(dir.join(format!(".{name}.dove-{}-{unique}.tmp", std::process::id())))
}

/// Rename `temp` over `target`, retrying sharing violations (about 5 × 50
/// ms) before copying the bytes into `target` in place.
pub fn rename_over(temp: &Path, target: &Path) -> io::Result<()> {
    let mut last = None;
    for attempt in 0..5 {
        match std::fs::rename(temp, target) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(32) => {
                last = Some(error);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            Err(error) => return Err(error),
        }
    }
    match std::fs::read(temp).and_then(|bytes| std::fs::write(target, bytes)) {
        Ok(()) => {
            let _ = std::fs::remove_file(temp);
            Ok(())
        }
        Err(_) => Err(last.unwrap_or_else(|| io::Error::other("rename failed"))),
    }
}

/// `line` cut after `max` characters, an ellipsis appended; whether it was cut.
pub fn truncate_chars(line: &str, max: usize) -> (Cow<'_, str>, bool) {
    match line.char_indices().nth(max) {
        None => (Cow::Borrowed(line), false),
        Some((keep, _)) => (Cow::Owned(format!("{}…", &line[..keep])), true),
    }
}

/// `line` cut to at most `max` bytes on a character boundary, the ellipsis
/// included; whether it was cut.
pub fn truncate_bytes(line: &str, max: usize) -> (Cow<'_, str>, bool) {
    if line.len() <= max {
        return (Cow::Borrowed(line), false);
    }
    let mut keep = max.saturating_sub('…'.len_utf8());
    while !line.is_char_boundary(keep) {
        keep -= 1;
    }
    (Cow::Owned(format!("{}…", &line[..keep])), true)
}

/// `1.5KB`-style sizes: B, KB, MB, GB with one decimal.
pub fn format_bytes(bytes: usize) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1}{}", UNITS[unit])
}

/// `s` as a JSON string literal.
pub fn json_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}
