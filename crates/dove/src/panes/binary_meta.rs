//! What Files says of a program or library beside its name: its format and
//! size ("PE · 360 KB"), or only its size for a build's own output and for
//! debug info ("18.4 MB"). The format comes from the file's first bytes
//! (`dove_binary::sniff`), read off the UI thread once and kept, so a tree
//! of binaries costs one small read per file.
//!
//! Sizes are the Binary suite's (`dove_binary::wire::units::size_label`):
//! thousands, as the design writes them (360,448 bytes are "360 KB").

use std::{
    collections::HashMap,
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use dove_binary::{
    sniff::{self, Format, HEAD_BYTES},
    wire::units::size_label,
};
use gpui_kit::*;

/// How long a label is trusted before the file is looked at again (a
/// rebuild changes it).
const RECHECK: Duration = Duration::from_secs(3);

/// Extensions of files whose format is worth reading: programs, libraries,
/// packages and what else Zword opens. A file without an extension is read
/// too (a Linux or macOS program).
const BINARY: [&str; 25] = [
    "exe", "dll", "sys", "efi", "com", "scr", "ocx", "so", "dylib", "a", "lib", "o", "obj", "wasm", "dex", "class", "jar", "apk", "aab",
    "apks", "xapk", "ko", "node", "elf", "bundle",
];

/// Debug info: its size alone.
const DEBUG: [&str; 2] = ["pdb", "dbg"];

/// A format's short name in Files: "PE", "ELF", "APK"…
pub(crate) fn format_label(format: Format, path: &Path) -> String {
    match format {
        Format::Package => path.extension().and_then(|extension| extension.to_str()).unwrap_or("zip").to_ascii_uppercase(),
        Format::MachOUniversal => "Mach-O".to_owned(),
        Format::Archive => "Archive".to_owned(),
        Format::WebAssembly => "Wasm".to_owned(),
        Format::JavaClass => "Class".to_owned(),
        Format::DyldCache => "dyld cache".to_owned(),
        format => format.label().to_owned(),
    }
}

/// What kind of file `path` is to Files, by name alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Candidate {
    /// Maybe a binary: its first bytes say.
    Binary,
    /// Debug info: its size.
    Debug,
}

fn candidate(path: &Path) -> Option<Candidate> {
    let name = path.file_name()?.to_str()?;
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        // Dotfiles have no extension either, and are never programs.
        return (!name.starts_with('.')).then_some(Candidate::Binary);
    };
    let is = |list: &[&str]| list.iter().any(|candidate| extension.eq_ignore_ascii_case(candidate));
    if is(&BINARY) || name.contains(".so.") {
        Some(Candidate::Binary)
    } else if is(&DEBUG) {
        Some(Candidate::Debug)
    } else {
        None
    }
}

/// What was read of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Read {
    /// "PE", "ELF"…; `None` for debug info.
    format: Option<String>,
    size: u64,
    modified: Option<SystemTime>,
    /// Not a binary after all (or unreadable): no label.
    none: bool,
}

impl Read {
    fn labels(&self) -> Option<(SharedString, SharedString)> {
        if self.none {
            return None;
        }
        let size = size_label(self.size);
        let full = match &self.format {
            Some(format) => format!("{format} · {size}"),
            None => size.clone(),
        };
        Some((full.into(), size.into()))
    }
}

/// Read `path`'s size and, when it may be a binary, its format. `known` is
/// the last read, kept when the file hasn't changed.
fn read(path: &Path, kind: Candidate, known: Option<Read>) -> Read {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Read { none: true, ..Read::default() };
    };
    let (size, modified) = (metadata.len(), metadata.modified().ok());
    if let Some(known) = known
        && known.size == size
        && known.modified == modified
    {
        return known;
    }
    if !metadata.is_file() {
        return Read { none: true, size, modified, format: None };
    }
    let mut head = Vec::new();
    if kind == Candidate::Binary {
        head.reserve(HEAD_BYTES);
        if File::open(path).and_then(|file| file.take(HEAD_BYTES as u64).read_to_end(&mut head)).is_err() {
            return Read { none: true, size, modified, format: None };
        }
    }
    describe(path, kind, &head, size, modified)
}

/// What Files says of a file named `path` of `size` bytes whose first bytes
/// are `head` (unused for debug info).
fn describe(path: &Path, kind: Candidate, head: &[u8], size: u64, modified: Option<SystemTime>) -> Read {
    match kind {
        Candidate::Debug => Read { format: None, size, modified, none: false },
        Candidate::Binary => match sniff::sniff(path, head) {
            Some(format) => Read { format: Some(format_label(format, path)), size, modified, none: false },
            None => Read { format: None, size, modified, none: true },
        },
    }
}

