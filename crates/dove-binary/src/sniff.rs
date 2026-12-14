//! Recognising the binaries Zword analyses, by their first bytes, and by
//! name for ZIP packages, whose bytes say only "ZIP".

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// The most bytes [`sniff`] looks at.
pub const HEAD_BYTES: usize = 4096;

/// A kind of binary Zword opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// Windows Portable Executable: `.exe`, `.dll`, `.sys`, `.efi`.
    Pe,
    Elf,
    MachO,
    /// A Mach-O file holding several architectures.
    MachOUniversal,
    /// A static library (`ar`): `.a`, `.lib`.
    Archive,
    WebAssembly,
    /// Android's Dalvik executable.
    Dex,
    JavaClass,
    /// An Android or Java package (a ZIP): `.apk`, `.aab`, `.jar`.
    Package,
    /// Apple's dyld shared cache.
    DyldCache,
}

impl Format {
    /// The format's name for the user.
    pub fn label(self) -> &'static str {
        match self {
            Format::Pe => "PE",
            Format::Elf => "ELF",
            Format::MachO => "Mach-O",
            Format::MachOUniversal => "Mach-O universal",
            Format::Archive => "Static library",
            Format::WebAssembly => "WebAssembly",
            Format::Dex => "DEX",
            Format::JavaClass => "Java class",
            Format::Package => "Package",
            Format::DyldCache => "dyld shared cache",
        }
    }
}

/// ZIP packages Zword opens, by extension.
const PACKAGES: [&str; 5] = ["apk", "aab", "apks", "xapk", "jar"];

