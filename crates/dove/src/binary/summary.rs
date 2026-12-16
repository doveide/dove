//! What Files says of an executable before anything analyses it: its
//! format (`dove_binary::sniff`), and from its headers the machine it is
//! built for, what kind of file it is, its entry point and image base.
//! Read from the first [`HEAD_BYTES`] alone, so it is cheap to ask.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use dove_binary::sniff::{self, Format, HEAD_BYTES};

/// An executable, as its first bytes describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub format: Format,
    /// "x64", "ARM64"… when the header says.
    pub architecture: Option<&'static str>,
    pub kind: Kind,
    /// The entry point (a virtual address) and the image base, when the
    /// header gives them.
    pub entry: Option<u64>,
    pub image_base: Option<u64>,
    /// The file's size in bytes.
    pub size: u64,
}

/// What kind of file an executable is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    WindowsProgram,
    WindowsLibrary,
    WindowsDriver,
    EfiProgram,
    Program,
    Library,
    Object,
    KernelExtension,
    Other,
}

impl Summary {
    /// "A Windows program", "A Linux or Unix library"…: the card's first
    /// words.
    pub fn description(&self) -> &'static str {
        match (self.kind, self.format) {
            (Kind::WindowsProgram, _) => "A Windows program",
            (Kind::WindowsLibrary, _) => "A Windows library",
            (Kind::WindowsDriver, _) => "A Windows driver",
            (Kind::EfiProgram, _) => "A UEFI program",
            (Kind::Program, Format::MachO) => "A macOS or iOS program",
            (Kind::Library, Format::MachO) => "A macOS or iOS library",
            (Kind::KernelExtension, _) => "A kernel extension",
            (Kind::Program, _) => "A program",
            (Kind::Library, _) => "A shared library",
            (Kind::Object, _) => "An object file",
            (Kind::Other, Format::Pe) => "A Windows executable",
            (Kind::Other, Format::Elf) => "An ELF file",
            (Kind::Other, Format::MachO) => "A Mach-O file",
            (Kind::Other, Format::MachOUniversal) => "A Mach-O file for several architectures",
            (Kind::Other, Format::Archive) => "A static library",
            (Kind::Other, Format::WebAssembly) => "A WebAssembly module",
            (Kind::Other, Format::Dex) => "Android code (DEX)",
            (Kind::Other, Format::JavaClass) => "A Java class",
            (Kind::Other, Format::Package) => "An Android or Java package",
            (Kind::Other, Format::DyldCache) => "Apple's shared library cache",
        }
    }
}

/// Read `path`'s first bytes and summarise it; `None` for a file that is
/// no executable Zword opens.
pub fn read(path: &Path) -> io::Result<Option<Summary>> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut head = Vec::with_capacity(HEAD_BYTES);
    file.take(HEAD_BYTES as u64).read_to_end(&mut head)?;
    Ok(summarize(path, &head, size))
}

/// Summarise a file named `name` of `size` bytes whose first bytes are
/// `head`.
pub fn summarize(name: &Path, head: &[u8], size: u64) -> Option<Summary> {
    let format = sniff::sniff(name, head)?;
    let mut summary = Summary { format, architecture: None, kind: Kind::Other, entry: None, image_base: None, size };
    match format {
        Format::Pe => pe(head, &mut summary),
        Format::Elf => elf(name, head, &mut summary),
        Format::MachO => macho(head, &mut summary),
        _ => {}
    }
    Some(summary)
}

fn u16_at(head: &[u8], at: usize, big: bool) -> Option<u16> {
    let bytes: [u8; 2] = head.get(at..at + 2)?.try_into().ok()?;
    Some(if big { u16::from_be_bytes(bytes) } else { u16::from_le_bytes(bytes) })
}

fn u32_at(head: &[u8], at: usize, big: bool) -> Option<u32> {
    let bytes: [u8; 4] = head.get(at..at + 4)?.try_into().ok()?;
    Some(if big { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) })
}

fn u64_at(head: &[u8], at: usize, big: bool) -> Option<u64> {
    let bytes: [u8; 8] = head.get(at..at + 8)?.try_into().ok()?;
    Some(if big { u64::from_be_bytes(bytes) } else { u64::from_le_bytes(bytes) })
}

