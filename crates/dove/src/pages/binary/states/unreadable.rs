//! State 3: a file Dove can't read as a program. The engine imports any
//! file, but maps only programs, libraries, firmware, packages and disc
//! images; for anything else `inspect_artifact` answers kind `unknown`, or
//! lists an archive whose members hold no code. Dove says in plain words
//! what the file seems to be, from its first bytes (and its extension where
//! the bytes are shared, as by every ZIP-based document), and still offers
//! its bytes.

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;
use serde_json::Value;

use super::{WIDTH, outline_button};
use crate::theme::Tokens;

/// Bytes of the file's start [`seems_to_be`] looks at (a tar header's
/// magic sits at 257).
pub const HEAD_BYTES: usize = 512;

/// Member names that hold code a package is read for.
const CODE_EXTENSIONS: [&str; 12] = ["exe", "dll", "sys", "so", "dylib", "dex", "class", "wasm", "jar", "apk", "efi", "elf"];

/// Whether an `inspect_artifact` reply says the file is nothing Dove reads
/// as a program: an unknown kind, or a ZIP listing whose members (all of
/// them on this page, none left) hold no code.
pub fn unreadable(inspect: &Value) -> bool {
    let observed = &inspect["observed"];
    match observed["kind"].as_str() {
        Some("unknown") => true,
        Some("zip") => {
            let archive = &observed["archive"];
            let entries = archive["entries"].as_array();
            archive["has_more"] != true
                && entries.is_some_and(|entries| {
                    !entries.iter().any(|entry| entry["name"].as_str().is_some_and(|name| holds_code(Path::new(name))))
                })
        }
        _ => false,
    }
}

fn holds_code(name: &Path) -> bool {
    let extension = name.extension().and_then(|extension| extension.to_str()).map(str::to_ascii_lowercase);
    extension.is_some_and(|extension| CODE_EXTENSIONS.contains(&extension.as_str()))
}

/// What a file named `name` whose first bytes are `head` seems to be, as
/// "It looks like ___.": `a PDF document`. `None` when the bytes match no
/// kind Dove knows.
pub fn seems_to_be(name: &Path, head: &[u8]) -> Option<&'static str> {
    let starts = |magic: &[u8]| head.starts_with(magic);
    let at = |offset: usize, magic: &[u8]| head.get(offset..offset + magic.len()) == Some(magic);
    let extension = name.extension().and_then(|extension| extension.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    Some(match () {
        _ if starts(b"%PDF-") => "a PDF document",
        _ if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") => match extension.as_str() {
            "docx" | "docm" => "a Word document",
            "xlsx" | "xlsm" => "an Excel workbook",
            "pptx" | "pptm" => "a PowerPoint presentation",
            "odt" | "ods" | "odp" => "an OpenDocument file",
            "epub" => "an EPUB book",
            _ => "a ZIP archive",
        },
        _ if starts(b"\x89PNG\r\n\x1a\n") => "a PNG image",
        _ if starts(b"\xff\xd8\xff") => "a JPEG image",
        _ if starts(b"GIF87a") || starts(b"GIF89a") => "a GIF image",
        _ if starts(b"RIFF") && at(8, b"WEBP") => "a WebP image",
        _ if starts(b"RIFF") && at(8, b"WAVE") => "a WAV sound file",
        _ if starts(b"RIFF") && at(8, b"AVI ") => "an AVI video",
        _ if starts(b"\x00\x00\x01\x00") && extension == "ico" => "an icon",
        _ if starts(b"BM") && extension == "bmp" => "a BMP image",
        _ if at(4, b"ftypheic") || at(4, b"ftypheix") || at(4, b"ftypmif1") => "an HEIC image",
        _ if at(4, b"ftypM4A ") => "an M4A sound file",
        _ if at(4, b"ftyp") => "an MP4 video",
        _ if starts(b"ID3") || starts(b"\xff\xfb") || starts(b"\xff\xf3") => "an MP3 sound file",
        _ if starts(b"OggS") => "an Ogg media file",
        _ if starts(b"fLaC") => "a FLAC sound file",
        _ if starts(b"\x1a\x45\xdf\xa3") => "a Matroska video",
        _ if starts(b"\x1f\x8b") => "a gzip archive",
        _ if starts(b"7z\xbc\xaf\x27\x1c") => "a 7-Zip archive",
        _ if starts(b"Rar!\x1a\x07") => "a RAR archive",
        _ if starts(b"BZh") => "a bzip2 archive",
        _ if starts(b"\xfd7zXZ\x00") => "an XZ archive",
        _ if starts(b"\x28\xb5\x2f\xfd") => "a Zstandard archive",
        _ if starts(b"MSCF") => "a cabinet archive",
        _ if at(257, b"ustar") => "a tar archive",
        _ if starts(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") => "an older Office document",
        _ if starts(b"SQLite format 3\x00") => "an SQLite database",
        _ if starts(b"{\\rtf") => "an RTF document",
        _ if starts(b"%!PS") => "a PostScript document",
        _ if starts(b"wOFF") || starts(b"wOF2") || starts(b"OTTO") || starts(b"\x00\x01\x00\x00\x00") => "a font",
        _ if starts(b"#!") => "a script",
        _ if is_text(head) => "a text file",
        _ => return None,
    })
}