/// The format of a file named `name` whose first bytes are `head` (up to
/// [`HEAD_BYTES`]); `None` for anything else, text included.
pub fn sniff(name: &Path, head: &[u8]) -> Option<Format> {
    let starts = |magic: &[u8]| head.starts_with(magic);
    let be32 = |at: usize| {
        at.checked_add(4).and_then(|end| head.get(at..end)).map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let le32 = |at: usize| {
        at.checked_add(4).and_then(|end| head.get(at..end)).map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    if starts(b"MZ") {
        // The PE header the DOS header points to: a DOS stub alone, or text
        // that starts with "MZ", is not one.
        let header = le32(0x3c).and_then(|offset| usize::try_from(offset).ok());
        return header
            .and_then(|offset| offset.checked_add(4).and_then(|end| head.get(offset..end)))
            .filter(|signature| *signature == b"PE\0\0")
            .map(|_| Format::Pe);
    }
    if starts(b"\x7fELF") {
        return Some(Format::Elf);
    }
    if [b"\xfe\xed\xfa\xce", b"\xfe\xed\xfa\xcf", b"\xce\xfa\xed\xfe", b"\xcf\xfa\xed\xfe"].iter().any(|magic| starts(*magic)) {
        return Some(Format::MachO);
    }
    if starts(b"\xca\xfe\xba\xbe") || starts(b"\xca\xfe\xba\xbf") {
        // A universal header counts its architectures where a class file
        // has its minor (upper 16) and major (lower 16, >= 45) version.
        let second = be32(4)?;
        return match second {
            1..45 => Some(Format::MachOUniversal),
            _ if starts(b"\xca\xfe\xba\xbe") && (second & 0xffff) >= 45 => Some(Format::JavaClass),
            _ => None,
        };
    }
    if starts(b"!<arch>\n") {
        return Some(Format::Archive);
    }
    if starts(b"\0asm") {
        return Some(Format::WebAssembly);
    }
    if starts(b"dex\n") && head.get(7) == Some(&0) {
        return Some(Format::Dex);
    }
    if starts(b"dyld_v1") {
        let rest = &head[7..head.len().min(16)];
        let arch = rest.split(|b| *b == 0).next().unwrap_or(rest).trim_ascii();
        if !arch.is_empty()
            && arch.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.')
            && (rest.starts_with(b" ") || rest.len() >= 8)
        {
            return Some(Format::DyldCache);
        }
    }
    if starts(b"PK\x03\x04") {
        let extension = name.extension()?.to_str()?.to_ascii_lowercase();
        return PACKAGES.contains(&extension.as_str()).then_some(Format::Package);
    }
    None
}

/// Read the start of `path` and [`sniff`] it.
pub fn probe(path: &Path) -> io::Result<Option<Format>> {
    let mut head = Vec::with_capacity(HEAD_BYTES);
    File::open(path)?.take(HEAD_BYTES as u64).read_to_end(&mut head)?;
    Ok(sniff(path, &head))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn pe(header_at: u32) -> Vec<u8> {
        let mut bytes = vec![0; 512];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&header_at.to_le_bytes());
        if let Some(signature) = bytes.get_mut(header_at as usize..header_at as usize + 4) {
            signature.copy_from_slice(b"PE\0\0");
        }
        bytes
    }

    #[test]
    fn executables_are_known_by_their_bytes_whatever_their_name() {
        let any = Path::new("download.bin");
        assert_eq!(sniff(any, &pe(0x80)), Some(Format::Pe));
        assert_eq!(sniff(any, b"\x7fELF\x02\x01\x01"), Some(Format::Elf));
        assert_eq!(sniff(any, b"\xcf\xfa\xed\xfe\x07\x00\x00\x01"), Some(Format::MachO));
        assert_eq!(sniff(any, b"\xfe\xed\xfa\xce\x00\x00\x00\x12"), Some(Format::MachO));
        assert_eq!(sniff(any, b"!<arch>\nfile/"), Some(Format::Archive));
        assert_eq!(sniff(any, b"\0asm\x01\0\0\0"), Some(Format::WebAssembly));
        assert_eq!(sniff(any, b"dex\n035\0rest"), Some(Format::Dex));
        assert_eq!(sniff(any, b"dyld_v1  arm64e"), Some(Format::DyldCache));
    }

    #[test]
    fn mz_without_a_pe_header_is_not_pe() {
        let any = Path::new("a.exe");
        assert_eq!(sniff(any, b"MZ is how this note starts"), None);
        assert_eq!(sniff(any, &pe(0x400)), None, "the header is past the bytes read");
        let mut dos = pe(0x80);
        dos[0x80..0x84].copy_from_slice(b"NE\0\0");
        assert_eq!(sniff(any, &dos), None);
    }

    #[test]
    fn cafebabe_is_a_universal_binary_or_a_class_file() {
        let any = Path::new("x");
        assert_eq!(sniff(any, b"\xca\xfe\xba\xbe\x00\x00\x00\x02"), Some(Format::MachOUniversal));
        assert_eq!(sniff(any, b"\xca\xfe\xba\xbf\x00\x00\x00\x03"), Some(Format::MachOUniversal));
        // Java 8: minor 0, major 52.
        assert_eq!(sniff(any, b"\xca\xfe\xba\xbe\x00\x00\x00\x34"), Some(Format::JavaClass));
        assert_eq!(sniff(any, b"\xca\xfe\xba\xbe"), None, "too short to tell");
    }

    #[test]
    fn a_zip_is_a_package_only_by_its_name() {
        let zip = b"PK\x03\x04\x14\x00";
        assert_eq!(sniff(Path::new("app.APK"), zip), Some(Format::Package));
        assert_eq!(sniff(Path::new("lib/tool.jar"), zip), Some(Format::Package));
        assert_eq!(sniff(Path::new("photos.zip"), zip), None);
        assert_eq!(sniff(Path::new("README"), zip), None);
    }

    #[test]
    fn text_and_empty_files_are_not_binaries() {
        assert_eq!(sniff(Path::new("main.rs"), b"fn main() {}\n"), None);
        assert_eq!(sniff(Path::new("empty.exe"), b""), None);
    }

    #[test]
    fn probe_reads_the_start_of_a_file() {
        let folder = std::env::temp_dir().join(format!("dove-binary-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path: PathBuf = folder.join("tool");
        std::fs::write(&path, pe(0x40)).unwrap();
        assert_eq!(probe(&path).unwrap(), Some(Format::Pe));
        std::fs::write(&path, "plain text").unwrap();
        assert_eq!(probe(&path).unwrap(), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