/// The COFF header's machine and characteristics, the optional header's
/// entry, image base and subsystem.
fn pe(head: &[u8], summary: &mut Summary) {
    let Some(header) = u32_at(head, 0x3c, false).and_then(|at| usize::try_from(at).ok()) else {
        return;
    };
    let coff = header + 4;
    summary.architecture = u16_at(head, coff, false).and_then(|machine| match machine {
        0x14c => Some("x86"),
        0x8664 => Some("x64"),
        0xaa64 => Some("ARM64"),
        0x1c0 | 0x1c4 => Some("ARM"),
        0x200 => Some("Itanium"),
        _ => None,
    });
    let dll = u16_at(head, coff + 18, false).is_some_and(|characteristics| characteristics & 0x2000 != 0);
    let optional = coff + 20;
    let magic = u16_at(head, optional, false);
    summary.entry = u32_at(head, optional + 16, false).map(u64::from);
    summary.image_base = match magic {
        Some(0x10b) => u32_at(head, optional + 28, false).map(u64::from),
        Some(0x20b) => u64_at(head, optional + 24, false),
        _ => None,
    };
    // The entry is relative to the image's base.
    summary.entry = summary.entry.filter(|entry| *entry != 0).and_then(|entry| entry.checked_add(summary.image_base.unwrap_or(0)));
    summary.kind = match u16_at(head, optional + 68, false) {
        Some(1) => Kind::WindowsDriver,
        Some(10..=12) => Kind::EfiProgram,
        _ if dll => Kind::WindowsLibrary,
        Some(2 | 3) => Kind::WindowsProgram,
        _ => Kind::Other,
    };
}

/// The ELF header's class, byte order, type, machine and entry.
fn elf(name: &Path, head: &[u8], summary: &mut Summary) {
    let wide = head.get(4) == Some(&2);
    let big = head.get(5) == Some(&2);
    summary.architecture = u16_at(head, 18, big).and_then(|machine| match machine {
        3 => Some("x86"),
        62 => Some("x64"),
        40 => Some("ARM"),
        183 => Some("ARM64"),
        243 => Some(if wide { "RISC-V 64" } else { "RISC-V" }),
        8 => Some("MIPS"),
        20 => Some("PowerPC"),
        21 => Some("PowerPC 64"),
        _ => None,
    });
    let shared = name.extension().is_some_and(|extension| extension == "so")
        || name.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.contains(".so."));
    summary.kind = match u16_at(head, 16, big) {
        Some(1) => Kind::Object,
        Some(2) => Kind::Program,
        // A position-independent program is a shared object too: its name
        // says which.
        Some(3) if shared => Kind::Library,
        Some(3) => Kind::Program,
        _ => Kind::Other,
    };
    summary.entry = if wide { u64_at(head, 24, big) } else { u32_at(head, 24, big).map(u64::from) }.filter(|entry| *entry != 0);
}