/// Text: no NUL byte, and UTF-8 (a cut last character allowed).
fn is_text(head: &[u8]) -> bool {
    if head.is_empty() || head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(error) => error.error_len().is_none(),
    }
}

/// The second line of the state: `It looks like a PDF document.`
pub fn seems_line(seems: Option<&str>) -> String {
    match seems {
        Some(kind) => format!("It looks like {kind}."),
        None => "Its first bytes match no kind of file Dove knows.".to_owned(),
    }
}

/// The state's block: the file's name and what it seems to be, why, and
/// Show bytes and Close.
pub fn render(
    name: &str,
    seems: Option<&str>,
    t: &Tokens,
    show_bytes: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_col()
        .w(px(WIDTH))
        .gap(px(12.))
        .pt(px(8.))
        .px(px(4.))
        .pb(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(36.))
                        .rounded(px(9.))
                        .bg(t.veil(0x0d))
                        .child(Icon::new(IconName::FileSearch).size(px(18.)).text_color(t.text_secondary)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(format!("Dove can't read {name} as a program")),
                        )
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(seems_line(seems))),
                ),
        )
        .child(super::paragraph(
            "Binary reads programs, libraries, firmware, app packages and disc images. Everything else can still be shown as bytes.",
            t,
        ))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(outline_button("binary-unreadable-bytes", Some(IconName::Binary), "Show bytes", t).on_click(show_bytes))
                .child(outline_button("binary-unreadable-close", None, "Close", t).on_click(close)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn seems(name: &str, head: &[u8]) -> Option<&'static str> {
        seems_to_be(Path::new(name), head)
    }

    #[test]
    fn common_files_are_named_by_their_first_bytes() {
        assert_eq!(seems("report.pdf", b"%PDF-1.4\n%\xe2\xe3"), Some("a PDF document"));
        assert_eq!(seems("x.bin", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some("a PNG image"));
        assert_eq!(seems("photo", b"\xff\xd8\xff\xe0\0\x10JFIF"), Some("a JPEG image"));
        assert_eq!(seems("clip.mp4", b"\0\0\0\x20ftypisom"), Some("an MP4 video"));
        assert_eq!(seems("a.webp", b"RIFF\x10\0\0\0WEBPVP8 "), Some("a WebP image"));
        assert_eq!(seems("a.gz", b"\x1f\x8b\x08\0"), Some("a gzip archive"));
        let mut tar = vec![0u8; 512];
        tar[..8].copy_from_slice(b"file.txt");
        tar[257..262].copy_from_slice(b"ustar");
        assert_eq!(seems("a.tar", &tar), Some("a tar archive"));
    }

    #[test]
    fn a_zip_is_named_by_what_it_holds() {
        assert_eq!(seems("notes.docx", b"PK\x03\x04\x14\0"), Some("a Word document"));
        assert_eq!(seems("photos.zip", b"PK\x03\x04\x14\0"), Some("a ZIP archive"));
    }

    #[test]
    fn text_and_noise() {
        assert_eq!(seems("readme", "Grüße\nline two".as_bytes()), Some("a text file"));
        assert_eq!(seems("run", b"#!/bin/sh\necho hi\n"), Some("a script"));
        // A multi-byte character cut by the head's end is still text.
        assert_eq!(seems("cut", &"ab€".as_bytes()[..4]), Some("a text file"));
        assert_eq!(seems("noise.bin", &[0x13, 0x00, 0xfe, 0x42, 0x99, 0x00]), None);
        assert_eq!(seems("empty", b""), None);
        // Bytes shared with other kinds need the extension.
        assert_eq!(seems("x", b"BM\x36\0\0\0"), None);
        assert_eq!(seems_line(Some("a PDF document")), "It looks like a PDF document.");
    }

    #[test]
    fn only_an_unknown_kind_or_a_zip_without_code_is_unreadable() {
        assert!(unreadable(&json!({"status": "unsupported", "observed": {"kind": "unknown", "size": 83}})));
        let zip = |names: &[&str], more: bool| {
            let entries: Vec<Value> = names.iter().map(|name| json!({"name": name, "is_directory": false})).collect();
            json!({"observed": {"kind": "zip", "archive": {"entries": entries, "has_more": more}}})
        };
        assert!(unreadable(&zip(&["report.pdf", "photo.jpg"], false)));
        assert!(!unreadable(&zip(&["lib/arm64-v8a/libgame.so", "classes.dex"], false)));
        assert!(!unreadable(&zip(&["readme.txt"], true)), "members past the page may hold code");
        assert!(!unreadable(&json!({"observed": {"kind": "pe", "image": {}}})));
    }
}