struct Entry {
    read: Option<Read>,
    /// With and without the format.
    labels: Option<(SharedString, SharedString)>,
    checked: Instant,
    reading: bool,
}

/// Every label Files has read, by path.
#[derive(Default)]
struct Store {
    entries: HashMap<PathBuf, Entry>,
}

impl Global for Store {}

/// The label beside `path`'s row in Files ("PE · 360 KB"; the size alone
/// for a build's output, `build_output`), or `None` for a file that isn't
/// a binary. The first ask reads the file in the background and redraws
/// the asker's entity when it is known.
pub(crate) fn row_label<T: 'static>(path: &Path, build_output: bool, cx: &mut Context<T>) -> Option<SharedString> {
    let kind = candidate(path)?;
    let (labels, stale, known) = {
        let store = cx.default_global::<Store>();
        let found = match store.entries.get(path) {
            Some(entry) => (entry.labels.clone(), !entry.reading && entry.checked.elapsed() >= RECHECK, entry.read.clone()),
            None => (None, true, None),
        };
        if found.1 {
            let entry = Entry { read: found.2.clone(), labels: found.0.clone(), checked: Instant::now(), reading: true };
            store.entries.insert(path.to_path_buf(), entry);
        }
        found
    };
    if stale {
        let owned = path.to_path_buf();
        let task = cx.background_executor().spawn(async move { read(&owned, kind, known) });
        let path = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let fresh = task.await;
            let changed = cx.update(|cx| {
                let store = cx.default_global::<Store>();
                let Some(entry) = store.entries.get_mut(&path) else {
                    return false;
                };
                entry.reading = false;
                entry.checked = Instant::now();
                if entry.read.as_ref() == Some(&fresh) {
                    return false;
                }
                entry.labels = fresh.labels();
                entry.read = Some(fresh);
                true
            });
            if changed {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }
    labels.map(|(full, size)| if build_output { size } else { full })
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use core::prelude::v1::test;

    #[test]
    fn sizes_read_as_the_design_writes_them() {
        assert_eq!(size_label(96), "96 bytes");
        assert_eq!(size_label(360_448), "360 KB");
        assert_eq!(size_label(1_402_000), "1.4 MB");
        assert_eq!(size_label(9_810_000), "9.8 MB");
        assert_eq!(size_label(18_420_000), "18.4 MB");
        assert_eq!(size_label(41_020_000), "41 MB");
        // Rounding up to the next unit says so.
        assert_eq!(size_label(999_700), "1 MB");
        assert_eq!(size_label(2_500_000_000), "2.5 GB");
    }

    #[test]
    fn programs_libraries_and_debug_info_are_candidates() {
        assert_eq!(candidate(Path::new("samples/app.exe")), Some(Candidate::Binary));
        assert_eq!(candidate(Path::new("libssl.so.3")), Some(Candidate::Binary));
        assert_eq!(candidate(Path::new("target/release/dove")), Some(Candidate::Binary));
        assert_eq!(candidate(Path::new("target/release/dove.pdb")), Some(Candidate::Debug));
        assert_eq!(candidate(Path::new(".gitignore")), None);
        assert_eq!(candidate(Path::new("src/main.rs")), None);
    }

    #[test]
    fn a_file_is_labelled_by_its_first_bytes() {
        let labels = |read: Read| read.labels().map(|(full, size)| (full.to_string(), size.to_string()));
        let elf = describe(Path::new("target/release/tool"), Candidate::Binary, b"\x7fELF\x02\x01\x01\0", 1500, None);
        assert_eq!(labels(elf), Some(("ELF · 1.5 KB".into(), "1.5 KB".into())));
        let pdb = describe(Path::new("tool.pdb"), Candidate::Debug, &[], 41_020_000, None);
        assert_eq!(labels(pdb), Some(("41 MB".into(), "41 MB".into())));
        // A file without an extension that is text: no label.
        assert_eq!(labels(describe(Path::new("LICENSE"), Candidate::Binary, b"MIT License", 1100, None)), None);
    }

    #[test]
    fn packages_are_named_by_their_extension() {
        assert_eq!(format_label(Format::Package, Path::new("notes-app.apk")), "APK");
        assert_eq!(format_label(Format::Pe, Path::new("a.exe")), "PE");
    }
}
