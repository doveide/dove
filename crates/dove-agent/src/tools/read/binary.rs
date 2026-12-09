//! Telling binary files from text by their first bytes, and naming them.

/// Bytes looked at: 8 KiB holds every magic number below and is enough to
/// meet a NUL in any binary format seen in practice.
pub(super) const HEAD_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Binary {
    Image,
    Pdf,
    /// Text in UTF-16 (a BOM says so): readable once converted.
    Utf16,
    /// Anything else, by name ("ZIP archive").
    Other(&'static str),
}

/// What `head` (a file's first bytes) says the file is; `None` for text.
pub(super) fn classify(head: &[u8]) -> Option<Binary> {
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(b"\x89PNG\r\n\x1a\n")
        || starts(&[0xFF, 0xD8, 0xFF])
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || (head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP")
    {
        return Some(Binary::Image);
    }
    if starts(b"%PDF-") {
        return Some(Binary::Pdf);
    }
    if starts(&[0xFF, 0xFE]) || starts(&[0xFE, 0xFF]) {
        return Some(Binary::Utf16);
    }
    let named: &[(&[u8], &str)] = &[
        (b"PK\x03\x04", "ZIP archive (also .docx, .xlsx, .jar, .vsix)"),
        (b"\x1f\x8b", "gzip archive"),
        (b"7z\xbc\xaf\x27\x1c", "7-Zip archive"),
        (b"Rar!", "RAR archive"),
        (b"\x28\xb5\x2f\xfd", "Zstandard archive"),
        (b"\xfd7zXZ\x00", "XZ archive"),
        (b"\x7fELF", "ELF executable or library"),
        // Two-letter magics ("MZ", "BM") start ordinary text too: they count
        // only with a NUL byte, below.
        (b"\xcf\xfa\xed\xfe", "Mach-O executable"),
        (b"\xca\xfe\xba\xbe", "Java class or Mach-O universal binary"),
        (b"\x00asm", "WebAssembly module"),
        (b"SQLite format 3\x00", "SQLite database"),
        (b"ID3", "MP3 audio"),
        (b"\x00\x00\x01\x00", "ICO icon"),
        (b"II*\x00", "TIFF image"),
        (b"MM\x00*", "TIFF image"),
        (b"wOFF", "WOFF font"),
        (b"wOF2", "WOFF2 font"),
        (b"\x00\x01\x00\x00", "TrueType font"),
        (b"OTTO", "OpenType font"),
        (b"\xd0\xcf\x11\xe0", "legacy Office document"),
        (b"!<arch>\n", "static library (ar archive)"),
    ];
    if let Some((_, name)) = named.iter().find(|(magic, _)| starts(magic)) {
        return Some(Binary::Other(name));
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Some(Binary::Other("MP4/QuickTime media"));
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        return Some(Binary::Other("WAV audio"));
    }
    if head.contains(&0) {
        return Some(Binary::Other(if starts(b"MZ") {
            "Windows executable or DLL"
        } else if starts(b"BM") {
            "BMP image"
        } else {
            "binary file"
        }));
    }
    None
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn binary_kinds_by_their_first_bytes() {
        assert_eq!(classify(b"\x89PNG\r\n\x1a\n...."), Some(Binary::Image));
        assert_eq!(classify(b"%PDF-1.7\n"), Some(Binary::Pdf));
        assert_eq!(classify(b"PK\x03\x04rest"), Some(Binary::Other("ZIP archive (also .docx, .xlsx, .jar, .vsix)")));
        assert_eq!(classify(b"\xff\xfeh\x00i\x00"), Some(Binary::Utf16));
        assert_eq!(classify(b"abc\x00def"), Some(Binary::Other("binary file")));
        assert_eq!(classify(b"fn main() {}\n"), None);
        assert_eq!(classify(b""), None);
    }
}