/// The Mach-O header's CPU and file type.
fn macho(head: &[u8], summary: &mut Summary) {
    // The magic as written: feedface/feedfacf read big-endian are
    // big-endian files.
    let big = head.starts_with(b"\xfe\xed\xfa");
    summary.architecture = u32_at(head, 4, big).and_then(|cpu| match cpu {
        7 => Some("x86"),
        0x0100_0007 => Some("x64"),
        12 => Some("ARM"),
        0x0100_000c => Some("ARM64"),
        0x0200_000c => Some("ARM64_32"),
        18 => Some("PowerPC"),
        0x0100_0012 => Some("PowerPC 64"),
        _ => None,
    });
    summary.kind = match u32_at(head, 12, big) {
        Some(1) => Kind::Object,
        Some(2) => Kind::Program,
        Some(6 | 8) => Kind::Library,
        Some(11) => Kind::KernelExtension,
        _ => Kind::Other,
    };
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::prelude::rust_2024::test;

    use super::*;

    /// A PE header for `machine`, PE32+ when `wide`, with `characteristics`
    /// and `subsystem`.
    fn pe_head(machine: u16, wide: bool, characteristics: u16, subsystem: u16) -> Vec<u8> {
        let mut head = vec![0; 1024];
        head[..2].copy_from_slice(b"MZ");
        let at = 0x80usize;
        head[0x3c..0x40].copy_from_slice(&(at as u32).to_le_bytes());
        head[at..at + 4].copy_from_slice(b"PE\0\0");
        let coff = at + 4;
        head[coff..coff + 2].copy_from_slice(&machine.to_le_bytes());
        head[coff + 18..coff + 20].copy_from_slice(&characteristics.to_le_bytes());
        let optional = coff + 20;
        head[optional..optional + 2].copy_from_slice(&(if wide { 0x20bu16 } else { 0x10b }).to_le_bytes());
        head[optional + 16..optional + 20].copy_from_slice(&0x1300u32.to_le_bytes());
        if wide {
            head[optional + 24..optional + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        } else {
            head[optional + 28..optional + 32].copy_from_slice(&0x40_0000u32.to_le_bytes());
        }
        head[optional + 68..optional + 70].copy_from_slice(&subsystem.to_le_bytes());
        head
    }

    #[test]
    fn windows_programs_libraries_and_drivers() {
        let program = summarize(Path::new("app.exe"), &pe_head(0x8664, true, 0x22, 2), 360 * 1024).unwrap();
        assert_eq!((program.format, program.architecture, program.kind), (Format::Pe, Some("x64"), Kind::WindowsProgram));
        assert_eq!(program.description(), "A Windows program");
        assert_eq!((program.entry, program.image_base), (Some(0x1_4000_1300), Some(0x1_4000_0000)));

        let library = summarize(Path::new("a.dll"), &pe_head(0x14c, false, 0x2102, 2), 1).unwrap();
        assert_eq!((library.architecture, library.kind), (Some("x86"), Kind::WindowsLibrary));
        assert_eq!(library.entry, Some(0x40_1300));
        let driver = summarize(Path::new("a.sys"), &pe_head(0xaa64, true, 0x22, 1), 1).unwrap();
        assert_eq!((driver.architecture, driver.kind), (Some("ARM64"), Kind::WindowsDriver));
    }

    #[test]
    fn elf_and_mach_o_say_their_machine_and_kind() {
        let mut elf = vec![0; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16..18].copy_from_slice(&3u16.to_le_bytes());
        elf[18..20].copy_from_slice(&183u16.to_le_bytes());
        elf[24..32].copy_from_slice(&0x1040u64.to_le_bytes());
        let library = summarize(Path::new("libsqlite3.so"), &elf, 1).unwrap();
        assert_eq!((library.architecture, library.kind, library.entry), (Some("ARM64"), Kind::Library, Some(0x1040)));
        assert_eq!(summarize(Path::new("server"), &elf, 1).unwrap().kind, Kind::Program, "a position-independent program");

        let mut macho = vec![0; 32];
        macho[..4].copy_from_slice(b"\xcf\xfa\xed\xfe");
        macho[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
        macho[12..16].copy_from_slice(&6u32.to_le_bytes());
        let dylib = summarize(Path::new("libz.dylib"), &macho, 1).unwrap();
        assert_eq!((dylib.architecture, dylib.description()), (Some("ARM64"), "A macOS or iOS library"));
    }

    #[test]
    fn only_executables_get_the_card() {
        assert_eq!(summarize(Path::new("notes.txt"), b"MZ is how this note starts", 26), None, "text that starts with MZ");
        assert_eq!(summarize(Path::new("photos.zip"), b"PK\x03\x04rest", 8), None, "a plain ZIP");
        let apk = summarize(Path::new("notes-app.apk"), b"PK\x03\x04rest", 8).unwrap();
        assert_eq!(apk.description(), "An Android or Java package");
        // A truncated header still gets the card, without what it lacks.
        let mut short = pe_head(0x8664, true, 0x22, 2);
        short.truncate(0x90);
        let summary = summarize(Path::new("cut.exe"), &short, 0x90).unwrap();
        assert_eq!((summary.architecture, summary.entry, summary.kind), (Some("x64"), None, Kind::Other));
    }
}
